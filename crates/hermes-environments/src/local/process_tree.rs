//! A command's whole process tree: a process group on Unix, with the sessions
//! its members start on Linux; a job object on Windows. Ending the tree ends
//! every descendant the shell started, which ending the shell alone does not.
//!
//! Limits on Linux: a process is told from a later one given its pid by its
//! start time in clock ticks, so a pid freed and reused within the tick its
//! first holder started in is not told apart. A process started after the
//! last scan that leaves its group by `setsid` before that group's kill is
//! neither signalled nor seen, so `kill_process` can report it killed. Under
//! `hidepid=2`, a member that stops being dumpable is not listed at all, so
//! one that then leaves its group by `setsid` or `setpgid` is not seen, and
//! `kill_process` can report `killed` whilst it runs. A member listed without
//! a start time (`hidepid=1`) makes `kill_process` report an error instead.

use std::io;

use tokio::process::{Child, Command};

#[cfg(unix)]
pub(super) struct ProcessTree {
    pgid: libc::pid_t,
    #[cfg(target_os = "linux")]
    tracked: std::sync::Mutex<Tracked>,
    /// Whether any scan for the tracked sessions failed, or forgot one with
    /// processes left in it, so a session of the command's may be untracked.
    #[cfg(target_os = "linux")]
    scan_failed: std::sync::atomic::AtomicBool,
}

/// What a scan for the sessions members started carries to the next.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct Tracked {
    /// Sessions a member started, as `script` does for a PTY command: found
    /// whilst the leader's parent is still a member, and kept so they are
    /// still ended once that parent has gone.
    sessions: std::collections::HashSet<libc::pid_t>,
    /// Each member the last scan saw, by [`ProcStat::id`].
    members: std::collections::HashSet<(libc::pid_t, u64)>,
}

#[cfg(windows)]
pub(super) struct ProcessTree {
    job: std::os::windows::io::OwnedHandle,
}

#[cfg(unix)]
static FD_CLOEXEC_SPAWN_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Holds the FD-allocation write lock so Unix spawns in `local::process_tree`
/// and `shell::output_with_stdin` do not fork between non-atomic descriptor
/// creation and `fcntl(FD_CLOEXEC)`.
#[cfg(all(unix, any(target_os = "macos", test)))]
pub(super) fn lock_fd_allocation() -> std::sync::RwLockWriteGuard<'static, ()> {
    FD_CLOEXEC_SPAWN_LOCK
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Holds the FD-allocation read lock across a Unix `Command::spawn` in
/// `local::process_tree` or `shell::output_with_stdin` so child creation waits
/// for any in-flight descriptor + `FD_CLOEXEC` allocation.
#[cfg(unix)]
pub(crate) fn read_fd_allocation_guard() -> std::sync::RwLockReadGuard<'static, ()> {
    FD_CLOEXEC_SPAWN_LOCK
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(unix)]
fn spawn_locked(cmd: &mut Command) -> io::Result<(Child, ProcessTree)> {
    let child = {
        let _spawn_guard = read_fd_allocation_guard();
        cmd.spawn()?
    };
    let pid = child.id().expect("a child not yet waited on has a pid");
    Ok((
        child,
        ProcessTree {
            pgid: pid as libc::pid_t,
            #[cfg(target_os = "linux")]
            tracked: Default::default(),
            #[cfg(target_os = "linux")]
            scan_failed: Default::default(),
        },
    ))
}

/// Spawns `cmd` as the root of a new process tree.
#[cfg(unix)]
pub(super) fn spawn(cmd: &mut Command) -> io::Result<(Child, ProcessTree)> {
    use std::os::unix::process::CommandExt;

    cmd.as_std_mut().process_group(0);
    spawn_locked(cmd)
}

/// Spawns a macOS PTY child whose fork hook establishes its own session and
/// process group via `setsid()`.
#[cfg(target_os = "macos")]
pub(super) fn spawn_in_own_session(cmd: &mut Command) -> io::Result<(Child, ProcessTree)> {
    spawn_locked(cmd)
}

