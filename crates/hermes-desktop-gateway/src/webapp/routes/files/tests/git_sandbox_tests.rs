use std::collections::BTreeSet;
use std::ffi::OsStr;
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use hermes_core::git::{GitRead, LazyFetchGuard};
#[cfg(target_os = "linux")]
use rustix::fs::FileType;

use super::super::git::{
    open_repo, repo_dir, untracked_lines_pinned, untracked_lines_with, walk_entries,
};
use super::super::git_parse::{
    filter_status_entries, git_pathspecs_with, numstat_counts_bytes, parse_branch_headers,
};
#[cfg(target_os = "linux")]
use super::super::git_sandbox::resolve_git_binary;
use super::super::git_sandbox::{
    apply_git_isolation, init_child_process_group, resolve_git_binary_in, run_git_capped,
    syscall_ok, ChildGroup, SandboxedGit,
};
#[cfg(target_os = "linux")]
use super::super::git_sandbox_linux::{
    allow_system_path, apply_landlock_child_fds, check_repo_sandbox_isolation,
    create_ruleset_for_abi, landlock_abi, LANDLOCK_HANDLED_FS_V3,
};
use super::super::roots::RefusedEntry;
use super::{at, commit_all, roots, run, tree};

#[test]
fn resolve_git_binary_in_checks_executable_files() {
    let t = tree();
    let dir_named_git = t.root.join("dir_bin");
    std::fs::create_dir_all(dir_named_git.join("git")).unwrap();
    let bin_dir = t.root.join("fake_bin");
    std::fs::create_dir(&bin_dir).unwrap();
    let fake_git = bin_dir.join("git");
    std::fs::write(&fake_git, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(resolve_git_binary_in(OsStr::new("")), None);
    assert_eq!(
        resolve_git_binary_in(&std::env::join_paths([&dir_named_git, &bin_dir]).unwrap()),
        None
    );
    std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(resolve_git_binary_in(bin_dir.as_os_str()), Some(fake_git));
}

#[test]
fn apply_git_isolation_uses_env_clear_and_hardening_flags() {
    std::env::set_var("HERMES_POISON_TEST_VAR", "secret");
    let drivers = BTreeSet::from(["filter.evil".to_owned()]);
    for (guard, read) in [
        (LazyFetchGuard::Flag, GitRead::Status),
        (LazyFetchGuard::NoPromisorRemote, GitRead::Diff),
        (LazyFetchGuard::NoPromisorRemote, GitRead::RevParse),
    ] {
        let mut cmd = Command::new("true");
        apply_git_isolation(&mut cmd, guard, read, &drivers);
        assert!(cmd
            .get_envs()
            .any(|(k, v)| k == "GIT_CONFIG_COUNT" && v == Some(OsStr::new("4"))));
        assert!(cmd
            .get_envs()
            .any(|(k, v)| k == "GIT_NO_LAZY_FETCH" && v == Some(OsStr::new("1"))));
        assert!(!cmd.get_envs().any(|(k, _)| k == "HERMES_POISON_TEST_VAR"));
        for flag in [
            "core.hooksPath=/dev/null",
            "core.fsmonitor=false",
            "protocol.allow=never",
            "core.attributesfile=/dev/null",
            "core.excludesfile=/dev/null",
            "core.pager=cat",
            "diff.orderFile=/dev/null",
            "mailmap.file=",
            "core.commentFile=",
            "blame.ignoreRevsFile=",
            "commit.template=",
        ] {
            assert!(cmd.get_args().any(|a| a == flag), "missing {flag}");
        }
        if guard == LazyFetchGuard::Flag {
            assert!(cmd.get_args().any(|a| a == "--no-lazy-fetch"));
        }
    }
    std::env::remove_var("HERMES_POISON_TEST_VAR");
}

fn wrap_cmd(bin: &OsStr) -> SandboxedGit {
    let mut s = SandboxedGit {
        cmd: Command::new(bin),
        _guard: None,
    };
    let _ = s.get_program();
    s.stdin(std::process::Stdio::null());
    s
}

#[test]
fn run_git_capped_handles_timeout_oversize_and_exit_status() {
    let t = tree();
    let now = std::time::Instant::now;
    assert_eq!(
        run_git_capped(wrap_cmd(OsStr::new("false")), &[] as &[&str], now()),
        None
    );
    assert_eq!(
        run_git_capped(
            wrap_cmd(OsStr::new("false")),
            &[] as &[&str],
            now() + Duration::from_secs(2)
        ),
        Some((false, Vec::new()))
    );
    assert_eq!(
        run_git_capped(
            wrap_cmd(t.root.join("missing-bin-xyz").as_os_str()),
            &[] as &[&str],
            now() + Duration::from_secs(1)
        ),
        None
    );
    assert_eq!(
        run_git_capped(
            wrap_cmd(OsStr::new("sleep")),
            &["5"],
            now() + Duration::from_millis(40)
        ),
        None
    );
    assert_eq!(
        run_git_capped(
            wrap_cmd(OsStr::new("dd")),
            &["if=/dev/zero", "bs=65536", "count=65"],
            now() + Duration::from_secs(5),
        ),
        None
    );
}

#[test]
fn run_git_capped_and_child_group_terminate_descendants() {
    use std::os::unix::process::CommandExt as _;
    let now = std::time::Instant::now;
    assert!(syscall_ok(true).is_ok());
    assert!(syscall_ok(false).is_err());
    assert_eq!(
        run_git_capped(
            wrap_cmd(OsStr::new("sh")),
            &["-c", "sleep 30"],
            now() + Duration::from_millis(60),
        ),
        None
    );
    assert_eq!(
        run_git_capped(
            wrap_cmd(OsStr::new("sh")),
            &["-c", "sleep 30 &"],
            now() + Duration::from_millis(500),
        ),
        Some((true, Vec::new()))
    );
    let mut cmd = Command::new("sleep");
    cmd.arg("30");
    // SAFETY: pre_exec only invokes async-signal-safe setpgid(0, 0).
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        cmd.pre_exec(init_child_process_group);
    }
    let start = std::time::Instant::now();
    drop(ChildGroup::new(cmd.spawn().unwrap()));
    assert!(start.elapsed() < Duration::from_secs(2));
    let fallback = Command::new("sleep").arg("5").spawn().unwrap();
    let fb_start = std::time::Instant::now();
    drop(ChildGroup {
        child: Some(fallback),
        pgid: 0,
    });
    assert!(fb_start.elapsed() < Duration::from_secs(2));
    let mut empty = ChildGroup {
        child: None,
        pgid: 0,
    };
    empty.kill_and_reap();
    assert!(empty.pgid == 0);
}

