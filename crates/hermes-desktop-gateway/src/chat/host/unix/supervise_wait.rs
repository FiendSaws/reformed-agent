#[cfg(target_os = "linux")]
use std::future::Future;
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;

use super::supervise::{Ended, WaitHandle, WaitResult};
#[cfg(target_os = "linux")]
use super::sweep::{sweep_session, sweep_session_passes};

#[cfg(target_os = "linux")]
pub(super) fn open_pidfd_for_wait_with(
    leader: i32,
    pin: impl FnOnce(i32) -> std::io::Result<Option<OwnedFd>>,
) -> Result<Option<OwnedFd>, String> {
    match pin(leader) {
        Ok(Some(fd)) => Ok(Some(fd)),
        Ok(None) => Err(format!("child {leader} missing before wait")),
        Err(err) if err.raw_os_error() == Some(libc::ENOSYS) => Ok(None),
        Err(err) => Err(format!("pidfd_open({leader}): {err}")),
    }
}

#[cfg(target_os = "linux")]
pub(super) async fn wait_leader_linux(
    answer: &mut oneshot::Sender<Ended>,
    leader: i32,
    limit: Duration,
    pidfd: Result<Option<OwnedFd>, String>,
) -> (WaitResult, WaitHandle) {
    wait_leader_linux_with(answer, leader, limit, pidfd, wait_pidfd_exit).await
}

#[cfg(target_os = "linux")]
pub(super) async fn wait_leader_linux_with<F, Fut>(
    answer: &mut oneshot::Sender<Ended>,
    leader: i32,
    limit: Duration,
    pidfd: Result<Option<OwnedFd>, String>,
    wait_pidfd: F,
) -> (WaitResult, WaitHandle)
where
    F: FnOnce(OwnedFd) -> Fut,
    Fut: Future<Output = Result<bool, String>>,
{
    let fd = match pidfd {
        Ok(Some(fd)) => fd,
        Ok(None) => return wait_leader_polling(answer, leader, limit).await,
        Err(err) => return (WaitResult::Failed(err), None),
    };
    tokio::select! {
        res = wait_pidfd(fd) => match res {
            Ok(true) => (WaitResult::Exited, None),
            Ok(false) => wait_leader_polling(answer, leader, limit).await,
            Err(err) => (WaitResult::Failed(err), None),
        },
        () = tokio::time::sleep(limit) => (WaitResult::TimedOut, None),
        () = answer.closed() => (WaitResult::TimedOut, None),
    }
}

#[cfg(target_os = "linux")]
pub(super) async fn wait_pidfd_exit(fd: OwnedFd) -> Result<bool, String> {
    wait_pidfd_exit_with(fd, try_wait_unreaped_kind).await
}

#[cfg(target_os = "linux")]
pub(super) async fn wait_pidfd_exit_with(
    fd: OwnedFd,
    mut try_wait: impl FnMut(libc::idtype_t, u32) -> Result<bool, (std::io::ErrorKind, String)>,
) -> Result<bool, String> {
    // SAFETY: `fd` is a valid, open pidfd owned by `AsyncFd` until dropped.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let async_fd = unsafe {
        tokio::io::unix::AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE)
    }
    .map_err(|err| format!("register pidfd: {err}"))?;
    loop {
        match try_wait(libc::P_PIDFD, async_fd.get_ref().as_raw_fd().unsigned_abs()) {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err((std::io::ErrorKind::InvalidInput, _)) => return Ok(false),
            Err((_, msg)) => return Err(msg),
        }
        let mut guard = async_fd
            .readable()
            .await
            .expect("tokio IO reactor active while awaiting pidfd");
        guard.clear_ready();
    }
}

