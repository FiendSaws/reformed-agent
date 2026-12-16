use super::*;
use tempfile::tempdir;

#[test]
fn a_write_requires_an_existing_state_root_and_accepts_partial_session_setup() {
    let root = tempdir().unwrap();
    let state = root.path().join("state");
    let open = || WriteReceiptJournal::open(&state, "fresh").unwrap();
    let write = || open().record_dispatch("a", "fixture", "a", "hash", 1);
    assert!(open().inspect_unresolved().unwrap().is_empty());
    assert!(matches!(
        write(),
        Err(RecoveryReceiptError::Io(msg)) if msg.starts_with("create receipt directory: ")
    ));
    assert!(!state.exists());

    fs::create_dir_all(state.join("sessions")).unwrap();
    let first = write().unwrap();
    assert_eq!(open().inspect_unresolved().unwrap(), [first]);
}

#[test]
fn directory_sync_supports_relative_names_and_reports_a_missing_parent() {
    sync_parent_dir(Path::new("journal.json")).unwrap();
    let root = tempdir().unwrap();
    let missing = root.path().join("missing/journal.json");
    assert_eq!(
        sync_parent_dir(&missing).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn a_reparse_point_is_rejected_with_or_without_other_attributes() {
    for attrs in [0, 0x0010, 0x0080] {
        assert!(!is_reparse_point(attrs));
        assert!(is_reparse_point(attrs | 0x0400));
    }
}

#[cfg(unix)]
#[test]
fn no_follow_preserves_existing_open_flags() {
    for flags in [libc::O_DIRECTORY, libc::O_NONBLOCK] {
        let guarded = no_follow(flags);
        assert_eq!(guarded, flags | libc::O_NOFOLLOW);
        assert_eq!(no_follow(guarded), guarded);
    }
}

#[cfg(windows)]
#[test]
fn a_retry_syncs_existing_session_links_before_writing() {
    let root = tempdir().unwrap();
    let journal = WriteReceiptJournal::open(root.path(), "shared").unwrap();
    let dir = journal.path().parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    let write = || journal.record_dispatch("a", "fixture", "a", "hash", 1);
    for parent in [root.path(), dir.parent().unwrap()] {
        let held = prevent_directory_flush(parent);
        assert!(matches!(write(), Err(RecoveryReceiptError::Io(_))));
        assert!(!journal.path().exists());
        drop(held);
    }
    let first = write().unwrap();
    assert_eq!(journal.inspect_unresolved().unwrap(), [first]);
}

#[cfg(windows)]
fn prevent_directory_flush(dir: &Path) -> fs::File {
    OpenOptions::new()
        .read(true)
        // Allow the rename, but deny the read access required by the directory flush.
        .share_mode(0x06) // FILE_SHARE_WRITE | FILE_SHARE_DELETE
        .custom_flags(0x0200_0000)
        .open(dir)
        .unwrap()
}

#[cfg(windows)]
#[test]
fn a_failed_directory_sync_after_rename_does_not_report_success() {
    let root = tempdir().unwrap();
    let journal = WriteReceiptJournal::open(root.path(), "shared").unwrap();
    let dir = journal.path().parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    let held = prevent_directory_flush(dir);
    let result = journal.record_dispatch("a", "fixture", "a", "hash", 1);
    drop(held);
    assert!(matches!(result, Err(RecoveryReceiptError::Io(_))));
    let pending = journal.inspect_unresolved().unwrap();
    assert!(matches!(pending.as_slice(), [record] if record.intent_id == "a"));
    assert!(matches!(
        journal.record_dispatch("a", "fixture", "a", "hash", 2),
        Err(RecoveryReceiptError::DuplicateDispatch { .. })
    ));
}

#[cfg(windows)]
#[test]
fn an_idempotent_reconciliation_retries_the_failed_directory_flush() {
    let root = tempdir().unwrap();
    let journal = WriteReceiptJournal::open(root.path(), "retry").unwrap();
    journal
        .record_dispatch("a", "fixture", "key", "hash", 1)
        .unwrap();
    let reconcile = || {
        let receipt = ExternalReceipt {
            receipt_id: "ref".into(),
            idempotency_key: "key".into(),
            summary: "success".into(),
        };
        journal.reconcile_after_restart("a", Some(receipt), 2)
    };
    let held = prevent_directory_flush(journal.path().parent().unwrap());
    assert!(matches!(reconcile(), Err(RecoveryReceiptError::Io(_))));
    assert!(journal.inspect_unresolved().unwrap().is_empty());
    assert!(matches!(reconcile(), Err(RecoveryReceiptError::Io(_))));
    drop(held);
    let (record, policy) = reconcile().unwrap();
    assert!(
        matches!(record.outcome, WriteOutcome::Reconciled { receipt_id, .. } if receipt_id == "ref")
    );
    assert_eq!(policy, ReplayPolicy::DoNotReplay);
}

#[test]
fn concurrent_dispatches_survive_reopening_the_same_journal() {
    let root = tempdir().unwrap();
    let open = || WriteReceiptJournal::open(root.path(), "shared").unwrap();
    let start = std::sync::Barrier::new(2);
    let write = |id: &str| {
        let journal = open();
        start.wait();
        journal
            .record_dispatch(id, "fixture", id, "hash", 1)
            .unwrap()
    };
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| write("a"));
        let b = write("b");
        (a.join().unwrap(), b)
    });
    assert_eq!(open().inspect_unresolved().unwrap(), [a, b]);
}

