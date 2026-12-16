//! Unit tests for CLI `App::reset_session` and gateway `/stop` continuation cancellation.

use std::path::{Path, PathBuf};

use hermes_agent::sub_agent_orchestrator::continuation::{
    load_continuation, save_continuation, SubAgentBudgetUsage, SubAgentContinuationRecord,
    SubAgentExecutionBudget, CONTINUATION_SCHEMA_VERSION,
};
use hermes_core::authority::{
    ApprovalPolicy, ExecutionAttendance, ExecutionAuthority, ExecutionOrigin, NetworkPolicy,
    PrincipalId, PrincipalKind, ProfileId,
};
use jiff::Timestamp;

use super::{build_gateway_stop_continuation_handler, format_reset_continuation_notice};

fn continuations_dir(home: &Path) -> PathBuf {
    home.join("subagents").join("continuations")
}

fn hold_continuation_lock(home: &Path, id: &str) -> std::fs::File {
    let dir = continuations_dir(home);
    std::fs::create_dir_all(&dir).expect("create continuations dir");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(format!("{id}.lock")))
        .expect("open lock file");
    file.try_lock().expect("acquire exclusive continuation lock");
    file
}

fn sample_record(id: &str, session_id: &str) -> SubAgentContinuationRecord {
    let authority = ExecutionAuthority::try_new(
        ExecutionOrigin::Cli,
        PrincipalId::opaque(PrincipalKind::Cli, "cli-user"),
        ProfileId::try_new("default").expect("profile"),
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Strict,
        NetworkPolicy::Full,
    )
    .expect("authority");
    let paused_at: Timestamp = "2026-12-16T00:00:00Z".parse().expect("ts");
    SubAgentContinuationRecord {
        schema_version: CONTINUATION_SCHEMA_VERSION,
        sub_agent_id: id.into(),
        parent_session_id: session_id.into(),
        task: "cli delegated task".into(),
        worktree_root: Some(PathBuf::from("/workspace")),
        origin_authority: authority,
        budget: SubAgentExecutionBudget::default(),
        usage: SubAgentBudgetUsage::default(),
        awaiting_approval: false,
        pending_non_idempotent_tool: None,
        cancelled_reason: None,
        paused_at,
    }
}

#[test]
fn cli_reset_session_cancels_unlocked_children_and_surfaces_busy_notice() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut app = crate::app::tests::build_minimal_test_app();
    app.state_root = tmp.path().to_path_buf();
    app.session_id = "cli-sess-1".to_string();

    save_continuation(tmp.path(), &sample_record("cli-child-1", "cli-sess-1")).unwrap();
    save_continuation(tmp.path(), &sample_record("cli-child-2", "cli-sess-1")).unwrap();
    let busy = hold_continuation_lock(tmp.path(), "cli-child-2");

    app.reset_session();
    assert_eq!(
        load_continuation(tmp.path(), "cli-child-1")
            .unwrap()
            .cancelled_reason
            .as_deref(),
        Some("Session reset requested by user.")
    );
    assert_eq!(
        load_continuation(tmp.path(), "cli-child-2")
            .unwrap()
            .cancelled_reason,
        None
    );
    assert!(app.ui_messages.iter().any(|m| {
        m.message.content.as_deref().is_some_and(|c| {
            c.contains("1 background subagent(s) remain busy") && c.contains("cli-child-2")
        })
    }));

    drop(busy);
    app.reset_session();
    assert_eq!(
        load_continuation(tmp.path(), "cli-child-2")
            .unwrap()
            .cancelled_reason
            .as_deref(),
        Some("Session reset requested by user.")
    );
    assert!(app.ui_messages.is_empty());

    let broken = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(broken.path().join("subagents")).unwrap();
    std::fs::write(continuations_dir(broken.path()), b"not-a-dir").unwrap();
    let warning =
        format_reset_continuation_notice(broken.path(), "cli-sess-1").expect("storage warning");
    assert!(warning.contains("Session reset warning: could not cancel persisted subagents"));
}

#[test]
fn gateway_stop_continuation_handler_cancels_unlocked_reports_locked_and_flags_errors() {
    let tmp = tempfile::tempdir().expect("tempdir");
    save_continuation(tmp.path(), &sample_record("gw-1", "tg:chat-1")).unwrap();
    save_continuation(tmp.path(), &sample_record("gw-2", "logical-1")).unwrap();
    let busy = hold_continuation_lock(tmp.path(), "gw-2");

    let handler = build_gateway_stop_continuation_handler(tmp.path().to_path_buf());
    let ids = vec!["tg:chat-1".to_string(), "logical-1".to_string()];
    let outcome = handler(&ids);
    assert_eq!(outcome.pending_locked_ids, vec!["gw-2"]);
    assert!(!outcome.had_error);
    assert_eq!(
        load_continuation(tmp.path(), "gw-1")
            .unwrap()
            .cancelled_reason
            .as_deref(),
        Some("User requested /stop for the active gateway task.")
    );

    drop(busy);
    let second = handler(&ids);
    assert!(second.pending_locked_ids.is_empty());
    assert!(!second.had_error);
    assert_eq!(
        load_continuation(tmp.path(), "gw-2")
            .unwrap()
            .cancelled_reason
            .as_deref(),
        Some("User requested /stop for the active gateway task.")
    );

    let broken = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(broken.path().join("subagents")).unwrap();
    std::fs::write(continuations_dir(broken.path()), b"not-a-dir").unwrap();
    let err_handler = build_gateway_stop_continuation_handler(broken.path().to_path_buf());
    let err_outcome = err_handler(&ids);
    assert!(err_outcome.pending_locked_ids.is_empty());
    assert!(err_outcome.had_error);
}
