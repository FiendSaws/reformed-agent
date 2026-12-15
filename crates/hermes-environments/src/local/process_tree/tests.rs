use super::{
    group_has_exited_in, group_has_exited_with, hidden_pid_blocks_group_exit, parse_proc_stat,
    proc_stat_live_in_group, proc_stats, proc_stats_in, read_getpgid, unreadable_stat, ProcStat,
    ProcessTree,
};
use std::io;

/// A tree whose own group is `pgid`, tracking nothing yet.
fn tree_of(pgid: libc::pid_t) -> ProcessTree {
    ProcessTree {
        pgid,
        tracked: Default::default(),
        scan_failed: Default::default(),
    }
}

/// Makes `tree` track `session`, as if a scan had found it.
fn track(tree: &ProcessTree, session: libc::pid_t) {
    tree.tracked.lock().unwrap().sessions.insert(session);
}

/// The sessions `tree` tracks, sorted.
fn tracked(tree: &ProcessTree) -> Vec<libc::pid_t> {
    let mut tracked: Vec<_> = tree
        .tracked
        .lock()
        .unwrap()
        .sessions
        .iter()
        .copied()
        .collect();
    tracked.sort_unstable();
    tracked
}

/// A process as `/proc/<pid>/stat` lists it, started `start` clock ticks
/// after boot.
fn row(
    pid: libc::pid_t,
    ppid: libc::pid_t,
    pgrp: libc::pid_t,
    session: libc::pid_t,
    start: u64,
) -> ProcStat {
    let stat =
        format!("{pid} (fake) S {ppid} {pgrp} {session} 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {start}\n");
    parse_proc_stat(pid, stat.as_bytes()).unwrap()
}

/// A failed scan may have missed a session whose leader's parent has
/// since gone, which no later scan can find, so the sessions never read
/// as ended after one, even once a later scan succeeds.
#[test]
fn a_failed_session_scan_does_not_read_as_ended() {
    let tree = tree_of(libc::pid_t::MAX);
    tree.signal_sessions_in(Some(Vec::new()), 0);
    assert!(tree.sessions_ended());
    tree.signal_sessions_in(None, 0);
    assert!(!tree.sessions_ended());
    tree.signal_sessions_in(Some(Vec::new()), 0);
    assert!(!tree.sessions_ended());
}

/// Only a session whose leader's parent is a member, or is in a session
/// already found, is tracked; one an unrelated process leads is not.
/// The pids are above any kernel's pid_max, and signal 0 sends nothing.
#[test]
fn signal_sessions_tracks_only_sessions_members_started() {
    let max = libc::pid_t::MAX;
    let stat = |pid, ppid, pgrp, session| row(pid, ppid, pgrp, session, 100);
    let tree = tree_of(max);
    tree.signal_sessions_in(
        Some(vec![
            // The tree's shell, in its own group.
            stat(max, 1, max, max - 9),
            // A session the shell started, and one started inside it.
            stat(max - 1, max, max - 1, max - 1),
            stat(max - 2, max - 1, max - 2, max - 2),
            // An unrelated leader, and a member of the shell's session
            // outside its group, which counts for nothing.
            stat(max - 3, 1, max - 3, max - 3),
            stat(max - 4, 1, max - 4, max - 9),
            stat(max - 5, max - 4, max - 5, max - 5),
        ]),
        0,
    );
    assert_eq!(tracked(&tree), [max - 2, max - 1]);
}

/// A tracked session's id may be freed between scans and taken by an
/// unrelated process that runs `setsid`. The session is then forgotten
/// without signalling its groups, and the tree does not read as ended,
/// since processes left in it cannot be told from the command's. The
/// pids are above any kernel's pid_max, and signal 0 sends nothing.
#[test]
fn a_session_id_reused_between_scans_is_not_signalled() {
    let max = libc::pid_t::MAX;
    let tree = tree_of(max);
    // The shell, and a session it started.
    tree.signal_sessions_in(
        Some(vec![
            row(max, 1, max, max - 9, 100),
            row(max - 1, max, max - 1, max - 1, 200),
        ]),
        0,
    );
    assert_eq!(tracked(&tree), [max - 1]);
    // That session's processes have gone; a stranger given its id leads
    // a session of its own, with a child in a group of its own.
    tree.signal_sessions_in(
        Some(vec![
            row(max, 1, max, max - 9, 100),
            row(max - 1, 1, max - 1, max - 1, 900),
            row(max - 2, max - 1, max - 2, max - 1, 901),
        ]),
        0,
    );
    assert!(tracked(&tree).is_empty());
    assert!(!tree.sessions_ended());
}