#[test]
fn concurrent_confirmation_and_reconciliation_both_survive() {
    let root = tempdir().unwrap();
    let open = || WriteReceiptJournal::open(root.path(), "shared").unwrap();
    let journal = open();
    for id in ["a", "b"] {
        journal
            .record_dispatch(id, "fixture", id, "hash", 1)
            .unwrap();
    }
    let start = std::sync::Barrier::new(2);
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| {
            let writer = open();
            start.wait();
            writer
                .record_confirmed("a", "receipt-a", "first", 2)
                .unwrap()
        });
        start.wait();
        let receipt = ExternalReceipt {
            receipt_id: "receipt-b".into(),
            idempotency_key: "b".into(),
            summary: "second".into(),
        };
        let (b, _) = journal
            .reconcile_after_restart("b", Some(receipt), 2)
            .unwrap();
        (a.join().unwrap(), b)
    });
    assert_eq!(
        open()
            .load_records()
            .unwrap()
            .into_values()
            .collect::<Vec<_>>(),
        [a, b]
    );
}

#[test]
fn a_lock_error_preserves_the_existing_journal() {
    let root = tempdir().unwrap();
    let journal = WriteReceiptJournal::open(root.path(), "shared").unwrap();
    let first = journal
        .record_dispatch("a", "fixture", "a", "hash", 1)
        .unwrap();
    let lock = journal.path().with_extension("lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    assert!(matches!(
        journal.record_dispatch("b", "fixture", "b", "hash", 2),
        Err(RecoveryReceiptError::Io(_))
    ));
    assert_eq!(journal.inspect_unresolved().unwrap(), [first]);
}

#[cfg(unix)]
#[test]
fn rejects_redirected_journal_directories_without_touching_the_target() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    for at_session in [false, true] {
        let root = tempdir().unwrap();
        let target = tempdir().unwrap();
        let sessions = root.path().join("sessions");
        let link = if at_session {
            fs::create_dir(&sessions).unwrap();
            sessions.join("shared")
        } else {
            sessions
        };
        symlink(target.path(), &link).unwrap();
        fs::set_permissions(target.path(), fs::Permissions::from_mode(0o750)).unwrap();
        assert!(is_redirect(&fs::symlink_metadata(&link).unwrap()));
        assert!(sync_parent_dir(&link.join("journal.json")).is_err());
        assert!(set_owner_only_dir(&link).is_err());
        let journal = WriteReceiptJournal::open(root.path(), "shared").unwrap();
        assert!(matches!(
            journal.inspect_unresolved(),
            Err(RecoveryReceiptError::Io(_))
        ));
        assert!(matches!(
            journal.record_dispatch("a", "fixture", "a", "hash", 1),
            Err(RecoveryReceiptError::Io(_))
        ));
        assert_eq!(
            target.path().metadata().unwrap().permissions().mode() & 0o777,
            0o750
        );
        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
    }
}

#[cfg(unix)]
#[test]
fn private_permissions_apply_to_existing_sessions_and_new_locks() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().unwrap();
    let journal = WriteReceiptJournal::open(root.path(), "shared").unwrap();
    let dir = journal.path().parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    journal
        .record_dispatch("a", "fixture", "a", "hash", 1)
        .unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(dir), 0o700);
    assert_eq!(mode(&journal.path().with_extension("lock")), 0o600);
    assert_eq!(mode(journal.path()), 0o600);
}

