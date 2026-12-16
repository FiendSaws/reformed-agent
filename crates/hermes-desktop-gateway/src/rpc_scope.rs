//! Compile-time per-RPC authorization scope inventory (`T3C-5`).
//!
//! Every externally callable JSON-RPC method served by `hermes-desktop-gateway`
//! must have an explicit [`MethodPolicy`] entry here. Unknown methods return
//! `None` and default to denial, never an unrestricted scope.

use serde::{Deserialize, Serialize};

/// Compile-time scope vocabulary for gateway RPC authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RpcScope {
    DiagnosticsRead,
    SessionRead,
    SessionCreate,
    SessionWrite,
    SessionInterrupt,
    ApprovalRespond,
    HostExec,
    ConfigRead,
    ConfigManage,
    ProviderManage,
    SkillProposalManage,
}

/// Whether an RPC method targets a specific session that must also be authorized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionBinding {
    None,
    RequiredParam(&'static str),
    OptionalParam(&'static str),
}

/// Explicit authorization declaration for one JSON-RPC method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MethodPolicy {
    pub method: &'static str,
    pub scope: RpcScope,
    pub session_binding: SessionBinding,
}

use RpcScope as S;
const NO_SID: SessionBinding = SessionBinding::None;
const REQ_SID: SessionBinding = SessionBinding::RequiredParam("session_id");
const OPT_SID: SessionBinding = SessionBinding::OptionalParam("session_id");

macro_rules! p {
    ($m:expr, $s:expr, $b:expr) => {
        MethodPolicy {
            method: $m,
            scope: $s,
            session_binding: $b,
        }
    };
}

/// Complete compile-time authorization table for all gateway JSON-RPC methods.
pub const METHOD_POLICIES: &[MethodPolicy] = &[
    // Diagnostics & readiness probes
    p!("client.hello", S::DiagnosticsRead, NO_SID),
    p!("i18n.catalog", S::DiagnosticsRead, NO_SID),
    p!("setup.runtime_check", S::DiagnosticsRead, NO_SID),
    p!("setup.status", S::DiagnosticsRead, NO_SID),
    p!("wake.status", S::DiagnosticsRead, NO_SID),
    p!("profiles.list", S::DiagnosticsRead, NO_SID),
    p!("commands.catalog", S::DiagnosticsRead, NO_SID),
    p!("complete.slash", S::DiagnosticsRead, NO_SID),
    p!("machine.facts", S::DiagnosticsRead, NO_SID),
    p!("complete.path", S::HostExec, NO_SID),
    p!("projects.tree", S::HostExec, NO_SID),
    // Session lifecycle & reads
    p!("session.create", S::SessionCreate, NO_SID),
    p!("session.list", S::SessionRead, NO_SID),
    p!("session.most_recent", S::SessionRead, NO_SID),
    p!("session.resume", S::SessionRead, REQ_SID),
    p!("session.title", S::SessionRead, REQ_SID),
    p!("session.status", S::SessionRead, REQ_SID),
    p!("session.events.since", S::SessionRead, REQ_SID),
    p!("session.defaults.get", S::SessionRead, REQ_SID),
    // Session mutations, attachments & interrupts
    p!("session.defaults.update", S::SessionWrite, REQ_SID),
    p!("prompt.submit", S::SessionWrite, REQ_SID),
    p!("file.attach", S::SessionWrite, REQ_SID),
    p!("image.attach_bytes", S::SessionWrite, REQ_SID),
    p!("image.attach", S::SessionWrite, REQ_SID),
    p!("image.detach", S::SessionWrite, REQ_SID),
    p!("slash.exec", S::SessionWrite, OPT_SID),
    p!("command.dispatch", S::SessionWrite, OPT_SID),
    p!("paste.collapse", S::SessionWrite, OPT_SID),
    p!("llm.oneshot", S::SessionWrite, NO_SID),
    p!("session.interrupt", S::SessionInterrupt, REQ_SID),
    // Host command execution
    p!("shell.exec", S::HostExec, NO_SID),
    p!("cli.exec", S::HostExec, NO_SID),
    p!("terminal.open", S::HostExec, REQ_SID),
    p!("terminal.write", S::HostExec, REQ_SID),
    p!("terminal.resize", S::HostExec, REQ_SID),
    p!("terminal.read_since", S::HostExec, REQ_SID),
    p!("terminal.detach", S::HostExec, REQ_SID),
    p!("terminal.close", S::HostExec, REQ_SID),
    // Configuration & provider management
    p!("config.get", S::ConfigRead, NO_SID),
    p!("config.set", S::ConfigManage, OPT_SID),
    p!("skills.reload", S::ConfigManage, NO_SID),
    p!("reload.env", S::ConfigManage, NO_SID),
    p!("bot_relay.roster.sync", S::ConfigManage, NO_SID),
    p!("model.options", S::ConfigRead, NO_SID),
    p!("model.save_key", S::ProviderManage, NO_SID),
    p!("model.disconnect", S::ProviderManage, NO_SID),
    p!("provider.verify_key", S::ProviderManage, NO_SID),
    // Local-native skill proposal review & promotion (never granted to SessionWrite/Webapp)
    p!("skills.proposals.list", S::SkillProposalManage, NO_SID),
    p!("skills.proposals.get", S::SkillProposalManage, NO_SID),
    p!("skills.proposals.approve", S::SkillProposalManage, NO_SID),
    p!("skills.proposals.reject", S::SkillProposalManage, NO_SID),
];

/// Looks up the explicit authorization declaration for `method`, or `None` if unknown.
#[must_use]
pub fn policy_for_method(method: &str) -> Option<&'static MethodPolicy> {
    METHOD_POLICIES.iter().find(|entry| entry.method == method)
}
