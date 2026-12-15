use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use hermes_tools::git_checkpoint::CheckpointLimits;

use super::tests::{bind_pending_journal_for_test, init_git_repo};
use super::{
    RecoveryAction, RevertJournal, RevertJournalState, TurnCheckpointCoordinator,
    TurnCheckpointError,
};

#[test]
fn cold_start_recovery_validates_persisted_boundary_and_drift_preserves_external_edit() {
    let repo = tempfile::tempdir().expect("repo tempdir");
    init_git_repo(repo.path());
    let nested_journal_dir = repo.path().join(".nested/a/b/c");
    let mut coord = TurnCheckpointCoordinator::new(
        repo.path(),
        &nested_journal_dir,
        "sess-cold",
        CheckpointLimits::default(),
    )
    .expect("coordinator");

    let turn1 = coord
        .capture_turn_checkpoint("turn-1", 4, &[PathBuf::from("notes.txt")])
        .expect("turn-1")
        .clone();
    fs::write(repo.path().join("notes.txt"), "v2\n").expect("write v2");
    let turn2 = coord
        .capture_turn_checkpoint("turn-2", 9, &[PathBuf::from("notes.txt")])
        .expect("turn-2")
        .clone();
    assert!(nested_journal_dir.exists());

    // Single-component relative parent resolves to "." rather than empty path.
    assert_eq!(
        super::journal::parent_dir_for_sync(Path::new("rel-dir")),
        Path::new(".")
    );
    assert_eq!(
        super::journal::parent_dir_for_sync(Path::new("a/b")),
        Path::new("a")
    );

    // Cold-start coordinator rejects tampered target_message_count in WorkspaceRestored
    // without invoking truncate_history.
    let mut tampered = RevertJournal {
        session_id: "sess-cold".into(),
        target_turn_id: "turn-1".into(),
        target_message_count: 99,
        effective_paths: vec![PathBuf::from("notes.txt")],
        target_record: turn1.record.clone(),
        pre_revert_backup: turn2.record.clone(),
        state: RevertJournalState::WorkspaceRestored,
    };
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&tampered).expect("json"),
    )
    .expect("write tampered");

    let mut fresh = TurnCheckpointCoordinator::new(
        repo.path(),
        &nested_journal_dir,
        "sess-cold",
        CheckpointLimits::default(),
    )
    .expect("fresh");
    let mut truncate_called = false;
    assert!(matches!(
        fresh.recover_interrupted_revert(0, |_| {
            truncate_called = true;
            Ok(())
        }),
        Err(TurnCheckpointError::JournalOwnershipMismatch(_))
    ));
    assert!(!truncate_called, "tampered cold-start must not truncate");

    // Valid cold-start WorkspaceRestored succeeds, syncs in-memory entries, and preserves
    // turn-1 when capturing a subsequent turn-3 (no manifest truncation loss).
    tampered.target_message_count = 4;
    // Forged stage (index bound as Pending, journal altered to WorkspaceRestored) is rejected.
    let mut forged_pending = tampered.clone();
    forged_pending.state = RevertJournalState::Pending;
    bind_pending_journal_for_test(&coord, &forged_pending);
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&tampered).expect("json"),
    )
    .expect("write forged stage");
    assert!(matches!(
        fresh.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::JournalOwnershipMismatch(_))
    ));
    bind_pending_journal_for_test(&coord, &tampered);
    let mut truncated_to = None;
    assert_eq!(
        fresh
            .recover_interrupted_revert(0, |n| {
                truncated_to = Some(n);
                Ok(())
            })
            .expect("valid cold-start recovery"),
        Some(RecoveryAction::CompletedHistoryTruncation { message_count: 4 })
    );
    assert_eq!(truncated_to, Some(4));
    assert_eq!(fresh.entries().len(), 1);
    assert_eq!(fresh.entries()[0].turn_id, "turn-1");
    assert!(matches!(
        fresh.capture_turn_checkpoint("turn-1", 5, &[PathBuf::from("notes.txt")]),
        Err(TurnCheckpointError::DuplicateTurn(_))
    ));
    assert!(matches!(
        fresh.capture_turn_checkpoint("turn-bad-order", 2, &[PathBuf::from("notes.txt")]),
        Err(TurnCheckpointError::NonMonotonicHistory { .. })
    ));
    fresh
        .capture_turn_checkpoint("turn-3", 6, &[PathBuf::from("notes.txt")])
        .expect("capture turn-3 after cold-start recovery");
    assert_eq!(fresh.entries().len(), 2);
    assert_eq!(fresh.entries()[0].turn_id, "turn-1");
    assert_eq!(fresh.entries()[1].turn_id, "turn-3");
    let persisted_raw = fs::read_to_string(fresh.manifest_path()).expect("read persisted manifest");
    assert!(persisted_raw.contains("\"turn-1\"") && persisted_raw.contains("\"turn-3\""));
    assert!(!persisted_raw.contains("\"turn-2\""));

    // External modification between backup capture and restore validation triggers drift
    // protection; journal is cleaned so subsequent recovery preserves the external edit.
    let notes_path = repo.path().join("notes.txt");
    let err = fresh
        .revert_to_turn_with_pre_restore_hook(
            "turn-1",
            0,
            Some(&turn2.record.tree_oid),
            Some(&[PathBuf::from("notes.txt")]),
            |_| Ok(()),
            || {
                fs::write(&notes_path, "external-editor-change\n").expect("external edit");
            },
        )
        .expect_err("drift protection must reject");
    assert!(matches!(err, TurnCheckpointError::Checkpoint(_)));
    assert!(!fresh.journal_path().exists());
    assert_eq!(
        fresh
            .recover_interrupted_revert(0, |_| Ok(()))
            .expect("recovery after drift"),
        None
    );
    assert_eq!(
        fs::read_to_string(&notes_path).expect("read"),
        "external-editor-change\n"
    );

    // Crash window / failed abort persistence: if a Pending journal survives on disk whilst
    // an external edit is present (matching neither backup nor target), Pending recovery MUST
    // fail closed and preserve the external edit.
    let pending_after_crash = RevertJournal {
        session_id: "sess-cold".into(),
        target_turn_id: "turn-1".into(),
        target_message_count: 4,
        effective_paths: vec![PathBuf::from("notes.txt")],
        target_record: turn1.record.clone(),
        pre_revert_backup: turn2.record.clone(),
        state: RevertJournalState::Pending,
    };
    bind_pending_journal_for_test(&fresh, &pending_after_crash);
    // Substituted same-session backup not matching persisted active_revert fails closed.
    let mut sub_backup = pending_after_crash.clone();
    sub_backup.pre_revert_backup = turn1.record.clone();
    fs::write(
        fresh.journal_path(),
        serde_json::to_vec(&sub_backup).expect("json"),
    )
    .expect("write sub backup");
    assert!(matches!(
        fresh.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::JournalOwnershipMismatch(_))
    ));

    // Bound Pending journal with external edit still fails closed with WorkspaceDiverged.
    fs::write(
        fresh.journal_path(),
        serde_json::to_vec(&pending_after_crash).expect("json"),
    )
    .expect("write pending");
    assert!(matches!(
        fresh.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert_eq!(
        fs::read_to_string(&notes_path).expect("read"),
        "external-editor-change\n"
    );

    // Genuine partial mid-write (file already overwritten to turn-1 target content "v1\n")
    // still rolls back cleanly to pre_revert_backup ("v2\n").
    fs::write(&notes_path, "v1\n").expect("simulate partial write");
    assert!(matches!(
        fresh
            .recover_interrupted_revert(0, |_| Ok(()))
            .expect("rollback partial write"),
        Some(RecoveryAction::RolledBackPending { .. })
    ));
    assert_eq!(fs::read_to_string(&notes_path).expect("read"), "v2\n");

    // Missing persisted manifest fails closed on cold-start recovery.
    fs::remove_file(fresh.manifest_path()).expect("remove manifest");
    fs::write(
        fresh.journal_path(),
        serde_json::to_vec(&tampered).expect("json"),
    )
    .expect("write journal");
    let mut fresh_no_manifest = TurnCheckpointCoordinator::new(
        repo.path(),
        &nested_journal_dir,
        "sess-cold",
        CheckpointLimits::default(),
    )
    .expect("fresh2");
    assert!(matches!(
        fresh_no_manifest.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::JournalOwnershipMismatch(_))
    ));
}