#[cfg(unix)]
#[test]
fn refuses_symlinks_and_pipes_as_journal_locks() {
    let root = tempdir().unwrap();
    let journal = WriteReceiptJournal::open(root.path(), "shared").unwrap();
    let lock = journal.path().with_extension("lock");
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    let target = root.path().join("unrelated");
    fs::write(&target, b"untouched").unwrap();
    let attempt = || journal.record_dispatch("a", "fixture", "a", "hash", 1);

    std::os::unix::fs::symlink(&target, &lock).unwrap();
    assert!(matches!(attempt(), Err(RecoveryReceiptError::Io(_))));
    assert_eq!(fs::read(target).unwrap(), b"untouched");
    fs::remove_file(&lock).unwrap();

    assert!(std::process::Command::new("mkfifo")
        .arg(&lock)
        .status()
        .unwrap()
        .success());
    assert!(matches!(attempt(), Err(RecoveryReceiptError::Io(_))));
    assert!(!journal.path().exists());
}

#[test]
fn crash_before_ack_reconciles_matching_receipt_without_replay() {
    let root = tempdir().unwrap();
    let client1 = WriteReceiptJournal::open(root.path(), "sess-01").unwrap();
    assert!(client1.path().ends_with(
        Path::new("sessions")
            .join("sess-01")
            .join("write_receipts.json")
    ));
    assert_eq!(replay_policy_for_recorded(None), ReplayPolicy::SafeToRetry);

    let dispatched = client1
        .record_dispatch("intent-1", "jira_create", "idem-1", "sha256-abc", 1_000)
        .unwrap();
    assert_eq!(dispatched.outcome, WriteOutcome::InFlight);
    assert_eq!(
        replay_policy_for_recorded(Some(&dispatched)),
        ReplayPolicy::DoNotReplay
    );
    drop(client1); // Simulated crash before external acknowledgement.

    let client2 = WriteReceiptJournal::open(root.path(), "sess-01").unwrap();
    assert_eq!(client2.inspect_unresolved().unwrap().len(), 1);

    let (reconciled, policy) = client2
        .reconcile_after_restart(
            "intent-1",
            Some(ExternalReceipt {
                receipt_id: "rcpt-99".to_string(),
                idempotency_key: "idem-1".to_string(),
                summary: "  Created\x1b[31m ticket\n#99  ".to_string(),
            }),
            2_000,
        )
        .unwrap();
    assert_eq!(policy, ReplayPolicy::DoNotReplay);
    assert_eq!(
        reconciled.outcome,
        WriteOutcome::Reconciled {
            receipt_id: "rcpt-99".to_string(),
            summary: "Created[31m ticket#99".to_string(),
            reconciled_at_ms: 2_000,
        }
    );
    assert!(client2.inspect_unresolved().unwrap().is_empty());

    // Re-running reconciliation on an already reconciled record stays idempotent and DoNotReplay.
    let (again, policy_again) = client2
        .reconcile_after_restart("intent-1", None, 3_000)
        .unwrap();
    assert_eq!(policy_again, ReplayPolicy::DoNotReplay);
    assert_eq!(again, reconciled);
}