/// Waits until the child `pid` has exited, without reaping it, so its
/// process id, and the group id it leads, cannot be reused until the caller
/// reaps it. Returns false, without waiting, when `pid` cannot be waited on.
#[cfg(unix)]
pub(super) async fn wait_unreaped(pid: u32) -> bool {
    use tokio::signal::unix::{signal, SignalKind};

    wait_unreaped_with(pid, signal(SignalKind::child()).ok()).await
}

#[cfg(unix)]
async fn wait_unreaped_with(pid: u32, mut exits: Option<tokio::signal::unix::Signal>) -> bool {
    // Listening before the first check means no exit is missed; without a
    // listener the check is repeated every 100 ms.
    loop {
        match has_exited_unreaped(pid) {
            Ok(true) => return true,
            Ok(false) => {}
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
        let notified = match exits.as_mut() {
            Some(listener) => listener.recv().await.is_some(),
            None => false,
        };
        if !notified {
            exits = None;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
}

/// Whether the child `pid` has exited, checked without waiting or reaping.
/// A function of its own because `siginfo_t` is not `Send` on macOS, so it
/// must not live across an await.
#[cfg(unix)]
fn has_exited_unreaped(pid: u32) -> io::Result<bool> {
    // SAFETY: an all-zero siginfo_t is a valid value.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: waitid writes only into `info`, and WNOWAIT leaves the child
    // unreaped.
    if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: waitid filled `info`, or left it zeroed under WNOHANG.
    Ok(unsafe { info.si_pid() } != 0)
}

#[cfg(windows)]
fn kill_child_on_err<T>(child: &mut Child, result: io::Result<T>) -> io::Result<T> {
    result.inspect_err(|_| {
        let _ = child.start_kill();
    })
}

/// Spawns `cmd` as the root of a new process tree. The child starts
/// suspended and runs only once it is in the job, so no descendant can start
/// outside it.
#[cfg(windows)]
pub(super) fn spawn(cmd: &mut Command) -> io::Result<(Child, ProcessTree)> {
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    cmd.creation_flags(hermes_core::subprocess::windows_no_window_creation_flags(
        CREATE_SUSPENDED,
    ));
    let mut child = cmd.spawn()?;
    let adopted = ProcessTree::adopt(&child);
    let tree = kill_child_on_err(&mut child, adopted)?;
    Ok((child, tree))
}

#[cfg(unix)]
fn ignore_sigcont_exiting_error(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(err)
            if err.raw_os_error() == Some(libc::ESRCH)
                || (cfg!(target_os = "macos") && err.raw_os_error() == Some(libc::EPERM)) =>
        {
            Ok(())
        }
        other => other,
    }
}

#[cfg(unix)]
impl ProcessTree {
    /// Asks every process in the tree to stop (SIGTERM), waking any that
    /// a terminal read has stopped so they receive it.
    pub(super) fn terminate(&self) -> io::Result<()> {
        self.signal(libc::SIGTERM)?;
        // SIGCONT only wakes stopped members; SIGTERM, whose failure is
        // returned above, is the stop. ESRCH: the group ended on SIGTERM.
        // EPERM (macOS): no member could be woken, which macOS answers whilst
        // every member is exiting; the exit check in `signal` can miss a
        // member part-way through exit, so the woken-nobody answer is not an
        // error.
        ignore_sigcont_exiting_error(self.signal(libc::SIGCONT))
    }

    /// Stops every process in the tree (SIGKILL).
    pub(super) fn kill(&self) -> io::Result<()> {
        self.signal(libc::SIGKILL)
    }

    /// Whether every member has ended within 2 seconds of a kill. kill(2)
    /// succeeds when any member takes the signal, so a member that refused
    /// it (one running as another user) is found only by looking. Where the
    /// group cannot be listed (Unix other than Linux and macOS) this is true.
    pub(super) async fn has_ended(&self) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        for _ in 0..40 {
            if group_has_exited(self.pgid) && self.sessions_ended() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        cfg!(not(any(target_os = "linux", target_os = "macos")))
    }

    fn signal(&self, signal: libc::c_int) -> io::Result<()> {
        // First, whilst `script` still runs and so names its session's leader.
        #[cfg(target_os = "linux")]
        self.signal_sessions(signal);
        let Err(err) = kill_group(self.pgid, signal) else {
            return Ok(());
        };
        // macOS signals neither zombies nor, at times, processes already in
        // exit, and answers EPERM when it signalled nobody; Linux counts a
        // zombie as signalled. The leader stays unreaped until the last
        // signal, so a group whose members have all exited or are exiting
        // gets EPERM there.
        #[cfg(target_os = "macos")]
        if err.raw_os_error() == Some(libc::EPERM) && group_has_exited(self.pgid) {
            return Ok(());
        }
        Err(err)
    }

    /// Signals each process group live in a session a member started, such
    /// as a `nohup` grandchild of a PTY command, which the terminal's hangup
    /// does not end. A group is signalled only when this scan sees a live
    /// process of a tracked session in it, and a session stays tracked from
    /// one scan to the next only whilst a process the last scan saw as a
    /// member, by pid and start time, is still in it, holding the id; so a
    /// session id freed and taken by an unrelated `setsid` between scans is
    /// never signalled. A process in a session already found counts as a
    /// member, so a session started from inside one is found too, as does a
    /// process the last scan saw, so a session one starts by `setsid` once
    /// its parent has gone is found and it stays remembered. The tree's own
    /// group gives `signal`'s result.
    #[cfg(target_os = "linux")]
    fn signal_sessions(&self, signal: libc::c_int) {
        self.signal_sessions_in(proc_stats(), signal);
    }

    /// [`Self::signal_sessions`] over the scan `procs`, None when it failed.
    /// A failure stays recorded: the session it missed may no longer be
    /// findable once its leader's parent has gone. So does a member listed
    /// without a start time, remembered or not: it cannot be told from a
    /// stranger given its pid, so it is never signalled on that alone.
    #[cfg(target_os = "linux")]
    fn signal_sessions_in(&self, procs: Option<Vec<ProcStat>>, signal: libc::c_int) {
        use std::sync::atomic::Ordering::Relaxed;

        self.scan_failed.fetch_or(procs.is_none(), Relaxed);
        let Some(procs) = procs else { return };
        let mut tracked = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        let Tracked {
            sessions,
            members: remembered,
        } = &mut *tracked;
        let held: std::collections::HashSet<libc::pid_t> = procs
            .iter()
            .filter(|p| p.id().is_some_and(|id| remembered.contains(&id)))
            .map(|p| p.session)
            .collect();
        // A remembered member whose stat has turned unreadable cannot be told
        // from a stranger given its pid, so it is not signalled, and the tree
        // never reads as ended.
        if procs
            .iter()
            .any(|p| p.start.is_none() && remembered.iter().any(|&(pid, _)| pid == p.pid))
        {
            self.scan_failed.store(true, Relaxed);
        }
        // An id no remembered member holds may have been freed and reused,
        // so processes left in it cannot be told from a stranger's.
        sessions.retain(|&session| {
            let kept = held.contains(&session);
            if !kept && procs.iter().any(|p| p.live && p.session == session) {
                self.scan_failed.store(true, Relaxed);
            }
            kept
        });
        // A process the last scan saw stays a member wherever it now is, as
        // one whose parent has gone may have left by `setsid` since.
        let is_member = |p: &ProcStat, sessions: &std::collections::HashSet<libc::pid_t>| {
            p.pgrp == self.pgid
                || sessions.contains(&p.session)
                || p.id().is_some_and(|id| remembered.contains(&id))
        };
        loop {
            let members: std::collections::HashSet<libc::pid_t> = procs
                .iter()
                .filter(|p| is_member(p, sessions))
                .map(|p| p.pid)
                .collect();
            let known = sessions.len();
            for leader in procs.iter().filter(|p| {
                p.pid == p.session && (members.contains(&p.ppid) || members.contains(&p.pid))
            }) {
                sessions.insert(leader.session);
            }
            if sessions.len() == known {
                break;
            }
        }
        sessions.retain(|&session| procs.iter().any(|p| p.live && p.session == session));
        // A member listed without a start time cannot be remembered, so if it
        // leaves by `setsid` or `setpgid` it is not seen again.
        if procs
            .iter()
            .any(|p| p.start.is_none() && is_member(p, sessions))
        {
            self.scan_failed.store(true, Relaxed);
        }
        let seen = procs
            .iter()
            .filter(|p| is_member(p, sessions))
            .filter_map(ProcStat::id)
            .collect();
        *remembered = seen;
        let mut groups: Vec<libc::pid_t> = procs
            .iter()
            .filter(|p| p.live && sessions.contains(&p.session))
            .map(|p| p.pgrp)
            .collect();
        groups.sort_unstable();
        groups.dedup();
        for group in groups {
            let _ = kill_group(group, signal);
        }
    }

    /// Whether no live process is left in the sessions members started and
    /// none of the members the last scan saw is alive, since one may have
    /// left its group or session by `setsid` after that scan. False when
    /// `/proc` cannot be listed, or when a scan for those sessions failed and
    /// so may have missed one.
    #[cfg(target_os = "linux")]
    fn sessions_ended(&self) -> bool {
        let tracked = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        if self.scan_failed.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        (tracked.sessions.is_empty() && tracked.members.is_empty())
            || proc_stats().is_some_and(|procs| {
                !procs.iter().any(|p| {
                    p.live
                        && (tracked.sessions.contains(&p.session)
                            || p.id().is_some_and(|id| tracked.members.contains(&id)))
                })
            })
    }

    /// Sessions are tracked only on Linux.
    #[cfg(target_os = "macos")]
    fn sessions_ended(&self) -> bool {
        true
    }
}

/// Sends `signal` to every process in group `group`, refusing to signal a
/// non-positive, broadcast (`1`), or this process's own process group.
#[cfg(unix)]
fn kill_group(group: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
    hermes_core::subprocess::validate_signal_group(group)?;
    // SAFETY: kill(2) with a negative group > 1 signals another
    // process group and touches no memory.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::kill(-group, signal) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The fields of `/proc/<pid>/stat` a process tree needs.
#[cfg(target_os = "linux")]
struct ProcStat {
    pid: libc::pid_t,
    ppid: libc::pid_t,
    pgrp: libc::pid_t,
    session: libc::pid_t,
    /// Clock ticks from boot to the process's start; None when its stat is
    /// hidden or gives none.
    start: Option<u64>,
    /// Neither a zombie nor dead.
    live: bool,
}

#[cfg(target_os = "linux")]
impl ProcStat {
    /// The process's pid and start time, which a process later given the
    /// same pid does not share unless it starts in the same clock tick; None
    /// when the start time is unknown.
    fn id(&self) -> Option<(libc::pid_t, u64)> {
        Some((self.pid, self.start?))
    }
}

/// Every process `/proc` lists; None when `/proc` cannot be listed or a
/// process cannot be placed.
#[cfg(target_os = "linux")]
fn proc_stats() -> Option<Vec<ProcStat>> {
    proc_stats_in(std::path::Path::new("/proc"))
}

/// [`proc_stats`] over a `/proc`-shaped directory.
#[cfg(target_os = "linux")]
fn proc_stats_in(proc: &std::path::Path) -> Option<Vec<ProcStat>> {
    let mut stats = Vec::new();
    for entry in std::fs::read_dir(proc).ok()? {
        let entry = entry.ok()?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        stats.extend(match std::fs::read(entry.path().join("stat")) {
            Ok(stat) => Some(parse_proc_stat(pid, &stat)?),
            Err(err) => unreadable_stat(pid, &err)?,
        });
    }
    Some(stats)
}

/// What a failed read of `pid`'s stat leaves to count: nothing for a process
/// reaped since the listing (ENOENT) or since the stat was opened (ESRCH);
/// for one `hidepid=1` hides, a live process in the group and session
/// getpgid and getsid still report; None, failing the scan closed, when the
/// process cannot be placed.
#[cfg(target_os = "linux")]
fn unreadable_stat(pid: libc::pid_t, err: &io::Error) -> Option<Option<ProcStat>> {
    if err.kind() == io::ErrorKind::NotFound || err.raw_os_error() == Some(libc::ESRCH) {
        return Some(None);
    }
    if err.kind() != io::ErrorKind::PermissionDenied {
        return None;
    }
    // SAFETY: getpgid and getsid read no memory of ours.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let (pgrp, session) = unsafe { (libc::getpgid(pid), libc::getsid(pid)) };
    if pgrp == -1 || session == -1 {
        let gone = io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        return gone.then_some(None);
    }
    Some(Some(ProcStat {
        pid,
        // Unknown: the process is another user's, not the command's.
        ppid: 0,
        pgrp,
        session,
        start: None,
        live: true,
    }))
}

/// Parses `pid (comm) state ppid pgrp session ... starttime ...` (starttime is
/// field 22), reading only the ASCII suffix after the last `)`, since `comm`
/// may hold spaces, `)` and raw bytes.
#[cfg(target_os = "linux")]
fn parse_proc_stat(pid: libc::pid_t, stat: &[u8]) -> Option<ProcStat> {
    let close = stat.iter().rposition(|&byte| byte == b')')?;
    let suffix = std::str::from_utf8(&stat[close + 1..]).ok()?;
    let mut fields = suffix.split_whitespace();
    let state = fields.next()?;
    Some(ProcStat {
        pid,
        ppid: fields.next()?.parse().ok()?,
        pgrp: fields.next()?.parse().ok()?,
        session: fields.next()?.parse().ok()?,
        start: fields.nth(15).and_then(|field| field.parse().ok()),
        live: !matches!(state, "Z" | "X" | "x"),
    })
}

/// Whether every process left in group `pgid` is a zombie or in exit, which
/// it cannot leave. False when the group cannot be listed or a member's state
/// cannot be read (another user's process, for one), so a live member that
/// refused a signal is never taken for one that has ended.
#[cfg(target_os = "macos")]
fn list_pgrp_pids(pgid: libc::pid_t, initial_cap: usize) -> Option<Vec<libc::pid_t>> {
    use std::mem::size_of;

    let mut pids: Vec<libc::pid_t> = vec![0; initial_cap];
    loop {
        let bytes = (pids.len() * size_of::<libc::pid_t>()) as libc::c_int;
        // SAFETY: `pids` holds `bytes` bytes and the call writes at most
        // that many. It returns the number of pids, zombies included, and 0
        // on failure.
        let listed = unsafe { libc::proc_listpgrppids(pgid, pids.as_mut_ptr().cast(), bytes) };
        if listed <= 0 {
            return None;
        }
        let count = listed as usize;
        if count < pids.len() {
            pids.truncate(count);
            return Some(pids);
        }
        pids.resize(pids.len() * 2, 0);
    }
}

#[cfg(target_os = "macos")]
pub(super) fn group_has_exited(pgid: libc::pid_t) -> bool {
    group_has_exited_from(list_pgrp_pids(pgid, 16))
}

#[cfg(target_os = "macos")]
fn group_has_exited_from(pids: Option<Vec<libc::pid_t>>) -> bool {
    /// `PROC_FLAG_INEXIT` in `<sys/proc_info.h>`, which libc does not export.
    const PROC_FLAG_INEXIT: u32 = 4;
    use std::mem::size_of;

    let Some(pids) = pids else {
        return false;
    };
    pids.into_iter().all(|pid| {
        // SAFETY: an all-zero proc_bsdinfo is a valid value.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: the call writes at most `size` bytes into `info`; the
        // argument 1 asks it to describe a zombie too.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                1,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        if written == size {
            info.pbi_status == libc::SZOMB || info.pbi_flags & PROC_FLAG_INEXIT != 0
        } else {
            // A member reaped since the listing has gone.
            written == 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        }
    })
}

/// Whether every process left in group `pgid` is a zombie or dead. False when
/// `/proc` cannot be listed or a member's state cannot be read, so a live
/// member is never taken for one that has ended. A process hidden by a
/// `hidepid` mount of `/proc` is not seen.
#[cfg(target_os = "linux")]
pub(super) fn group_has_exited(pgid: libc::pid_t) -> bool {
    group_has_exited_in(std::path::Path::new("/proc"), pgid)
}

#[cfg(target_os = "linux")]
fn hidden_pid_blocks_group_exit(
    pgid: libc::pid_t,
    getpgid_res: libc::pid_t,
    last_errno: Option<i32>,
) -> bool {
    getpgid_res == pgid || (getpgid_res == -1 && last_errno != Some(libc::ESRCH))
}

#[cfg(target_os = "linux")]
fn read_getpgid(pid: libc::pid_t) -> (libc::pid_t, Option<i32>) {
    // SAFETY: getpgid reads no memory of ours.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let group = unsafe { libc::getpgid(pid) };
    (group, io::Error::last_os_error().raw_os_error())
}

#[cfg(target_os = "linux")]
fn group_has_exited_in(proc_root: &std::path::Path, pgid: libc::pid_t) -> bool {
    group_has_exited_with(proc_root, pgid, std::fs::read, read_getpgid)
}

#[cfg(target_os = "linux")]
fn group_has_exited_with(
    proc_root: &std::path::Path,
    pgid: libc::pid_t,
    mut read_stat: impl FnMut(std::path::PathBuf) -> io::Result<Vec<u8>>,
    mut get_pgid: impl FnMut(libc::pid_t) -> (libc::pid_t, Option<i32>),
) -> bool {
    let Ok(entries) =
        std::fs::read_dir(proc_root).and_then(|rd| rd.collect::<io::Result<Vec<_>>>())
    else {
        return false;
    };
    for entry in entries {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .filter(|name| name.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|name| name.parse::<libc::pid_t>().ok())
        else {
            continue;
        };
        let stat = match read_stat(entry.path().join("stat")) {
            Ok(stat) => stat,
            // Reaped since the listing.
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            // `hidepid=1` lists another user's process but hides its stat;
            // getpgid still answers. Its state is unknown, so a member of
            // the group counts as live.
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                let (group, errno) = get_pgid(pid);
                if hidden_pid_blocks_group_exit(pgid, group, errno) {
                    return false;
                }
                continue;
            }
            Err(_) => return false,
        };
        if proc_stat_live_in_group(&stat, pgid) {
            return false;
        }
    }
    true
}

/// Whether a Linux `/proc/<pid>/stat` payload describes a live member of
/// `pgid`. Reads only the ASCII suffix after the last `)` so raw non-UTF-8
/// bytes in `comm` never hide group exit; fails closed on malformed fields.
#[cfg(target_os = "linux")]
fn proc_stat_live_in_group(stat: &[u8], pgid: libc::pid_t) -> bool {
    parse_proc_stat(0, stat).is_none_or(|member| member.pgrp == pgid && member.live)
}

#[cfg(all(target_os = "linux", test))]
mod tests;

#[cfg(windows)]
fn win32_check(ok: bool) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
unsafe fn win32_handle(
    raw: windows_sys::Win32::Foundation::HANDLE,
) -> io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;

    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(std::os::windows::io::OwnedHandle::from_raw_handle(raw))
    }
}