/// A tracked session stays tracked whilst a process an earlier scan saw
/// in it is still listed with the same start time, and processes started
/// in it since, and the sessions they start, count as the command's.
#[test]
fn a_session_held_by_a_member_seen_before_stays_tracked() {
    let max = libc::pid_t::MAX;
    let tree = tree_of(max);
    let shell = || row(max, 1, max, max - 9, 100);
    tree.signal_sessions_in(
        Some(vec![shell(), row(max - 1, max, max - 1, max - 1, 200)]),
        0,
    );
    tree.signal_sessions_in(
        Some(vec![
            shell(),
            row(max - 1, max, max - 1, max - 1, 200),
            row(max - 2, max - 1, max - 2, max - 1, 300),
            row(max - 3, max - 2, max - 3, max - 3, 400),
        ]),
        0,
    );
    assert_eq!(tracked(&tree), [max - 3, max - 1]);
    // The leader has gone; the child seen at the last scan holds the id.
    tree.signal_sessions_in(
        Some(vec![
            shell(),
            row(max - 2, 1, max - 2, max - 1, 300),
            row(max - 3, 1, max - 3, max - 3, 400),
        ]),
        0,
    );
    assert_eq!(tracked(&tree), [max - 3, max - 1]);
    assert!(tree.sessions_ended());
}

/// This test's own process as `/proc` lists it, with its parent, group and
/// session replaced, so it keeps its pid and start time.
fn me_as(ppid: libc::pid_t, pgrp: libc::pid_t, session: libc::pid_t) -> ProcStat {
    let me = std::process::id() as libc::pid_t;
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let (_, suffix) = stat.rsplit_once(')').unwrap();
    let mut fields: Vec<String> = suffix.split_whitespace().map(String::from).collect();
    fields[1] = ppid.to_string();
    fields[2] = pgrp.to_string();
    fields[3] = session.to_string();
    let stat = format!("{me} (me) {}\n", fields.join(" "));
    parse_proc_stat(me, stat.as_bytes()).unwrap()
}

/// A member that leaves its session by `setsid` after the last scan is
/// still seen live, so the tree does not read as ended. This test's own
/// process plays the member, listed in a session the shell started whose
/// ids are above any kernel's pid_max; signal 0 sends nothing.
#[test]
fn a_member_that_leaves_by_setsid_after_the_last_scan_does_not_read_as_ended() {
    let max = libc::pid_t::MAX;
    let tree = tree_of(max);
    tree.signal_sessions_in(
        Some(vec![
            row(max, 1, max, max - 9, 100),
            row(max - 1, max, max - 1, max - 1, 200),
            me_as(max - 1, max - 1, max - 1),
        ]),
        0,
    );
    assert_eq!(tracked(&tree), [max - 1]);
    // The live process table has nothing in that session: every other
    // member has gone, and this one is in a session of its own.
    assert!(!tree.sessions_ended());
}

/// A member a scan saw that leaves by `setsid` before the next scan, once
/// its parent has gone, is still the command's: the next scan tracks the
/// session it leads, so its group is signalled, and remembers it, so the
/// tree does not read as ended whilst it lives. This test's own process
/// plays the member; the other ids are above any kernel's pid_max, and
/// signal 0 sends nothing.
#[test]
fn a_member_that_leaves_by_setsid_between_scans_is_still_signalled() {
    let max = libc::pid_t::MAX;
    let me = std::process::id() as libc::pid_t;
    let tree = tree_of(max);
    let shell = || row(max, 1, max, max - 9, 100);
    tree.signal_sessions_in(
        Some(vec![
            shell(),
            row(max - 1, max, max - 1, max - 1, 200),
            me_as(max - 1, max - 1, max - 1),
        ]),
        0,
    );
    assert_eq!(tracked(&tree), [max - 1]);
    // Its session's leader has gone, and it leads a session of its own.
    tree.signal_sessions_in(Some(vec![shell(), me_as(1, me, me)]), 0);
    assert_eq!(tracked(&tree), [me]);
    assert!(!tree.sessions_ended());
}