#[test]
fn crash_without_confirmation_marks_outcome_unknown_and_blocks_replay() {
    let root = tempdir().unwrap();
    let client1 = WriteReceiptJournal::open(root.path(), "sess-02").unwrap();
    client1
        .record_dispatch("intent-b", "send_email", "idem-b", "hash-b", 100)
        .unwrap();
    client1
        .record_dispatch("intent-a", "send_email", "idem-a", "hash-a", 101)
        .unwrap();
    drop(client1);

    let client2 = WriteReceiptJournal::open(root.path(), "sess-02").unwrap();
    let (unknown, policy) = client2
        .reconcile_after_restart("intent-b", None, 500)
        .unwrap();
    assert_eq!(policy, ReplayPolicy::DoNotReplay);
    assert_eq!(
        unknown.outcome,
        WriteOutcome::OutcomeUnknown {
            reason: "connection lost before external write acknowledgement".to_string(),
            inspect_ref: "receipt:sess-02:intent-b".to_string(),
            marked_at_ms: 500,
        }
    );

    // Unresolved entries are returned in deterministic intent_id order.
    let unresolved = client2.inspect_unresolved().unwrap();
    let ids: Vec<&str> = unresolved.iter().map(|r| r.intent_id.as_str()).collect();
    assert_eq!(ids, vec!["intent-a", "intent-b"]);

    // Duplicate intent_id and duplicate idempotency_key are both refused.
    assert!(matches!(
        client2
            .record_dispatch("intent-b", "send_email", "idem-new", "hash-x", 600)
            .unwrap_err(),
        RecoveryReceiptError::DuplicateDispatch { .. }
    ));
    assert!(matches!(
        client2
            .record_dispatch("intent-c", "send_email", "idem-b", "hash-x", 600)
            .unwrap_err(),
        RecoveryReceiptError::DuplicateDispatch { .. }
    ));

    // OutcomeUnknown can still later reconcile when a matching external receipt arrives.
    let (late_reconciled, late_policy) = client2
        .reconcile_after_restart(
            "intent-b",
            Some(ExternalReceipt {
                receipt_id: "rcpt-late".to_string(),
                idempotency_key: "idem-b".to_string(),
                summary: "confirmed via audit".to_string(),
            }),
            700,
        )
        .unwrap();
    assert_eq!(late_policy, ReplayPolicy::DoNotReplay);
    assert!(matches!(
        late_reconciled.outcome,
        WriteOutcome::Reconciled { .. }
    ));
}

fn full_id(n: u64) -> String {
    format!("{n:0width$}", width = MAX_ID_LEN)
}

fn full_dispatch(
    journal: &WriteReceiptJournal,
    n: u64,
) -> Result<WriteReceiptRecord, RecoveryReceiptError> {
    let key = full_id(n);
    journal.record_dispatch(&key, &key, &key, &key, 1)
}

fn seed_dispatches(journal: &WriteReceiptJournal, reserve: u64, spare: u64) -> u64 {
    // Measure the document overhead and seed equal-width records in a single save.
    let template = full_dispatch(journal, 0).unwrap();
    let first = fs::metadata(journal.path()).unwrap().len();
    full_dispatch(journal, 1).unwrap();
    let step = fs::metadata(journal.path()).unwrap().len() - first;
    let count = (MAX_JOURNAL_BYTES - (first - step)) / (step + reserve) - spare;
    let mut records = journal.load_records().unwrap();
    for n in 2..count {
        let key = full_id(n);
        let mut record = template.clone();
        record.intent_id = key.clone();
        record.idempotency_key = key.clone();
        records.insert(key, record);
    }
    journal.save_records(records, 0).unwrap();
    count
}

#[test]
fn oversized_dispatch_preserves_every_readable_receipt() {
    let root = tempdir().unwrap();
    let journal = WriteReceiptJournal::open(root.path(), "full").unwrap();
    let count = seed_dispatches(&journal, 0, 0);
    let before = fs::read(journal.path()).unwrap();
    assert!(matches!(
        full_dispatch(&journal, count),
        Err(RecoveryReceiptError::Io(_))
    ));
    assert_eq!(fs::read(journal.path()).unwrap(), before);
    assert_eq!(journal.inspect_unresolved().unwrap().len() as u64, count);
    // A pre-existing journal can still finish a write if its receipt fits.
    let summary = "🦀".repeat(MAX_TEXT_CHARS);
    assert!(matches!(
        journal.record_confirmed(&full_id(0), &full_id(0), &summary, u64::MAX),
        Err(RecoveryReceiptError::Io(_))
    ));
    assert_eq!(fs::read(journal.path()).unwrap(), before);
    journal.record_confirmed(&full_id(0), "r", "", 2).unwrap();
}