#[test]
fn run_git_capped_kills_grandchild_when_leader_exits_zero() {
    let t = tree();
    let pid_file = t.root.join("gc.pid");
    let script = format!(
        "sleep 30 </dev/null >/dev/null 2>&1 & printf '%s\\n' \"$!\" > \"{}\"; echo ok",
        pid_file.display()
    );
    let out = run_git_capped(
        wrap_cmd(OsStr::new("sh")),
        &["-c", &script],
        std::time::Instant::now() + Duration::from_secs(2),
    );
    assert_eq!(out, Some((true, b"ok\n".to_vec())));
    let pid: libc::pid_t = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    // SAFETY: `kill(pid, 0)` only checks whether the recorded grandchild PID still exists.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(std::time::Instant::now() < deadline, "grandchild survived");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_syscall_ok_and_child_fds_cover_errors() {
    let dev_null_fd: std::os::fd::OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
    assert!(syscall_ok(true).is_ok());
    assert!(syscall_ok(false).is_err());
    assert!(apply_landlock_child_fds(-1, -1, -1, -1).is_err());
    assert!(apply_landlock_child_fds(dev_null_fd.as_raw_fd(), -1, -1, -1).is_err());
}

#[cfg(target_os = "linux")]
fn assert_landlock_sandbox_blocks_truncate_and_net(repo: &Path, fs_mask: u64, abi: i64) {
    assert!(std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open("/dev/null")
        .is_ok());
    if fs_mask == LANDLOCK_HANDLED_FS_V3 {
        let err = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(repo.join("src/main.rs"))
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }
    if abi >= 4 {
        let err = std::net::TcpListener::bind("127.0.0.1:0").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_landlock_child_subprocess_exercises_apply_landlock_child_fds() {
    if let Some(git_bin) = resolve_git_binary().filter(|_| landlock_abi() >= 1) {
        landlock_child_runs_git_under_the_ruleset(&git_bin);
    }
}

#[cfg(target_os = "linux")]
fn landlock_child_runs_git_under_the_ruleset(git_bin: &Path) {
    if std::env::var_os("HERMES_TEST_LANDLOCK_CHILD").is_none() {
        let exe = std::env::current_exe().unwrap();
        let status = Command::new(exe)
            .env("HERMES_TEST_LANDLOCK_CHILD", "1")
            .args([
                "--exact",
                "webapp::routes::files::tests::git_sandbox_tests::linux_landlock_child_subprocess_exercises_apply_landlock_child_fds",
            ])
            .status()
            .unwrap();
        assert!(status.success(), "landlock child test failed: {status}");
        return;
    }
    let t = tree();
    let repo = t.root.join("proj");
    run(&repo, &["init", "-q", "-b", "main"]);
    commit_all(&repo);
    let r = roots(&t);
    let dir = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();
    let pinned = open_repo(&dir, &r.refused).unwrap();
    let abi = landlock_abi();
    let (ruleset, fs_mask) =
        create_ruleset_for_abi(git_bin, &pinned, abi, &r.refused).expect("landlock available");
    let ld_so_conf = Path::new("/etc/ld.so.conf").exists();
    if let Some(prof_dir) = std::env::var_os("LLVM_PROFILE_FILE")
        .as_deref()
        .and_then(|p| Path::new(p).parent().filter(|d| d.is_dir()))
    {
        let _ = allow_system_path(&ruleset, prof_dir, FileType::Directory, fs_mask, &[]);
    }
    let (top, git, common) = (
        pinned.top_fd.as_raw_fd(),
        pinned.git_dir_fd.as_raw_fd(),
        pinned.common_dir_fd.as_raw_fd(),
    );
    assert!(init_child_process_group().is_ok());
    assert!(apply_landlock_child_fds(top, git, common, -1).is_err());
    assert!(apply_landlock_child_fds(top, git, common, ruleset.into_raw_fd()).is_ok());
    assert_landlock_sandbox_blocks_truncate_and_net(&repo, fs_mask, abi);
    // Only the loader and git's own libraries are granted: no library tree and no other file.
    for outside in ["/lib", "/usr/lib"] {
        let err = std::fs::read_dir(outside).unwrap_err();
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{outside}"
        );
    }
    let mut outside_files = vec!["/etc/passwd"];
    if ld_so_conf {
        outside_files.push("/etc/ld.so.conf");
    }
    for outside in outside_files {
        let err = std::fs::read(outside).unwrap_err();
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{outside}"
        );
    }
    // The granted closure is enough for git itself to start and read the repository.
    let mut cmd = Command::new(git_bin);
    apply_git_isolation(
        &mut cmd,
        LazyFetchGuard::NoPromisorRemote,
        GitRead::LsFiles,
        &BTreeSet::new(),
    );
    let out = cmd
        .env("GIT_WORK_TREE", format!("/proc/self/fd/{top}"))
        .env("GIT_DIR", format!("/proc/self/fd/{git}"))
        .env("GIT_COMMON_DIR", format!("/proc/self/fd/{common}"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("src/main.rs"));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_sandbox_rejects_overlapping_or_escaped_refused_trees() {
    let t = tree();
    let repo = t.root.join("proj");
    run(&repo, &["init", "-q", "-b", "main"]);
    commit_all(&repo);
    let r = roots(&t);
    let dir = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();
    let pinned = open_repo(&dir, &r.refused).unwrap();
    assert!(check_repo_sandbox_isolation(&pinned, &r.refused).is_some());

    let nested = [RefusedEntry::from_existing(repo.join("src"))];
    let outer = [RefusedEntry::from_existing(t.root.clone())];
    let git_entry = [RefusedEntry::from_existing(repo.join(".git"))];
    assert!(check_repo_sandbox_isolation(&pinned, &nested).is_none());
    assert!(check_repo_sandbox_isolation(&pinned, &outer).is_none());
    assert!(check_repo_sandbox_isolation(&pinned, &git_entry).is_none());

    std::fs::rename(&repo, t.outside.join("escaped_repo")).unwrap();
    assert!(check_repo_sandbox_isolation(&pinned, &r.refused).is_none());
}

#[test]
fn untracked_lines_pinned_and_with_cover_root_mismatch_and_missing_dir() {
    let t = tree();
    let repo = t.root.join("proj");
    run(&repo, &["init", "-q", "-b", "main"]);
    commit_all(&repo);
    let r = roots(&t);
    let dir = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();
    let mut pinned = open_repo(&dir, &r.refused).unwrap();

    for bad in ["../outside/secret.txt", "/etc/passwd", ".env"] {
        assert_eq!(untracked_lines_pinned(&pinned, bad, &r.refused), 0, "{bad}");
    }
    pinned.root = repo.join("src");
    assert_eq!(untracked_lines_pinned(&pinned, "missing.txt", &[]), 0);
    assert_eq!(
        untracked_lines_with(
            &t.outside,
            &repo,
            "src/main.rs",
            &[] as &[&std::path::Path],
            false
        ),
        0
    );
    assert_eq!(
        untracked_lines_with(
            &t.root.join("gone"),
            &t.root.join("gone"),
            "a.txt",
            &[] as &[&std::path::Path],
            false
        ),
        0
    );
}

#[test]
fn git_parse_handles_branch_headers_renames_and_truncated_porcelain() {
    let t = tree();
    let repo = t.root.join("proj");
    let r = roots(&t);
    let top_refused = [RefusedEntry::from_existing(repo.clone())];
    let specs = git_pathspecs_with(&repo, &top_refused, false);
    assert!(!specs.iter().any(|s| s == ":(top,exclude,literal)"));

    assert_eq!(
        parse_branch_headers(
            b"# branch.oid (initial)\0# branch.head (detached)\0# branch.ab +3 -1\0"
        ),
        (None, true, 3, 1, false)
    );
    assert_eq!(
        parse_branch_headers(b"# branch.head bad_\xff\0# branch.ab bad_\xff\0"),
        (None, false, 0, 0, true)
    );
    assert_eq!(walk_entries(b"1 .M N...\0")[0].2, b"");

    let counts = numstat_counts_bytes(
        b"malformed\x001\t2\t\x00.env\x00safe.txt\x003\t1\t\x00bad_\xff\x00ok.txt\x004\t5\t\x00old.txt\x00new.txt\x00",
        &repo,
        false,
        &r.refused,
    );
    assert_eq!(counts, (4, 5));

    let raw = b"2 R. N... 1 2 3 a b R100 safe.rs\0.env\x002 R. N... 1 2 3 a b R100 ok.rs\0orig_\xff.rs\x002 R. N... 1 2 3 a b R100 dst.rs\0src.rs\x00";
    let entries = filter_status_entries(raw, &repo, false, &r.refused);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].2, "dst.rs");
}
