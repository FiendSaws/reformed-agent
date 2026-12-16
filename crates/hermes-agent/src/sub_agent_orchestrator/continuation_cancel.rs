//! Session-stop cancellation tombstones for persisted subagent continuations.
//!
//! When an owning parent session stops, pending continuation records for that
//! session are marked cancelled before live children are interrupted, and any
//! late write-back for a cancelled subagent preserves the cancellation marker so
//! a stopped subagent cannot retry after a late failure or restart.

use std::borrow::Cow;
use std::path::Path;

use super::{
    continuation_dir, load_continuation, save_continuation, ContinuationLock,
    SubAgentContinuationRecord, SubAgentResumeError,
};

/// Preserves an existing on-disk `cancelled_reason` tombstone if a late
/// write-back attempts to save a non-cancelled record for the same subagent.
pub(super) fn preserve_existing_cancellation<'a>(
    path: &Path,
    record: &'a SubAgentContinuationRecord,
) -> Cow<'a, SubAgentContinuationRecord> {
    if record.cancelled_reason.is_some() {
        return Cow::Borrowed(record);
    }
    let existing_reason = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<SubAgentContinuationRecord>(&bytes).ok())
        .and_then(|existing| existing.cancelled_reason);
    match existing_reason {
        Some(reason) => {
            let mut merged = record.clone();
            merged.cancelled_reason = Some(reason);
            Cow::Owned(merged)
        }
        None => Cow::Borrowed(record),
    }
}

/// Result of cancelling persisted subagent continuations for a parent session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionCancellationReport {
    /// Subagent IDs newly marked cancelled on disk (sorted deterministically).
    pub superseded_ids: Vec<String>,
    /// Subagent IDs holding an active continuation lock (`Busy`) that remain
    /// visibly pending until their in-flight turn releases the lock (sorted).
    pub pending_locked_ids: Vec<String>,
}

/// Marks every unlocked pending continuation record belonging to
/// `parent_session_id` as cancelled with `reason`, continuing past any busy
/// child whose lock is held and reporting both sets deterministically.
pub fn supersede_continuations_for_session_report(
    hermes_home: &Path,
    parent_session_id: &str,
    reason: &str,
) -> Result<SessionCancellationReport, SubAgentResumeError> {
    let dir = continuation_dir(hermes_home);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SessionCancellationReport::default());
        }
        Err(err) => return Err(SubAgentResumeError::Storage(err.to_string())),
    };
    let mut report = SessionCancellationReport::default();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(stem) = path
            .file_stem()
            .and_then(std::ffi::OsStr::to_str)
            .filter(|_| path.extension() == Some(std::ffi::OsStr::new("json")))
        else {
            continue;
        };
        let Ok(candidate) = load_continuation(hermes_home, stem) else {
            continue;
        };
        if candidate.parent_session_id != parent_session_id || candidate.cancelled_reason.is_some()
        {
            continue;
        }
        let _lock = match ContinuationLock::acquire(hermes_home, stem) {
            Ok(lock) => lock,
            Err(SubAgentResumeError::Busy(_)) => {
                report.pending_locked_ids.push(stem.to_string());
                continue;
            }
            Err(err) => return Err(err),
        };
        let mut locked = load_continuation(hermes_home, stem)?;
        locked.cancelled_reason = Some(reason.to_string());
        save_continuation(hermes_home, &locked)?;
        report.superseded_ids.push(stem.to_string());
    }
    report.superseded_ids.sort();
    report.pending_locked_ids.sort();
    Ok(report)
}