#[test]
fn dispatch_leaves_room_for_all_outstanding_receipts() {
    let root = tempdir().unwrap();
    let journal = WriteReceiptJournal::open(root.path(), &full_id(0)).unwrap();
    let len = || fs::metadata(journal.path()).unwrap().len();
    let next = seed_dispatches(&journal, MAX_OUTCOME_GROWTH, 1);
    full_dispatch(&journal, next).unwrap();
    let before = len();
    assert!(matches!(
        full_dispatch(&journal, next + 1),
        Err(RecoveryReceiptError::Io(_))
    ));
    assert_eq!(len(), before);

    let summary = "🦀".repeat(MAX_TEXT_CHARS);
    journal
        .record_confirmed(&full_id(0), &full_id(0), &summary, u64::MAX)
        .unwrap();
    assert!(len() - before <= MAX_OUTCOME_GROWTH);
    let before = len();
    journal
        .reconcile_after_restart(&full_id(1), None, u64::MAX)
        .unwrap();
    assert!(len() - before <= MAX_OUTCOME_GROWTH);
    let receipt = ExternalReceipt {
        receipt_id: full_id(1),
        idempotency_key: full_id(1),
        summary,
    };
    journal
        .reconcile_after_restart(&full_id(1), Some(receipt), u64::MAX)
        .unwrap();
    assert!(len() - before <= MAX_OUTCOME_GROWTH);

    // Unknown outcomes still need room. A short terminal receipt frees it.
    journal
        .reconcile_after_restart(&full_id(2), None, u64::MAX)
        .unwrap();
    assert!(matches!(
        full_dispatch(&journal, next + 1),
        Err(RecoveryReceiptError::Io(_))
    ));
    journal.record_confirmed(&full_id(3), "r", "", 2).unwrap();
    full_dispatch(&journal, next + 1).unwrap();
}