/// A member a scan saw whose stat turns unreadable before the next scan
/// (`hidepid=1`, once it is not dumpable), and which has left by then,
/// cannot be told from a stranger given its pid, so the tree never reads
/// as ended. This test's own process plays the member, listed first in a
/// session the shell started whose ids are above any kernel's pid_max,
/// then in its real group and session; signal 0 sends nothing.
#[test]
fn a_member_whose_stat_turns_unreadable_does_not_read_as_ended() {
    let max = libc::pid_t::MAX;
    let me = std::process::id() as libc::pid_t;
    let tree = tree_of(max);
    let shell = || row(max, 1, max, max - 9, 100);
    tree.signal_sessions_in(
        Some(vec![
            shell(),
            row(max - 1, max, max - 1, max - 1, 200),
            me_as(max - 1, max - 1, max - 1),
        ]),
        0,
    );
    let denied = io::Error::from(io::ErrorKind::PermissionDenied);
    let hidden = unreadable_stat(me, &denied).unwrap().unwrap();
    tree.signal_sessions_in(Some(vec![shell(), hidden]), 0);
    assert!(!tree.sessions_ended());
}

/// A member whose stat is unreadable from the first scan that lists it
/// (`hidepid=1`, not dumpable) is never remembered, so one that then leaves
/// the tree's group and sessions is not seen again: the tree never reads as
/// ended. This test's own process plays the member, first in the tree's
/// group, then in a session of its own; signal 0 sends nothing.
#[test]
fn a_member_unreadable_from_the_first_scan_does_not_read_as_ended() {
    let me = std::process::id() as libc::pid_t;
    let denied = io::Error::from(io::ErrorKind::PermissionDenied);
    let hide = || unreadable_stat(me, &denied).unwrap().unwrap();
    let mut hidden = hide();
    let tree = tree_of(hidden.pgrp);
    tree.signal_sessions_in(Some(vec![hide()]), 0);
    hidden.pgrp = libc::pid_t::MAX - 1;
    hidden.session = libc::pid_t::MAX - 1;
    tree.signal_sessions_in(Some(vec![hidden]), 0);
    assert!(!tree.sessions_ended());
}

/// A member a scan saw that moves to a group of its own by `setpgid`,
/// outside every tracked session, is not signalled, since its new group
/// may hold strangers, but stays remembered, so the tree does not read as
/// ended whilst it lives. This test's own process plays the member; the
/// other ids are above any kernel's pid_max, and signal 0 sends nothing.
#[test]
fn a_member_that_leaves_by_setpgid_between_scans_is_remembered() {
    let max = libc::pid_t::MAX;
    let me = std::process::id() as libc::pid_t;
    let tree = tree_of(max);
    let shell = || row(max, 1, max, max - 9, 100);
    tree.signal_sessions_in(Some(vec![shell(), me_as(max, max, max - 9)]), 0);
    tree.signal_sessions_in(Some(vec![shell(), me_as(max, me, max - 9)]), 0);
    assert!(tracked(&tree).is_empty());
    assert!(!tree.sessions_ended());
}

/// A tracked session reads as ended only once no live process is left in
/// it: this test's own session has one, an unused session id has none.
#[test]
fn a_session_with_a_live_member_does_not_read_as_ended() {
    let me = std::process::id() as libc::pid_t;
    let own = proc_stats()
        .unwrap()
        .into_iter()
        .find(|p| p.pid == me)
        .unwrap()
        .session;
    let tree = tree_of(libc::pid_t::MAX);
    track(&tree, own);
    assert!(!tree.sessions_ended());
    let tree = tree_of(libc::pid_t::MAX);
    track(&tree, libc::pid_t::MAX);
    assert!(tree.sessions_ended());
}

/// A stat that cannot be parsed makes the scan fail closed; a name that
/// is not a pid, or a pid whose stat has gone, is skipped.
#[test]
fn proc_stats_fails_closed_on_a_stat_it_cannot_parse() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["self", "123", "125"] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
    }
    std::fs::write(dir.path().join("123/stat"), "123 (ok) S 1 123 123\n").unwrap();
    assert_eq!(proc_stats_in(dir.path()).unwrap().len(), 1);
    std::fs::create_dir(dir.path().join("124")).unwrap();
    std::fs::write(dir.path().join("124/stat"), "124 (truncated").unwrap();
    assert!(proc_stats_in(dir.path()).is_none());
}

