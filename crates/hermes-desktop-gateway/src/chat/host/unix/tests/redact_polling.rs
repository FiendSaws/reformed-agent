use std::process::ExitStatus;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use tokio::sync::{oneshot, watch};

use super::super::supervise::{
    deferred_failure_count, finish_exited_run, finish_run_with, resolve_cleanup_outcome, Ended,
    ReapOutcome, WaitResult,
};
use super::super::supervise_wait::{
    kill_group, kill_group_with, kill_run_with, try_wait_unreaped_with, wait_leader_polling,
    wait_unreaped_until,
};
#[cfg(target_os = "linux")]
use super::super::supervise_wait::{
    open_pidfd_for_wait_with, wait_leader_linux, wait_leader_linux_with, wait_pidfd_exit,
    wait_pidfd_exit_with,
};
#[cfg(target_os = "linux")]
use super::super::sweep::open_pidfd;
use super::{held, slot};

#[tokio::test]
async fn finish_exited_run_handles_ok_and_wait_error() {
    let (stop, stopped) = watch::channel(());
    let out = tokio::spawn(async move {
        drop(stopped);
        "ok".to_string()
    });
    let err_t = tokio::spawn(async { String::new() });
    let ended = finish_exited_run(
        Ok(ExitStatus::default()),
        out,
        err_t,
        stop,
        slot(9034).await,
    )
    .await;
    assert_eq!(
        ended,
        Ended::Exited {
            stdout: "ok".into(),
            stderr: String::new(),
            code: Some(0),
        }
    );

    let (stop2, _stopped2) = watch::channel(());
    let ended = finish_exited_run(
        Err(std::io::Error::from_raw_os_error(libc::ECHILD)),
        tokio::spawn(async { String::new() }),
        tokio::spawn(async { String::new() }),
        stop2,
        slot(9034).await,
    )
    .await;
    assert!(matches!(ended, Ended::WaitFailed(_)));
}

#[tokio::test]
async fn finish_run_with_bounds_slow_cleanup_and_retains_slot() {
    let (stop, _rx) = watch::channel(());
    let streams = (
        tokio::spawn(async { String::new() }),
        tokio::spawn(async { String::new() }),
        stop,
    );
    let (k_tx, k_rx) = oneshot::channel::<Result<(), String>>();
    let (w_tx, w_rx) = oneshot::channel::<std::io::Result<ExitStatus>>();
    let unjoining = tokio::task::spawn_blocking(|| {
        std::thread::sleep(Duration::from_millis(80));
        Ok(false)
    });
    let ended = finish_run_with(
        (WaitResult::TimedOut, Some(unjoining)),
        slot(9035).await,
        streams,
        Duration::from_millis(30),
        async move { k_rx.await.unwrap() },
        async move { w_rx.await.unwrap() },
    )
    .await;
    assert_eq!(ended, Ended::TimedOut);
    assert_eq!(held(9035), 1);

    let before = deferred_failure_count();
    k_tx.send(Err("kill boom".into())).unwrap();
    w_tx.send(Err(std::io::Error::from_raw_os_error(libc::ECHILD)))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while held(9035) != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("slot stayed leaked");
    assert!(deferred_failure_count() >= before + 2);
}