#[cfg(windows)]
impl ProcessTree {
    /// Stops every process in the job. Windows has no polite stop for a
    /// console tree, so this is the same as [`ProcessTree::kill`].
    pub(super) fn terminate(&self) -> io::Result<()> {
        self.kill()
    }

    /// Stops every process in the job.
    pub(super) fn kill(&self) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;

        // SAFETY: the job handle is owned by `self` and open.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        win32_check(unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) } != 0)
    }

    /// Puts a child spawned with `CREATE_SUSPENDED` into a new job, then
    /// resumes it.
    fn adopt(child: &Child) -> io::Result<Self> {
        Self::adopt_with_resumer(child, resume_threads)
    }

    fn adopt_with_resumer(
        child: &Child,
        resume: impl FnOnce(u32) -> io::Result<()>,
    ) -> io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};

        let process = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("the new process has no handle"))?;
        // SAFETY: null attributes and name ask for an unnamed job with
        // default security; `job` is a new, open handle nothing else owns.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let job = unsafe { win32_handle(CreateJobObjectW(std::ptr::null(), std::ptr::null())) }?;
        // SAFETY: both handles are open for the duration of the call.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        win32_check(unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } != 0)?;
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("the new process has no id"))?;
        let tree = Self { job };
        if let Err(err) = resume(pid) {
            // A thread resumed before the failure may have started children.
            let _ = tree.kill();
            return Err(err);
        }
        Ok(tree)
    }
}