pub(super) async fn wait_leader_polling(
    answer: &mut oneshot::Sender<Ended>,
    leader: i32,
    limit: Duration,
) -> (WaitResult, WaitHandle) {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let mut waiter = tokio::task::spawn_blocking(move || wait_unreaped_until(leader, &flag));
    tokio::select! {
        out = &mut waiter => {
            let res = match out.expect("waiter task panicked") {
                Ok(_) => WaitResult::Exited,
                Err(err) => WaitResult::Failed(err),
            };
            (res, None)
        }
        () = tokio::time::sleep(limit) => {
            cancel.store(true, Ordering::Relaxed);
            (WaitResult::TimedOut, Some(waiter))
        }
        () = answer.closed() => {
            cancel.store(true, Ordering::Relaxed);
            (WaitResult::TimedOut, Some(waiter))
        }
    }
}

fn try_wait_unreaped_kind(
    idtype: libc::idtype_t,
    id: u32,
) -> Result<bool, (std::io::ErrorKind, String)> {
    try_wait_unreaped_with_kind(id, || {
        // SAFETY: waitid writes only into `info`, which lives on this stack.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let rc = libc::waitid(
                idtype,
                id,
                &mut info,
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            );
            (
                rc,
                rc == 0 && info.si_pid() != 0,
                std::io::Error::last_os_error(),
            )
        }
    })
}

pub(super) fn try_wait_unreaped_with_kind(
    id: u32,
    mut wait: impl FnMut() -> (i32, bool, std::io::Error),
) -> Result<bool, (std::io::ErrorKind, String)> {
    loop {
        let (rc, exited, err) = wait();
        if rc == 0 {
            return Ok(exited);
        }
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err((err.kind(), format!("waitid({id}): {err}")));
        }
    }
}

#[cfg(test)]
pub(super) fn try_wait_unreaped_with(
    id: u32,
    wait: impl FnMut() -> (i32, bool, std::io::Error),
) -> Result<bool, String> {
    try_wait_unreaped_with_kind(id, wait).map_err(|(_, msg)| msg)
}

/// Polls until `pid` has exited, leaving it unreaped, or `cancel` turns true.
pub(super) fn wait_unreaped_until(pid: i32, cancel: &AtomicBool) -> Result<bool, String> {
    while !cancel.load(Ordering::Relaxed) {
        if try_wait_unreaped_kind(libc::P_PID, pid.unsigned_abs()).map_err(|(_, msg)| msg)? {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(false)
}

pub(super) fn kill_group(leader: i32) -> Result<(), String> {
    kill_group_with(leader, |pgid| {
        // SAFETY: killpg takes plain integers and touches no memory of ours.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { libc::killpg(pgid, libc::SIGKILL) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
}

pub(super) fn kill_group_with(
    leader: i32,
    killpg_fn: impl FnOnce(i32) -> std::io::Result<()>,
) -> Result<(), String> {
    hermes_core::subprocess::validate_signal_group(leader).map_err(|e| e.to_string())?;
    // Darwin answers EPERM, not ESRCH, for a group whose members have all exited but are not yet
    // reaped, so there it means nothing is left to kill.
    let gone =
        |errno| errno == libc::ESRCH || (cfg!(target_vendor = "apple") && errno == libc::EPERM);
    match killpg_fn(leader) {
        Ok(()) => Ok(()),
        Err(err) if err.raw_os_error().is_some_and(gone) => Ok(()),
        Err(err) => Err(format!("killpg({leader}): {err}")),
    }
}

/// Kills the process group led by `leader` and, on Linux, every process in its session. A
/// descendant that has left both with `setsid` is not reached.
pub(super) fn kill_run(leader: i32) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    return kill_run_with(leader, kill_group, |p| {
        sweep_session_passes(p, sweep_session)
    });
    #[cfg(not(target_os = "linux"))]
    kill_run_with(leader, kill_group, |_| Ok(()))
}

pub(super) fn kill_run_with(
    leader: i32,
    group_fn: impl FnOnce(i32) -> Result<(), String>,
    sweep_fn: impl FnOnce(i32) -> Result<(), String>,
) -> Result<(), String> {
    if leader <= 1 {
        return Ok(());
    }
    group_fn(leader).and(sweep_fn(leader))
}