#[tokio::test]
async fn finish_run_with_exited_handles_slow_and_failed_kill() {
    let (stop, _rx) = watch::channel(());
    let (k_tx, k_rx) = oneshot::channel::<Result<(), String>>();
    let (w_tx, w_rx) = oneshot::channel::<std::io::Result<ExitStatus>>();
    let ended = finish_run_with(
        (WaitResult::Exited, None),
        slot(9036).await,
        (
            tokio::spawn(async { String::new() }),
            tokio::spawn(async { String::new() }),
            stop,
        ),
        Duration::from_millis(30),
        async move { k_rx.await.unwrap() },
        async move { w_rx.await.unwrap() },
    )
    .await;
    assert_eq!(ended, Ended::CleanupIncomplete("cleanup timed out".into()));
    assert_eq!(held(9036), 1);
    let before = deferred_failure_count();
    k_tx.send(Err("late kill".into())).unwrap();
    w_tx.send(Err(std::io::Error::from_raw_os_error(libc::ECHILD)))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while held(9036) != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("slot stayed leaked");
    assert!(deferred_failure_count() >= before + 2);

    let (stop2, _rx2) = watch::channel(());
    let err_ended = finish_run_with(
        (WaitResult::Exited, None),
        slot(9036).await,
        (
            tokio::spawn(async { String::new() }),
            tokio::spawn(async { String::new() }),
            stop2,
        ),
        Duration::from_millis(50),
        std::future::ready(Err("eperm".into())),
        std::future::ready(Ok(ExitStatus::default())),
    )
    .await;
    assert_eq!(err_ended, Ended::CleanupIncomplete("eperm".into()));
    assert_eq!(held(9036), 0);
}

#[test]
fn resolve_cleanup_and_kill_helpers_surface_errors() {
    assert!(matches!(
        resolve_cleanup_outcome(Err("k".into()), WaitResult::TimedOut, Ok(ReapOutcome::Reaped)),
        Ended::CleanupIncomplete(m) if m == "k"
    ));
    assert!(matches!(
        resolve_cleanup_outcome(Ok(()), WaitResult::Failed("w".into()), Ok(ReapOutcome::Reaped)),
        Ended::WaitFailed(m) if m == "w"
    ));
    assert!(matches!(
        resolve_cleanup_outcome(Ok(()), WaitResult::TimedOut, Err("r".into())),
        Ended::WaitFailed(m) if m == "r"
    ));
    assert_eq!(
        resolve_cleanup_outcome(Ok(()), WaitResult::TimedOut, Ok(ReapOutcome::Deferred)),
        Ended::TimedOut
    );

    assert!(kill_group(i32::MAX).is_ok());
    assert!(
        kill_group_with(i32::MAX, |_| Err(std::io::Error::from_raw_os_error(
            libc::ESRCH
        )))
        .is_ok()
    );
    let eperm = kill_group_with(i32::MAX, |_| {
        Err(std::io::Error::from_raw_os_error(libc::EPERM))
    });
    assert_eq!(eperm.is_ok(), cfg!(target_vendor = "apple"));
    assert!(kill_run_with(42, |_| Err("g".into()), |_| Ok(())).is_err());
    assert!(kill_run_with(42, |_| Ok(()), |_| Err("s".into())).is_err());
}

#[tokio::test]
async fn wait_leader_polling_handles_exit_and_eintr() {
    let mut tries = 0;
    assert!(try_wait_unreaped_with(1, || {
        tries += 1;
        if tries == 1 {
            (-1, false, std::io::Error::from_raw_os_error(libc::EINTR))
        } else {
            (0, true, std::io::Error::from_raw_os_error(0))
        }
    })
    .unwrap());

    let mut fast = tokio::process::Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let fast_pid = i32::try_from(fast.id().unwrap()).unwrap();
    let (mut tx, _rx) = oneshot::channel();
    let (res, waiter) = wait_leader_polling(&mut tx, fast_pid, Duration::from_secs(5)).await;
    assert_eq!(res, WaitResult::Exited);
    assert!(waiter.is_none());
    let _ = fast.wait().await;
}