/// Resumes every thread of process `pid`. Rust's `Command` keeps the handle
/// of the suspended main thread to itself, so the threads are found by
/// snapshot.
#[cfg(windows)]
fn resume_threads(pid: u32) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    // SAFETY: a thread snapshot takes no pointers; handle is newly owned.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let snapshot = unsafe { win32_handle(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)) }?;
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut resumed = false;
    // SAFETY: `entry` is a writable THREADENTRY32 with `dwSize` set.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: OpenThread takes no pointers; handle is newly owned.
            let thread =
                // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                unsafe { win32_handle(OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID)) }?;
            // SAFETY: `thread` is open with THREAD_SUSPEND_RESUME access.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            win32_check(unsafe { ResumeThread(thread.as_raw_handle()) } != u32::MAX)?;
            resumed = true;
        }
        // SAFETY: as for Thread32First.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } != 0;
    }
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other(
            "no thread of the new process was found to resume",
        ))
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_wait_unreaped_polling_and_sigcont_error_filter() {
        let mut child = Command::new("sh")
            .args(["-c", "sleep 0.05"])
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        assert!(wait_unreaped_with(pid, None).await);
        let _ = child.wait().await;

        assert!(ignore_sigcont_exiting_error(Ok(())).is_ok());
        assert!(
            ignore_sigcont_exiting_error(Err(io::Error::from_raw_os_error(libc::ESRCH))).is_ok()
        );
        let eperm = ignore_sigcont_exiting_error(Err(io::Error::from_raw_os_error(libc::EPERM)));
        assert_eq!(eperm.is_ok(), cfg!(target_os = "macos"));
        assert!(
            ignore_sigcont_exiting_error(Err(io::Error::from_raw_os_error(libc::EINVAL))).is_err()
        );

        let missing_tree = ProcessTree {
            pgid: libc::pid_t::MAX,
            #[cfg(target_os = "linux")]
            tracked: Default::default(),
            #[cfg(target_os = "linux")]
            scan_failed: Default::default(),
        };
        assert_eq!(
            missing_tree.signal(0).unwrap_err().raw_os_error(),
            Some(libc::ESRCH)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_list_pgrp_pids_handles_empty_and_resizes_buffer() {
        assert!(list_pgrp_pids(-1, 16).is_none());
        assert!(!group_has_exited_from(None));
        // SAFETY: `getpgrp` reads no memory.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let pgrp = unsafe { libc::getpgrp() };
        assert!(!list_pgrp_pids(pgrp, 1).unwrap().is_empty());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_process_tree_error_helpers() {
        assert!(win32_check(false).is_err());
        // SAFETY: null handle is rejected before `OwnedHandle::from_raw_handle`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        assert!(unsafe { win32_handle(std::ptr::null_mut()) }.is_err());
        assert!(resume_threads(u32::MAX).is_err());

        use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "exit", "0"]);
        cmd.creation_flags(hermes_core::subprocess::windows_no_window_creation_flags(
            CREATE_SUSPENDED,
        ));
        let mut child = cmd.spawn().unwrap();
        assert!(
            ProcessTree::adopt_with_resumer(&child, |_| Err(io::Error::other("resume failed")))
                .is_err()
        );
        assert!(
            kill_child_on_err::<()>(&mut child, Err(io::Error::other("adopt failed"))).is_err()
        );
        let _ = child.wait().await;
    }
}
