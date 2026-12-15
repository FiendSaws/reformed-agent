//! The profile's saved `approvals.mode`, which `/approvals` writes. Its `off` lifts approval only
//! in an attended local CLI or TUI session: gateway, cron, webhook and unattended runs keep
//! theirs, and `HERMES_YOLO_MODE` and per-session `/yolo` work as they did without it.

use hermes_core::authority::{ExecutionAttendance, ExecutionAuthority, ExecutionOrigin};

/// `approvals.mode` from config.yaml with any managed overlay: `manual`, `smart` or `off`. A bare
/// YAML `off` arrives as `false`, and anything unknown is `manual`. Read at each check, so
/// `/approvals` applies to the next command. `smart` has no judge in this build and is enforced
/// as `manual`.
pub fn persistent_approval_mode() -> &'static str {
    let root =
        hermes_config::load_effective_config_yaml_value(&hermes_config::paths::config_path());
    match root
        .as_ref()
        .and_then(|root| root.pointer("/approvals/mode"))
    {
        Some(serde_json::Value::Bool(false)) => "off",
        Some(serde_json::Value::String(mode)) => match mode.trim().to_ascii_lowercase().as_str() {
            "off" => "off",
            "smart" => "smart",
            _ => "manual",
        },
        _ => "manual",
    }
}

/// Whether the saved `off` lifts approval for a session of this origin and attendance.
/// Requires explicit `HERMES_INTERACTIVE` attendance (never `HERMES_EXEC_ASK` alone).
pub(super) fn saved_off_applies(origin: ExecutionOrigin, attendance: ExecutionAttendance) -> bool {
    origin == ExecutionOrigin::Cli
        && attendance == ExecutionAttendance::Interactive
        && super::env_var_enabled("HERMES_INTERACTIVE")
        && persistent_approval_mode() == "off"
}

/// Whether approval is to be lifted: session `/yolo`, `HERMES_YOLO_MODE`, or the saved `off`
/// where it applies.
pub(super) fn yolo_requested(
    session_yolo: bool,
    origin: ExecutionOrigin,
    attendance: ExecutionAttendance,
) -> bool {
    session_yolo || super::yolo_mode_from_env() || saved_off_applies(origin, attendance)
}

/// The bypass request the terminal guard makes for a local, non-gateway command.
pub(crate) fn local_yolo_requested(session_yolo: bool, authority: &ExecutionAuthority) -> bool {
    yolo_requested(session_yolo, authority.origin(), authority.attendance())
}

/// Command approval in this process, as `/approvals` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovalState {
    /// The saved `approvals.mode`.
    pub saved: &'static str,
    /// `HERMES_YOLO_MODE` is set for this process.
    pub env_override: bool,
    /// A dangerous local command would run without asking; hardline blocks still apply.
    pub bypass_active: bool,
}

/// [`ApprovalState`] from the same resolver and request the terminal guard uses.
pub fn approval_state_from_env() -> ApprovalState {
    let session_yolo = super::current_session_yolo_from_env();
    let authority = super::resolve_authority_from_env(session_yolo, false);
    ApprovalState {
        saved: persistent_approval_mode(),
        env_override: super::yolo_mode_from_env(),
        bypass_active: authority.allows_yolo() && local_yolo_requested(session_yolo, &authority),
    }
}