#[test]
fn pending_revert_at_a_filesystem_root_keeps_the_journal_and_history() {
    let repo = tempfile::tempdir().unwrap();
    let journals = tempfile::tempdir().unwrap();
    init_git_repo(repo.path());
    let mut coord = TurnCheckpointCoordinator::new(
        repo.path(),
        journals.path(),
        "sess-root",
        CheckpointLimits::default(),
    )
    .unwrap();
    coord.capture_turn_checkpoint("t1", 2, &[]).unwrap();
    coord.capture_turn_checkpoint("t2", 4, &[]).unwrap();

    // Model an older journal without creating a Git repository at a real root.
    coord.worktree_root = PathBuf::from(std::path::MAIN_SEPARATOR_STR);
    for entry in &mut coord.entries {
        entry.record.worktree_root = coord.worktree_root.clone();
    }
    coord.persist_index(None).unwrap();
    let journal = RevertJournal {
        session_id: coord.session_id.clone(),
        target_turn_id: "t1".into(),
        target_message_count: 2,
        effective_paths: Vec::new(),
        target_record: coord.entries[0].record.clone(),
        pre_revert_backup: coord.entries[1].record.clone(),
        state: RevertJournalState::Pending,
    };
    bind_pending_journal_for_test(&coord, &journal);
    let files = [coord.manifest_path(), coord.journal_path()];
    let snapshot = || files.each_ref().map(|p| fs::read(p).unwrap());
    let before = snapshot();
    assert!(matches!(
        coord.recover_interrupted_revert(0, |_| panic!("history must stay intact")),
        Err(TurnCheckpointError::Checkpoint(message)) if message.contains("filesystem root")
    ));
    assert_eq!(snapshot(), before);
}