/// Marks every pending continuation record belonging to `parent_session_id` as
/// cancelled with `reason`, preventing automatic or delayed resumption after a
/// session stop. Returns the number of newly superseded records.
pub fn supersede_continuations_for_session(
    hermes_home: &Path,
    parent_session_id: &str,
    reason: &str,
) -> Result<usize, SubAgentResumeError> {
    Ok(
        supersede_continuations_for_session_report(hermes_home, parent_session_id, reason)?
            .superseded_ids
            .len(),
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use hermes_core::authority::{
        ApprovalPolicy, ExecutionAttendance, ExecutionAuthority, ExecutionOrigin, NetworkPolicy,
        PrincipalId, PrincipalKind, ProfileId,
    };
    use jiff::Timestamp;

    use super::*;
    use crate::sub_agent_orchestrator::continuation::{
        revalidate_and_persist_resume, SubAgentBudgetUsage, SubAgentExecutionBudget,
        CONTINUATION_SCHEMA_VERSION,
    };

    fn test_authority() -> ExecutionAuthority {
        ExecutionAuthority::try_new(
            ExecutionOrigin::Cli,
            PrincipalId::opaque(PrincipalKind::Cli, "user-1"),
            ProfileId::try_new("default").expect("profile"),
            ExecutionAttendance::Interactive,
            ApprovalPolicy::Strict,
            NetworkPolicy::Full,
        )
        .expect("authority")
    }

    fn make_record(id: &str, session: &str, paused_at: Timestamp) -> SubAgentContinuationRecord {
        SubAgentContinuationRecord {
            schema_version: CONTINUATION_SCHEMA_VERSION,
            sub_agent_id: id.into(),
            parent_session_id: session.into(),
            task: "background check".into(),
            worktree_root: Some(PathBuf::from("/workspace")),
            origin_authority: test_authority(),
            budget: SubAgentExecutionBudget::default(),
            usage: SubAgentBudgetUsage::default(),
            awaiting_approval: false,
            pending_non_idempotent_tool: None,
            cancelled_reason: None,
            paused_at,
        }
    }

    #[test]
    fn supersede_for_session_blocks_resume_and_isolates_other_sessions() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paused_at: Timestamp = "2026-12-15T01:00:00Z".parse().expect("ts");
        let now: Timestamp = "2026-12-15T01:00:05Z".parse().expect("ts");

        assert_eq!(
            supersede_continuations_for_session(tmp.path(), "sess-a", "session stopped")
                .expect("empty dir"),
            0
        );

        save_continuation(tmp.path(), &make_record("sub-a1", "sess-a", paused_at)).unwrap();
        save_continuation(tmp.path(), &make_record("sub-a2", "sess-a", paused_at)).unwrap();
        save_continuation(tmp.path(), &make_record("sub-b1", "sess-b", paused_at)).unwrap();
        // Non-JSON and invalid-id files in the directory must be ignored cleanly.
        std::fs::write(continuation_dir(tmp.path()).join("notes.txt"), b"ignore").unwrap();
        std::fs::write(continuation_dir(tmp.path()).join("..bad.json"), b"{}").unwrap();
        std::fs::write(continuation_dir(tmp.path()).join("corrupt.json"), b"{").unwrap();

        let count = supersede_continuations_for_session(tmp.path(), "sess-a", "session stopped")
            .expect("supersede");
        assert_eq!(count, 2);

        // Idempotent: a second call sees both already cancelled.
        assert_eq!(
            supersede_continuations_for_session(tmp.path(), "sess-a", "session stopped")
                .expect("supersede again"),
            0
        );

        let err =
            revalidate_and_persist_resume(tmp.path(), "sub-a1", &test_authority(), false, now)
                .expect_err("cancelled subagent must not resume");
        assert!(matches!(
            err,
            SubAgentResumeError::Cancelled { ref reason } if reason == "session stopped"
        ));

        // Another session's continuation remains resumable.
        let plan =
            revalidate_and_persist_resume(tmp.path(), "sub-b1", &test_authority(), false, now)
                .expect("other session remains resumable");
        assert_eq!(plan.sub_agent_id, "sub-b1");

        // Non-NotFound read_dir error propagates as Storage error.
        let bad_home = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(bad_home.path().join("subagents")).unwrap();
        std::fs::write(continuation_dir(bad_home.path()), b"not-a-dir").unwrap();
        assert!(matches!(
            supersede_continuations_for_session(bad_home.path(), "sess-a", "stop"),
            Err(SubAgentResumeError::Storage(_))
        ));
    }

    #[test]
    fn late_save_preserves_cancelled_tombstone_after_session_stop() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paused_at: Timestamp = "2026-12-15T01:00:00Z".parse().expect("ts");
        let now: Timestamp = "2026-12-15T01:00:05Z".parse().expect("ts");

        let mut rec = make_record("sub-late", "sess-stop", paused_at);
        save_continuation(tmp.path(), &rec).unwrap();

        assert_eq!(
            supersede_continuations_for_session(tmp.path(), "sess-stop", "parent stopped")
                .expect("supersede"),
            1
        );

        // Simulate a late failure writing back a non-cancelled continuation record.
        rec.usage.iterations_completed = 3;
        rec.cancelled_reason = None;
        save_continuation(tmp.path(), &rec).unwrap();

        let reloaded = load_continuation(tmp.path(), "sub-late").unwrap();
        assert_eq!(reloaded.cancelled_reason.as_deref(), Some("parent stopped"));
        assert_eq!(reloaded.usage.iterations_completed, 3);

        let err =
            revalidate_and_persist_resume(tmp.path(), "sub-late", &test_authority(), false, now)
                .expect_err("late write-back must not resurrect cancelled subagent");
        assert!(matches!(
            err,
            SubAgentResumeError::Cancelled { ref reason } if reason == "parent stopped"
        ));

        // An explicit new cancellation reason replaces the prior reason cleanly.
        rec.cancelled_reason = Some("explicit override".into());
        save_continuation(tmp.path(), &rec).unwrap();
        let overridden = load_continuation(tmp.path(), "sub-late").unwrap();
        assert_eq!(
            overridden.cancelled_reason.as_deref(),
            Some("explicit override")
        );
    }

    #[test]
    fn supersede_report_cancels_available_children_while_reporting_locked_busy_child() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paused_at: Timestamp = "2026-12-15T01:00:00Z".parse().expect("ts");
        let now: Timestamp = "2026-12-15T01:00:05Z".parse().expect("ts");

        let rec1 = make_record("child-1", "sess-s3", paused_at);
        let mut rec2 = make_record("child-2", "sess-s3", paused_at);
        let rec_other = make_record("other-1", "sess-other", paused_at);
        save_continuation(tmp.path(), &rec1).unwrap();
        save_continuation(tmp.path(), &rec2).unwrap();
        save_continuation(tmp.path(), &rec_other).unwrap();

        let busy_lock = ContinuationLock::acquire(tmp.path(), "child-2").expect("hold child-2");
        let first =
            supersede_continuations_for_session_report(tmp.path(), "sess-s3", "session stopped")
                .expect("report with locked child");
        assert_eq!(first.superseded_ids, vec!["child-1"]);
        assert_eq!(first.pending_locked_ids, vec!["child-2"]);

        let err1 =
            revalidate_and_persist_resume(tmp.path(), "child-1", &test_authority(), false, now)
                .expect_err("child-1 cancelled immediately");
        assert!(matches!(err1, SubAgentResumeError::Cancelled { .. }));
        assert_eq!(
            load_continuation(tmp.path(), "child-2")
                .unwrap()
                .cancelled_reason,
            None
        );

        drop(busy_lock);
        let second =
            supersede_continuations_for_session_report(tmp.path(), "sess-s3", "session stopped")
                .expect("report after lock release");
        assert_eq!(second.superseded_ids, vec!["child-2"]);
        assert!(second.pending_locked_ids.is_empty());

        // Late stale write-back preserves cancelled tombstone and completed usage.
        rec2.usage.iterations_completed = 5;
        rec2.cancelled_reason = None;
        save_continuation(tmp.path(), &rec2).unwrap();
        let reloaded = load_continuation(tmp.path(), "child-2").unwrap();
        assert_eq!(
            reloaded.cancelled_reason.as_deref(),
            Some("session stopped")
        );
        assert_eq!(reloaded.usage.iterations_completed, 5);
        assert!(matches!(
            revalidate_and_persist_resume(tmp.path(), "child-2", &test_authority(), false, now),
            Err(SubAgentResumeError::Cancelled { .. })
        ));
        assert!(revalidate_and_persist_resume(
            tmp.path(),
            "other-1",
            &test_authority(),
            false,
            now
        )
        .is_ok());
    }

    #[test]
    fn supersede_report_propagates_non_busy_lock_storage_error() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paused_at: Timestamp = "2026-12-15T01:00:00Z".parse().expect("ts");
        save_continuation(tmp.path(), &make_record("child-err", "sess-err", paused_at)).unwrap();
        std::fs::create_dir(continuation_dir(tmp.path()).join("child-err.lock"))
            .expect("create blocking directory at lock path");
        let err = supersede_continuations_for_session_report(tmp.path(), "sess-err", "stop")
            .expect_err("directory at lock path must return storage error");
        assert!(matches!(err, SubAgentResumeError::Storage(_)));
    }
}
