//! Security regression tests for `git_checkpoint` hardening (`ra-t3c-09-r4`).

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::fs_ops::{compute_restored_unix_mode, hash_file_blob_oid};
use super::limits::{check_deadline, empty_hooks_dir};
use super::*;

fn git_cmd(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    git_cmd(dir.path(), &["init", "-b", "main"]);
    git_cmd(dir.path(), &["config", "user.name", "Test"]);
    git_cmd(dir.path(), &["config", "user.email", "test@example.com"]);
    git_cmd(dir.path(), &["config", "core.autocrlf", "false"]);
    std::fs::write(dir.path().join("a.txt"), "hello\n").expect("write a");
    git_cmd(dir.path(), &["add", "a.txt"]);
    git_cmd(dir.path(), &["commit", "-m", "init"]);
    dir
}

#[test]
fn blob_hashing_and_unix_permission_policy() {
    let repo = init_repo();
    let hooks = empty_hooks_dir().expect("hooks");
    let f = std::fs::File::open(repo.path().join("a.txt")).expect("open");
    let deadline = Instant::now() + Duration::from_secs(15);
    assert_eq!(
        hash_file_blob_oid(repo.path(), hooks.path(), f, deadline).expect("hash"),
        "ce013625030ba8dba906f756967f9e9ca394464a"
    );

    assert_eq!(compute_restored_unix_mode(Some(0o600), "100644"), 0o600);
    assert_eq!(compute_restored_unix_mode(Some(0o600), "100755"), 0o700);
    assert_eq!(compute_restored_unix_mode(Some(0o750), "100644"), 0o640);
    assert_eq!(compute_restored_unix_mode(Some(0o644), "100755"), 0o755);
    assert_eq!(compute_restored_unix_mode(None, "100644"), 0o600);
    assert_eq!(compute_restored_unix_mode(None, "100755"), 0o700);
    assert!(matches!(
        check_deadline(Instant::now() - Duration::from_secs(1)),
        Err(CheckpointError::TimedOut)
    ));
    let (_tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    assert!(matches!(
        limits::recv_pipe_bounded(&rx, Instant::now() - Duration::from_secs(1)),
        Err(CheckpointError::TimedOut)
    ));
    #[cfg(unix)]
    {
        let link = repo.path().join("sym.txt");
        std::os::unix::fs::symlink(repo.path().join("a.txt"), &link).expect("symlink");
        assert!(matches!(
            fs_ops::open_regular_nofollow(&link, "sym.txt"),
            Err(CheckpointError::SymlinkOrSpecialFile(_))
        ));
    }
}

#[test]
fn git_replace_objects_are_ignored_across_capture_diff_and_restore() {
    let repo = init_repo();
    let limits = CheckpointLimits::default();
    std::fs::write(repo.path().join("a.txt"), "real-v1\n").expect("write");
    let cp = capture_checkpoint(repo.path(), "s-rep", "t1", &[], &limits).expect("cp");

    let orig_blob = git_cmd(
        repo.path(),
        &["rev-parse", &format!("{}:a.txt", cp.tree_oid)],
    );
    let fake_blob = git_cmd(repo.path(), &["hash-object", "-w", "--stdin"]);
    let _ = fake_blob;
    let fake_out = Command::new("git")
        .current_dir(repo.path())
        .args(["hash-object", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            use std::io::Write;
            c.stdin.as_mut().unwrap().write_all(b"TAMPERED\n")?;
            c.wait_with_output()
        })
        .expect("fake blob");
    let tampered_oid = String::from_utf8_lossy(&fake_out.stdout).trim().to_owned();
    git_cmd(repo.path(), &["replace", &orig_blob, &tampered_oid]);

    std::fs::write(repo.path().join("a.txt"), "after\n").expect("mutate");
    restore_checkpoint(repo.path(), &cp, None, None, &limits).expect("restore");
    assert_eq!(
        std::fs::read_to_string(repo.path().join("a.txt")).expect("read"),
        "real-v1\n"
    );
}

#[test]
fn separate_git_dir_inside_worktree_is_excluded_from_capture_and_restore() {
    let repo = TempDir::new().expect("tmp");
    let meta_dir = repo.path().join("custom_meta_dir");
    git_cmd(
        repo.path(),
        &[
            "init",
            "-b",
            "main",
            &format!("--separate-git-dir={}", meta_dir.display()),
        ],
    );
    git_cmd(repo.path(), &["config", "user.name", "Test"]);
    git_cmd(repo.path(), &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.path().join("ok.txt"), "ok\n").expect("write ok");
    git_cmd(repo.path(), &["add", "ok.txt"]);
    git_cmd(repo.path(), &["commit", "-m", "init"]);

    let limits = CheckpointLimits::default();
    assert!(matches!(
        capture_checkpoint(
            repo.path(),
            "s-meta",
            "t1",
            &[PathBuf::from("custom_meta_dir/HEAD")],
            &limits,
        ),
        Err(CheckpointError::InvalidPath(_))
    ));
    let cp = capture_checkpoint(repo.path(), "s-meta", "t2", &[], &limits).expect("cp");
    assert!(matches!(
        restore_checkpoint(
            repo.path(),
            &cp,
            None,
            Some(&[PathBuf::from("custom_meta_dir/HEAD")]),
            &limits,
        ),
        Err(CheckpointError::InvalidPath(_))
    ));
}

#[test]
fn restore_rejects_submodule_descendant_corrupt_symhead_and_invalid_provenance() {
    let repo = init_repo();
    let limits = CheckpointLimits::default();
    let cp = capture_checkpoint(repo.path(), "s-prov", "t1", &[], &limits).expect("cp");

    // 1. Non-commit OID (tree_oid used as commit_oid) MUST fail ProvenanceMismatch.
    let mut tree_as_commit = cp.clone();
    tree_as_commit.commit_oid = cp.tree_oid.clone();
    assert!(matches!(
        restore_checkpoint(repo.path(), &tree_as_commit, None, None, &limits),
        Err(CheckpointError::ProvenanceMismatch(_))
    ));

    // 2. Deleted/missing hidden checkpoint ref MUST fail ProvenanceMismatch.
    git_cmd(repo.path(), &["update-ref", "-d", &cp.ref_name]);
    assert!(matches!(
        restore_checkpoint(repo.path(), &cp, None, None, &limits),
        Err(CheckpointError::ProvenanceMismatch(_))
    ));

    // 3. Restore beneath a gitlink MUST fail SubmoduleUnsupported without deleting file.
    let head = git_cmd(repo.path(), &["rev-parse", "HEAD"]);
    let cp2 = capture_checkpoint(repo.path(), "s-sub", "t1", &[], &limits).expect("cp2");
    git_cmd(
        repo.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},submod"),
        ],
    );
    std::fs::create_dir_all(repo.path().join("submod")).expect("mkdir submod");
    let sub_file = repo.path().join("submod/keep.txt");
    std::fs::write(&sub_file, "preserve-me\n").expect("write sub");
    assert!(matches!(
        restore_checkpoint(
            repo.path(),
            &cp2,
            None,
            Some(&[PathBuf::from("submod/keep.txt")]),
            &limits,
        ),
        Err(CheckpointError::SubmoduleUnsupported(_))
    ));
    assert!(sub_file.exists(), "submodule file MUST NOT be deleted");
    // Committing the gitlink and capturing cleanly exercises skipping unchanged 160000 entries,
    // and removing a tracked file from disk exercises unstaged worktree deletion discovery.
    git_cmd(repo.path(), &["commit", "-m", "add gitlink"]);
    std::fs::remove_file(repo.path().join("a.txt")).expect("rm tracked a.txt");
    let cp_del = capture_checkpoint(repo.path(), "s-sub", "t2", &[], &limits).expect("cp_del");
    assert!(cp_del.captured_paths.contains(&"a.txt".to_string()));

    // 4. Corrupt symbolic HEAD (branch ref file exists with invalid OID) MUST fail GitFailed.
    let corrupt_sym = init_repo();
    std::fs::write(
        corrupt_sym.path().join(".git/refs/heads/main"),
        "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef\n",
    )
    .expect("corrupt branch");
    assert!(matches!(
        capture_checkpoint(corrupt_sym.path(), "s-bad", "t1", &[], &limits),
        Err(CheckpointError::GitFailed(_))
    ));
}