#[test]
fn pending_rollback_deduplicates_paths_and_enforces_budgets_and_submodules() {
    let repo = tempfile::tempdir().expect("repo tempdir");
    let journals = tempfile::tempdir().expect("journal tempdir");
    init_git_repo(repo.path());

    let mut coord = TurnCheckpointCoordinator::new(
        repo.path(),
        journals.path(),
        "sess-rb",
        CheckpointLimits::default(),
    )
    .expect("coordinator");
    let turn1 = coord
        .capture_turn_checkpoint("turn-1", 2, &[PathBuf::from("notes.txt")])
        .expect("turn-1")
        .clone();
    fs::write(repo.path().join("notes.txt"), "v2-payload\n").expect("write v2");
    let turn2 = coord
        .capture_turn_checkpoint("turn-2", 4, &[PathBuf::from("notes.txt")])
        .expect("turn-2")
        .clone();

    // Custom duplicate restore_paths deduplicates cleanly on normal revert.
    let dup_outcome = coord
        .revert_to_turn(
            "turn-1",
            0,
            None,
            Some(&[PathBuf::from("notes.txt"), PathBuf::from("notes.txt")]),
            |_| Ok(()),
        )
        .expect("duplicate restore_paths succeeds");
    assert_eq!(dup_outcome.restored_paths, vec!["notes.txt".to_string()]);
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("read"),
        "v1\n"
    );

    // Pending journal with duplicate paths rolls back cleanly without self-induced WorkspaceDiverged.
    let dup_pending = RevertJournal {
        session_id: "sess-rb".into(),
        target_turn_id: "turn-1".into(),
        target_message_count: 2,
        effective_paths: vec![PathBuf::from("notes.txt"), PathBuf::from("notes.txt")],
        target_record: turn1.record.clone(),
        pre_revert_backup: turn2.record.clone(),
        state: RevertJournalState::Pending,
    };
    bind_pending_journal_for_test(&coord, &dup_pending);
    assert_eq!(
        coord
            .recover_interrupted_revert(0, |_| Ok(()))
            .expect("dedup rollback succeeds"),
        Some(RecoveryAction::RolledBackPending {
            restored_paths: vec!["notes.txt".into()],
        })
    );
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("read"),
        "v2-payload\n"
    );

    // Enforces max_files and max_total_bytes before mutating workspace.
    fs::write(repo.path().join("notes.txt"), "v1\n").expect("simulate partial");
    bind_pending_journal_for_test(&coord, &dup_pending);
    let mut tight_files = TurnCheckpointCoordinator::new(
        repo.path(),
        journals.path(),
        "sess-rb",
        CheckpointLimits {
            max_files: 1,
            ..CheckpointLimits::default()
        },
    )
    .expect("tight files");
    assert!(matches!(
        tight_files.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("unchanged"),
        "v1\n"
    );

    let single_pending = RevertJournal {
        effective_paths: vec![PathBuf::from("notes.txt")],
        ..dup_pending.clone()
    };
    bind_pending_journal_for_test(&coord, &single_pending);
    let mut tight_bytes = TurnCheckpointCoordinator::new(
        repo.path(),
        journals.path(),
        "sess-rb",
        CheckpointLimits {
            max_total_bytes: 3,
            ..CheckpointLimits::default()
        },
    )
    .expect("tight bytes");
    assert!(matches!(
        tight_bytes.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("unchanged"),
        "v1\n"
    );

    // Enforces submodule boundary across index/HEAD before mutation.
    let sub_out = Command::new("git")
        .args([
            "update-index",
            "--add",
            "--cacheinfo",
            "160000,1111111111111111111111111111111111111111,submod",
        ])
        .current_dir(repo.path())
        .output()
        .expect("git update-index submodule");
    assert!(sub_out.status.success(), "{:?}", sub_out);
    let sub_pending = RevertJournal {
        effective_paths: vec![
            PathBuf::from("notes.txt"),
            PathBuf::from("submod/child.txt"),
        ],
        ..single_pending
    };
    bind_pending_journal_for_test(&coord, &sub_pending);
    assert!(matches!(
        coord.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("unchanged"),
        "v1\n"
    );

    // 64-character turn IDs revert cleanly, retention preserves the revert target ref and prunes
    // coordinator entries, and reserved .hermes-cp-restore-* paths are rejected.
    let repo2 = tempfile::tempdir().expect("repo2");
    init_git_repo(repo2.path());
    let jdir2 = repo2.path().join(".journals2");
    let limits2 = CheckpointLimits {
        max_retained_turns: 2,
        ..CheckpointLimits::default()
    };
    let mut c2 =
        TurnCheckpointCoordinator::new(repo2.path(), &jdir2, "sess-long", limits2).expect("c2");
    let long_id = "t".repeat(64);
    assert!(c2
        .capture_turn_checkpoint("bad-tmp", 1, &[PathBuf::from(".hermes-cp-restore-abc.tmp")])
        .is_err());
    fs::write(repo2.path().join("notes.txt"), "long-v1\n").expect("v1");
    c2.capture_turn_checkpoint(&long_id, 2, &[PathBuf::from("notes.txt")])
        .expect("capture 64-char turn");
    fs::write(repo2.path().join("notes.txt"), "long-v2\n").expect("v2");
    c2.capture_turn_checkpoint("turn-mid", 4, &[PathBuf::from("notes.txt")])
        .expect("capture turn-mid");
    fs::write(repo2.path().join("notes.txt"), "long-v3\n").expect("v3");
    c2.capture_turn_checkpoint("turn-top", 6, &[PathBuf::from("notes.txt")])
        .expect("capture turn-top");
    assert_eq!(
        c2.entries().len(),
        2,
        "coordinator prunes to max_retained_turns"
    );
    assert_eq!(c2.entries()[0].turn_id, "turn-mid");

    // Now test reverting the oldest retained turn when at full retention capacity (2/2) with a 64-char ID.
    let repo3 = tempfile::tempdir().expect("repo3");
    init_git_repo(repo3.path());
    let jdir3 = repo3.path().join(".journals3");
    let mut c3 = TurnCheckpointCoordinator::new(
        repo3.path(),
        &jdir3,
        "sess-cap",
        CheckpointLimits {
            max_retained_turns: 2,
            ..CheckpointLimits::default()
        },
    )
    .expect("c3");
    fs::write(repo3.path().join("notes.txt"), "cap-v1\n").expect("cap-v1");
    c3.capture_turn_checkpoint(&long_id, 2, &[PathBuf::from("notes.txt")])
        .expect("cap-1");
    fs::write(repo3.path().join("notes.txt"), "cap-v2\n").expect("cap-v2");
    c3.capture_turn_checkpoint("turn-2", 4, &[PathBuf::from("notes.txt")])
        .expect("cap-2");
    let out = c3
        .revert_to_turn(&long_id, 0, None, None, |n| {
            assert_eq!(n, 2);
            Ok(())
        })
        .expect("revert oldest 64-char turn at full retention");
    assert_eq!(out.target_turn_id, long_id);
    assert_eq!(
        fs::read_to_string(repo3.path().join("notes.txt")).expect("reverted"),
        "cap-v1\n"
    );

    // Reverting to the newest turn when at full retention (2/2) preserves ALL retained manifest refs
    // (including the older turn-1) so subsequent diffs and reverts still succeed.
    fs::write(repo3.path().join("notes.txt"), "cap-v2b\n").expect("cap-v2b");
    c3.capture_turn_checkpoint("turn-2b", 4, &[PathBuf::from("notes.txt")])
        .expect("cap-2b");
    c3.revert_to_turn("turn-2b", 0, None, None, |_| Ok(()))
        .expect("revert newest at full retention");
    c3.diff_turns(&long_id, "turn-2b")
        .expect("older retained ref must survive backup capture");

    // Simulated crash between persisting index stage=Aborted and rewriting Pending journal recovers cleanly.
    let mut mid_crash_journal = RevertJournal {
        session_id: "sess-cap".into(),
        target_turn_id: long_id.clone(),
        target_message_count: 2,
        effective_paths: vec![PathBuf::from("notes.txt")],
        target_record: c3.entries()[0].record.clone(),
        pre_revert_backup: c3.entries()[1].record.clone(),
        state: RevertJournalState::Aborted,
    };
    bind_pending_journal_for_test(&c3, &mid_crash_journal);
    mid_crash_journal.state = RevertJournalState::Pending;
    fs::write(
        c3.journal_path(),
        serde_json::to_vec(&mid_crash_journal).expect("pending json"),
    )
    .expect("write lagging pending journal");
    assert_eq!(
        c3.recover_interrupted_revert(0, |_| Ok(()))
            .expect("recover lagging journal after index advanced to Aborted"),
        Some(RecoveryAction::CleanedStaleJournal)
    );
}