/// A remembered session with no process left in it is forgotten, and
/// the tree reads as ended.
#[test]
fn signal_sessions_forgets_a_session_with_no_live_member() {
    let tree = tree_of(libc::pid_t::MAX);
    track(&tree, libc::pid_t::MAX);
    tree.signal_sessions(0);
    assert!(tracked(&tree).is_empty());
    assert!(tree.sessions_ended());
}

/// A stat hidden from this user (`hidepid=1`) counts as a live process in
/// the group and session getpgid and getsid report; a read that fails
/// otherwise makes the scan fail closed.
#[test]
fn an_unreadable_stat_counts_as_live_or_fails_the_scan() {
    let denied = io::Error::from(io::ErrorKind::PermissionDenied);
    let me = std::process::id() as libc::pid_t;
    let hidden = unreadable_stat(me, &denied).unwrap().unwrap();
    // SAFETY: getpgrp and getsid read no memory of ours.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let (pgrp, session) = unsafe { (libc::getpgrp(), libc::getsid(0)) };
    assert_eq!(hidden.pgrp, pgrp);
    assert_eq!(hidden.session, session);
    assert!(hidden.live);
    // Reaped since the listing.
    assert!(unreadable_stat(libc::pid_t::MAX, &denied)
        .unwrap()
        .is_none());
    let gone = io::Error::from(io::ErrorKind::NotFound);
    assert!(unreadable_stat(me, &gone).unwrap().is_none());
    // Reaped between the open and the read of its stat.
    let reaped = io::Error::from_raw_os_error(libc::ESRCH);
    assert!(unreadable_stat(me, &reaped).unwrap().is_none());
    let other = io::Error::from(io::ErrorKind::Other);
    assert!(unreadable_stat(me, &other).is_none());
}

#[test]
fn proc_stat_parser_skips_non_utf8_comm_and_fails_closed() {
    assert!(!proc_stat_live_in_group(
        b"123 (bad\xff)name) S 1 999 999\n",
        42
    ));
    assert!(proc_stat_live_in_group(
        b"123 (bad\xff)name) S 1 42 42\n",
        42
    ));
    assert!(!proc_stat_live_in_group(
        b"123 (bad\xff)name) Z 1 42 42\n",
        42
    ));
    assert!(proc_stat_live_in_group(b"123 (truncated", 42));
    assert!(proc_stat_live_in_group(b"123 (bad) S 1 badpgrp\n", 42));
}

#[test]
fn group_has_exited_in_handles_missing_proc_unreadable_and_hidden_stats() {
    assert!(!hidden_pid_blocks_group_exit(42, -1, Some(libc::ESRCH)));
    assert!(hidden_pid_blocks_group_exit(42, 42, None));
    assert!(hidden_pid_blocks_group_exit(42, -1, Some(libc::EPERM)));
    assert!(!hidden_pid_blocks_group_exit(42, 99, None));
    assert!(read_getpgid(0).0 >= 0);

    let dir = tempfile::tempdir().unwrap();
    assert!(!group_has_exited_in(&dir.path().join("missing"), 42));

    // A stat entry that is a directory fails with EISDIR even as root.
    let dir_stat = dir.path().join("1234").join("stat");
    std::fs::create_dir_all(&dir_stat).unwrap();
    assert!(!group_has_exited_in(dir.path(), 42));
    std::fs::remove_dir_all(dir.path().join("1234")).unwrap();

    // Inject PermissionDenied + getpgid results so the hidepid fallback works under root too.
    let hidden_dir = dir.path().join("5678");
    std::fs::create_dir(&hidden_dir).unwrap();
    assert!(group_has_exited_with(
        dir.path(),
        42,
        |_| Err(io::Error::from(io::ErrorKind::PermissionDenied)),
        |_| (-1, Some(libc::ESRCH)),
    ));
    assert!(!group_has_exited_with(
        dir.path(),
        42,
        |_| Err(io::Error::from(io::ErrorKind::PermissionDenied)),
        |_| (42, None),
    ));
}

#[test]
fn kill_group_refuses_the_callers_group() {
    // Signal zero only checks permissions, even if the guard regresses.
    // SAFETY: getpgrp takes no arguments and always succeeds.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let own = unsafe { libc::getpgrp() };
    for group in [0, own] {
        let err = super::kill_group(group, 0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