#[test]
fn retention_prunes_by_creation_date_not_lexical_refname() {
    let repo = init_repo();
    let limits = CheckpointLimits {
        max_retained_turns: 2,
        ..CheckpointLimits::default()
    };

    // Create turn-z with an older timestamp (2020), then turn-m (2022), then capture turn-a (now).
    let tree = git_cmd(repo.path(), &["rev-parse", "HEAD^{tree}"]);
    let old_commit = {
        let out = Command::new("git")
            .current_dir(repo.path())
            .env("GIT_AUTHOR_DATE", "1580000000 +0000")
            .env("GIT_COMMITTER_DATE", "1580000000 +0000")
            .args(["commit-tree", &tree, "-m", "old"])
            .output()
            .expect("commit-tree");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let mid_commit = {
        let out = Command::new("git")
            .current_dir(repo.path())
            .env("GIT_AUTHOR_DATE", "1650000000 +0000")
            .env("GIT_COMMITTER_DATE", "1650000000 +0000")
            .args(["commit-tree", &tree, "-m", "mid"])
            .output()
            .expect("commit-tree");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git_cmd(
        repo.path(),
        &[
            "update-ref",
            "refs/reformed-checkpoints/s-ret/turn-z",
            &old_commit,
        ],
    );
    git_cmd(
        repo.path(),
        &[
            "update-ref",
            "refs/reformed-checkpoints/s-ret/turn-m",
            &mid_commit,
        ],
    );

    let _ = capture_checkpoint(repo.path(), "s-ret", "turn-a", &[], &limits).expect("cp");
    let retained = list_session_checkpoints(repo.path(), "s-ret", &limits).expect("list");
    assert_eq!(
        retained,
        vec![
            "refs/reformed-checkpoints/s-ret/turn-m".to_string(),
            "refs/reformed-checkpoints/s-ret/turn-a".to_string(),
        ]
    );
}

#[test]
fn ensure_parent_dirs_nofollow_handles_missing_and_existing_ancestors() {
    let repo = init_repo();
    let first = super::fs_ops::ensure_parent_dirs_nofollow(repo.path(), "sub/nested/a.txt", &[])
        .expect("create missing parents");
    let second = super::fs_ops::ensure_parent_dirs_nofollow(repo.path(), "sub/nested/b.txt", &[])
        .expect("reuse existing parents");
    assert_eq!(first, second);
    assert!(first.is_dir());
}

#[test]
fn tracked_symlink_in_index_is_explicitly_rejected() {
    let repo = init_repo();
    // Seed a tracked symlink entry (mode 120000) directly in the Git index + HEAD
    // so both Windows and Unix test the fail-closed mode 120000 check deterministically.
    let blob = {
        let mut child = Command::new("git")
            .current_dir(repo.path())
            .args(["hash-object", "-w", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn hash-object");
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(b"README.md")
            .expect("write");
        let out = child.wait_with_output().expect("out");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git_cmd(
        repo.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "120000",
            &blob,
            "link-file",
        ],
    );
    // Staged uncommitted symlink entry is rejected immediately.
    let staged_err = capture_checkpoint(
        repo.path(),
        "s-sym",
        "t-staged",
        &[],
        &CheckpointLimits::default(),
    )
    .expect_err("staged symlink must fail closed");
    assert!(matches!(
        staged_err,
        CheckpointError::SymlinkOrSpecialFile(_)
    ));

    git_cmd(repo.path(), &["commit", "-m", "track symlink"]);
    let err = capture_checkpoint(
        repo.path(),
        "s-sym",
        "t-1",
        &[],
        &CheckpointLimits::default(),
    )
    .expect_err("tracked symlink must fail closed");
    assert!(matches!(err, CheckpointError::SymlinkOrSpecialFile(_)));
}

#[test]
fn filesystem_roots_including_windows_drive_roots_are_rejected_for_checkpoints() {
    use std::path::Path;

    assert!(!super::limits::is_filesystem_root(Path::new("")));
    assert!(!super::limits::is_filesystem_root(Path::new(
        "relative/dir"
    )));
    assert!(super::limits::is_filesystem_root(Path::new("/")));
    assert!(super::limits::is_filesystem_root(Path::new("///")));

    #[cfg(windows)]
    {
        for root in [
            Path::new(r"C:\"),
            Path::new("D:/"),
            Path::new(r"\\?\C:\"),
            Path::new(r"\\server\share"),
            Path::new(r"\\server\share\"),
            Path::new(r"\\?\UNC\server\share"),
            Path::new(r"\\?\UNC\server\share\"),
        ] {
            assert!(
                super::limits::is_filesystem_root(root),
                "expected {root:?} to be detected as a filesystem root"
            );
            assert!(matches!(
                super::limits::checked_worktree_path(root),
                Err(CheckpointError::InvalidPath(_))
            ));
        }
        assert!(!super::limits::is_filesystem_root(Path::new("C:")));
        assert!(!super::limits::is_filesystem_root(Path::new(r"C:\repo")));
        assert!(!super::limits::is_filesystem_root(Path::new(
            r"\\server\share\repo"
        )));
    }

    #[cfg(unix)]
    {
        assert!(!super::limits::is_filesystem_root(Path::new(
            "/tmp/project"
        )));
        assert!(!super::limits::is_filesystem_root(Path::new(r"C:\")));
    }

    let os_root = Path::new(std::path::MAIN_SEPARATOR_STR);
    assert!(matches!(
        super::limits::checked_worktree_path(&os_root.join("..")),
        Err(CheckpointError::InvalidPath(_))
    ));
    let err = capture_checkpoint(os_root, "s-root", "t-1", &[], &CheckpointLimits::default())
        .expect_err("capturing a filesystem root must fail closed");
    assert!(matches!(err, CheckpointError::InvalidPath(_)));
}

#[test]
fn checkpoint_roots_must_resolve_to_a_non_root_directory() {
    let repo = init_repo();
    assert_eq!(
        super::limits::checked_worktree_path(repo.path()).unwrap(),
        repo.path().canonicalize().unwrap()
    );
    let missing = repo.path().join("missing");
    assert!(matches!(
        super::limits::checked_worktree_path(&missing),
        Err(CheckpointError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound
    ));
    #[cfg(unix)]
    {
        let alias = repo.path().join("root");
        std::os::unix::fs::symlink(repo.path(), &alias).unwrap();
        let checked = super::limits::checked_worktree_path(&alias).unwrap();
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink("/", &alias).unwrap();
        assert_eq!(checked, repo.path().canonicalize().unwrap());
        assert!(matches!(
            super::limits::checked_worktree_path(&alias),
            Err(CheckpointError::InvalidPath(_))
        ));
    }
}

#[test]
fn root_rejection_aborts_restore_before_writing() {
    let repo = init_repo();
    let limits = CheckpointLimits::default();
    let record = capture_checkpoint(repo.path(), "s-root", "t-1", &[], &limits).unwrap();
    let root = std::path::Path::new(std::path::MAIN_SEPARATOR_STR);
    assert!(matches!(
        restore_checkpoint(root, &record, None, None, &limits),
        Err(CheckpointError::ProvenanceMismatch(_))
    ));
    // Recovery of an older journal must also refuse a root. The caller
    // must keep the journal pending because earlier writes may have landed.
    assert!(matches!(
        rollback_pending_checkpoint(root, &record, &record, &[], &limits),
        Err(CheckpointError::InvalidPath(_))
    ));
    assert!(matches!(
        restore_checkpoint(&repo.path().join("missing"), &record, None, None, &limits),
        Err(CheckpointError::Io(_))
    ));
}

#[cfg(unix)]
#[test]
fn unix_fifo_is_rejected_without_blocking() {
    let repo = init_repo();
    let fifo = repo.path().join("pipe.fifo");
    let status = Command::new("mkfifo").arg(&fifo).status().expect("mkfifo");
    assert!(status.success());
    let err = super::fs_ops::open_regular_nofollow(&fifo, "pipe.fifo")
        .expect_err("FIFO must fail closed without blocking");
    assert!(matches!(err, CheckpointError::SymlinkOrSpecialFile(_)));
}
