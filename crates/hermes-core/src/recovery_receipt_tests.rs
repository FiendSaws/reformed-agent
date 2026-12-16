use super::*;
use tempfile::tempdir;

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
        RecoveryReceiptError::Io(_)
    ));
    assert!(matches!(
        dir_journal.save_records(&BTreeMap::new()).unwrap_err(),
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
    let _ = blocked.inspect_unresolved();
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