#[test]
fn confirms_rejects_mismatches_invalid_ids_and_corrupt_or_oversized_journals() {
    let root = tempdir().unwrap();
    let journal = WriteReceiptJournal::open(root.path(), "sess-03").unwrap();

    journal
        .record_dispatch("intent-1", "post_webhook", "idem-1", "hash-1", 10)
        .unwrap();
    let confirmed = journal
        .record_confirmed("intent-1", "rcpt-1", "delivered", 20)
        .unwrap();
    assert_eq!(
        confirmed.outcome,
        WriteOutcome::Confirmed {
            receipt_id: "rcpt-1".to_string(),
            summary: "delivered".to_string(),
            confirmed_at_ms: 20,
        }
    );
    assert!(matches!(
        journal
            .record_confirmed("intent-1", "rcpt-2", "dup", 30)
            .unwrap_err(),
        RecoveryReceiptError::InvalidTransition { .. }
    ));
    assert!(matches!(
        journal
            .record_confirmed("missing", "rcpt-2", "dup", 30)
            .unwrap_err(),
        RecoveryReceiptError::NotFound { .. }
    ));
    let (same, policy) = journal
        .reconcile_after_restart("intent-1", None, 40)
        .unwrap();
    assert_eq!(same, confirmed);
    assert_eq!(policy, ReplayPolicy::DoNotReplay);

    // Mismatched idempotency key is rejected without mutating the InFlight record.
    journal
        .record_dispatch("intent-2", "post_webhook", "idem-2", "hash-2", 50)
        .unwrap();
    assert!(matches!(
        journal
            .reconcile_after_restart(
                "intent-2",
                Some(ExternalReceipt {
                    receipt_id: "rcpt-wrong".to_string(),
                    idempotency_key: "idem-other".to_string(),
                    summary: "wrong".to_string(),
                }),
                60
            )
            .unwrap_err(),
        RecoveryReceiptError::ReceiptKeyMismatch { .. }
    ));
    assert!(matches!(
        journal
            .reconcile_after_restart("missing", None, 60)
            .unwrap_err(),
        RecoveryReceiptError::NotFound { .. }
    ));

    // Exact identifier length boundaries and forbidden characters/traversal segments.
    let exact_id = "a".repeat(MAX_ID_LEN);
    assert!(validate_identifier("session_id", &exact_id).is_ok());
    assert!(validate_identifier("session_id", &format!("{exact_id}x")).is_err());
    for bad in [
        "",
        ".",
        "..",
        "../escape",
        "a/b",
        "a\\b",
        "bad\x1bid",
        "a b",
    ] {
        assert!(matches!(
            WriteReceiptJournal::open(root.path(), bad).unwrap_err(),
            RecoveryReceiptError::InvalidIdentifier { .. }
        ));
    }

    // Exact text truncation boundary.
    let exact_text = "x".repeat(MAX_TEXT_CHARS);
    assert_eq!(sanitize_bounded_text(&exact_text).len(), MAX_TEXT_CHARS);
    assert_eq!(
        sanitize_bounded_text(&format!("{exact_text}y")).len(),
        MAX_TEXT_CHARS
    );

    // Corrupt JSON, unsupported version, exact MAX_JOURNAL_BYTES, oversized, and directory target.
    let mut exact_payload = fs::read(journal.path()).unwrap();
    exact_payload.resize(MAX_JOURNAL_BYTES as usize, b' ');
    fs::write(journal.path(), &exact_payload).unwrap();
    assert_eq!(journal.inspect_unresolved().unwrap().len(), 1);

    fs::write(journal.path(), vec![b' '; (MAX_JOURNAL_BYTES as usize) + 1]).unwrap();
    assert!(matches!(
        journal.inspect_unresolved().unwrap_err(),
        RecoveryReceiptError::Io(_)
    ));

    fs::write(journal.path(), b"{not valid json").unwrap();
    assert!(matches!(
        journal.inspect_unresolved().unwrap_err(),
        RecoveryReceiptError::CorruptJournal(_)
    ));

    fs::write(journal.path(), br#"{"version":99,"records":{}}"#).unwrap();
    assert!(matches!(
        journal.inspect_unresolved().unwrap_err(),
        RecoveryReceiptError::CorruptJournal(_)
    ));

    // Directory at journal path triggers load_records non-file error and save_records temp cleanup.
    let dir_journal = WriteReceiptJournal::open(root.path(), "dir-target").unwrap();
    fs::create_dir_all(dir_journal.path()).unwrap();
    assert!(matches!(
        dir_journal.inspect_unresolved().unwrap_err(),
        RecoveryReceiptError::Io(msg) if msg.contains("must be a regular non-symlink file")
    ));
    assert!(matches!(
        dir_journal.save_records(BTreeMap::new(), 0).unwrap_err(),
        RecoveryReceiptError::Io(_)
    ));
    let leftover = fs::read_dir(dir_journal.path().parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
    assert!(!leftover);

    // Non-directory parent component triggers non-NotFound metadata error on load.
    let blocked_root = tempdir().unwrap();
    fs::write(blocked_root.path().join("sessions"), b"not-a-dir").unwrap();
    let blocked = WriteReceiptJournal::open(blocked_root.path(), "sess-blocked").unwrap();
    assert!(matches!(
        blocked.inspect_unresolved(),
        Err(RecoveryReceiptError::Io(msg)) if msg == "invalid receipt journal directory"
    ));
    #[cfg(unix)]
    assert!(matches!(
        blocked.load_records(),
        Err(RecoveryReceiptError::Io(_))
    ));
    assert!(matches!(
        blocked.inspect_unresolved(),
        Err(RecoveryReceiptError::Io(_))
    ));
    assert!(matches!(
        blocked
            .record_dispatch("intent-z", "tool", "idem-z", "hash-z", 1)
            .unwrap_err(),
        RecoveryReceiptError::Io(_)
    ));
}

#[cfg(unix)]
#[test]
fn rejects_symlink_journal_file_on_unix() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().unwrap();
    let journal = WriteReceiptJournal::open(root.path(), "symlink-sess").unwrap();
    let parent = journal.path().parent().unwrap();
    fs::create_dir_all(parent).unwrap();
    let outside = root.path().join("outside.json");
    fs::write(&outside, br#"{"version":1,"records":{}}"#).unwrap();
    std::os::unix::fs::symlink(&outside, journal.path()).unwrap();
    assert!(matches!(
        journal.inspect_unresolved().unwrap_err(),
        RecoveryReceiptError::Io(_)
    ));

    // Verify owner-only permissions (0700 dir, 0600 journal file) on Unix.
    let perm_journal = WriteReceiptJournal::open(root.path(), "perm-sess").unwrap();
    perm_journal
        .record_dispatch("intent-p", "tool", "idem-p", "hash-p", 1)
        .unwrap();
    let dir_mode = fs::metadata(perm_journal.path().parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let file_mode = fs::metadata(perm_journal.path())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(file_mode, 0o600);

    // Non-directory parent component returns ENOTDIR (non-NotFound Io error) on Unix.
    let blocked_root = tempdir().unwrap();
    fs::write(blocked_root.path().join("sessions"), b"not-a-dir").unwrap();
    let blocked = WriteReceiptJournal::open(blocked_root.path(), "sess-enotdir").unwrap();
    assert!(matches!(
        blocked.inspect_unresolved().unwrap_err(),
        RecoveryReceiptError::Io(_)
    ));
}