#[tokio::test]
async fn wait_leader_polling_handles_timeout_cancel_and_error() {
    let mut slow = tokio::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let slow_pid = i32::try_from(slow.id().unwrap()).unwrap();
    assert!(!wait_unreaped_until(slow_pid, &AtomicBool::new(true)).unwrap());
    let (mut tx2, _rx2) = oneshot::channel();
    let (res2, w2) = wait_leader_polling(&mut tx2, slow_pid, Duration::from_millis(40)).await;
    assert_eq!(res2, WaitResult::TimedOut);
    assert!(!w2.unwrap().await.unwrap().unwrap());
    let (mut tx3, rx3) = oneshot::channel();
    drop(rx3);
    let (res3, w3) = wait_leader_polling(&mut tx3, slow_pid, Duration::from_secs(5)).await;
    assert_eq!(res3, WaitResult::TimedOut);
    assert!(!w3.unwrap().await.unwrap().unwrap());
    let _ = slow.kill().await;
    let _ = slow.wait().await;

    let (mut tx4, _rx4) = oneshot::channel();
    let self_pid = i32::try_from(std::process::id()).unwrap();
    let (res4, w4) = wait_leader_polling(&mut tx4, self_pid, Duration::from_secs(5)).await;
    assert!(matches!(res4, WaitResult::Failed(_)));
    assert!(w4.is_none());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn linux_pidfd_wait_error_and_fallback_paths() {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    assert!(open_pidfd_for_wait_with(1, |_| Ok(None)).is_err());
    assert!(
        open_pidfd_for_wait_with(1, |_| Err(std::io::Error::from_raw_os_error(libc::ENOSYS)))
            .unwrap()
            .is_none()
    );
    assert!(
        open_pidfd_for_wait_with(1, |_| Err(std::io::Error::from_raw_os_error(libc::EPERM)))
            .is_err()
    );

    let file_fd: OwnedFd = tempfile::tempfile().unwrap().into();
    assert!(wait_pidfd_exit(file_fd)
        .await
        .unwrap_err()
        .contains("register pidfd"));

    let (sock, _) = UnixStream::pair().unwrap();
    let non_pidfd: OwnedFd = sock.into();
    let (mut tx5, _rx5) = oneshot::channel();
    let (res5, _) =
        wait_leader_linux(&mut tx5, 1, Duration::from_secs(5), Ok(Some(non_pidfd))).await;
    assert!(matches!(res5, WaitResult::Failed(_)));

    let (mut tx6, _rx6) = oneshot::channel();
    let (res6, _) = wait_leader_linux(&mut tx6, 1, Duration::from_secs(5), Err("bad".into())).await;
    assert!(matches!(res6, WaitResult::Failed(m) if m == "bad"));

    let mut quick = tokio::process::Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let qpid = i32::try_from(quick.id().unwrap()).unwrap();
    let (mut tx7, _rx7) = oneshot::channel();
    let (res7, w7) = wait_leader_linux(&mut tx7, qpid, Duration::from_secs(5), Ok(None)).await;
    assert_eq!(res7, WaitResult::Exited);
    assert!(w7.is_none());
    let _ = quick.wait().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn linux_pidfd_falls_back_to_polling_on_einval() {
    let mut quick = tokio::process::Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let qpid = i32::try_from(quick.id().unwrap()).unwrap();
    let q_pidfd = open_pidfd(qpid).unwrap().expect("child pidfd");
    let (mut tx_fb, _rx_fb) = oneshot::channel();
    let (res_fb, w_fb) = wait_leader_linux_with(
        &mut tx_fb,
        qpid,
        Duration::from_secs(5),
        Ok(Some(q_pidfd)),
        |fd| async move {
            wait_pidfd_exit_with(fd, |_, _| {
                Err((std::io::ErrorKind::InvalidInput, "waitid: EINVAL".into()))
            })
            .await
        },
    )
    .await;
    assert_eq!(res_fb, WaitResult::Exited);
    assert!(w_fb.is_none());
    let _ = quick.wait().await;
}

#[tokio::test]
async fn deferred_kill_and_waiter_failure_recorded_before_waiter_exits() {
    let (stop, _rx) = watch::channel(());
    let (unblock_tx, unblock_rx) = std::sync::mpsc::channel::<()>();
    let waiter = tokio::task::spawn_blocking(move || {
        let _ = unblock_rx.recv();
        Err("waiter stalled fail".to_string())
    });
    let before = deferred_failure_count();
    let ended = finish_run_with(
        (WaitResult::TimedOut, Some(waiter)),
        slot(9037).await,
        (
            tokio::spawn(async { String::new() }),
            tokio::spawn(async { String::new() }),
            stop,
        ),
        Duration::from_millis(25),
        std::future::ready(Err("fast kill fail".into())),
        std::future::ready(Ok(ExitStatus::default())),
    )
    .await;
    assert_eq!(ended, Ended::TimedOut);
    assert_eq!(held(9037), 1);
    tokio::time::timeout(Duration::from_millis(200), async {
        while deferred_failure_count() == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("deferred kill was not recorded immediately when tx closed");

    let after_kill = deferred_failure_count();
    unblock_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while held(9037) != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("slot stayed leaked");
    assert!(deferred_failure_count() > after_kill);
}

#[tokio::test]
async fn deferred_waiter_panic_is_recorded_and_frees_slot() {
    let (stop, _rx) = watch::channel(());
    let panic_waiter = tokio::task::spawn_blocking(|| -> Result<bool, String> { panic!("boom") });
    let before = deferred_failure_count();
    let ended = finish_run_with(
        (WaitResult::TimedOut, Some(panic_waiter)),
        slot(9038).await,
        (
            tokio::spawn(async { String::new() }),
            tokio::spawn(async { String::new() }),
            stop,
        ),
        Duration::from_millis(20),
        std::future::ready(Ok(())),
        std::future::ready(Ok(ExitStatus::default())),
    )
    .await;
    assert_eq!(ended, Ended::TimedOut);
    tokio::time::timeout(Duration::from_secs(2), async {
        while held(9038) != 0 || deferred_failure_count() <= before {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn finish_run_exited_grace_boundary_delivery_and_wait_error() {
    let (stop, _rx) = watch::channel(());
    let wait_err = finish_run_with(
        (WaitResult::Exited, None),
        slot(9039).await,
        (
            tokio::spawn(async { String::new() }),
            tokio::spawn(async { String::new() }),
            stop,
        ),
        Duration::from_millis(100),
        std::future::ready(Ok(())),
        std::future::ready(Err(std::io::Error::from_raw_os_error(libc::ECHILD))),
    )
    .await;
    assert!(
        matches!(wait_err, Ended::WaitFailed(ref m) if m.contains("wait child")),
        "{wait_err:?}"
    );
    assert_eq!(held(9039), 0);
}

#[tokio::test]
async fn finish_run_exited_completes_near_grace_boundary() {
    let (stop2, stopped2) = watch::channel(());
    let fast_ok = finish_run_with(
        (WaitResult::Exited, None),
        slot(9040).await,
        (
            tokio::spawn(async move {
                drop(stopped2);
                "ok".into()
            }),
            tokio::spawn(async { String::new() }),
            stop2,
        ),
        Duration::from_millis(150),
        async {
            tokio::time::sleep(Duration::from_millis(15)).await;
            Ok(())
        },
        std::future::ready(Ok(ExitStatus::default())),
    )
    .await;
    assert_eq!(
        fast_ok,
        Ended::Exited {
            stdout: "ok".into(),
            stderr: String::new(),
            code: Some(0),
        }
    );
    assert_eq!(held(9040), 0);
}

#[tokio::test]
async fn finish_run_exited_records_kill_immediately_when_wait_child_stalls() {
    let (stop3, _rx3) = watch::channel(());
    let (w_tx, w_rx) = oneshot::channel::<std::io::Result<ExitStatus>>();
    let before = deferred_failure_count();
    let timed = finish_run_with(
        (WaitResult::Exited, None),
        slot(9041).await,
        (
            tokio::spawn(async { String::new() }),
            tokio::spawn(async { String::new() }),
            stop3,
        ),
        Duration::from_millis(25),
        std::future::ready(Err("fast kill fail".into())),
        async move { w_rx.await.unwrap() },
    )
    .await;
    assert_eq!(timed, Ended::CleanupIncomplete("cleanup timed out".into()));
    tokio::time::timeout(Duration::from_millis(200), async {
        while deferred_failure_count() == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("deferred kill not recorded on stalled wait_child");
    w_tx.send(Err(std::io::Error::from_raw_os_error(libc::ECHILD)))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while held(9041) != 0 || deferred_failure_count() < before + 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
