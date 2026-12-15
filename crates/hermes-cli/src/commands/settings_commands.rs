//! `/approvals`, `/autoprune`, `/battery` and `/refine`: profile settings saved to config.yaml,
//! and the memory/skill review run on demand.

use std::path::Path;

use hermes_config::set_user_config_value;
use hermes_tools::approval::{approval_state_from_env, ApprovalState};

use super::{emit_command_output, AgentError, App, CommandResult};

const APPROVALS_USAGE: &str = "Usage: /approvals [manual|off]";
const AUTOPRUNE_USAGE: &str = "Usage: /autoprune [on|off|status]";
const BATTERY_USAGE: &str = "Usage: /battery [on|off|status]";

fn reply(app: &mut App, text: String) -> Result<CommandResult, AgentError> {
    emit_command_output(app, text);
    Ok(CommandResult::Handled)
}

/// The lower-cased first argument, if any.
fn first_arg(args: &[&str]) -> Option<String> {
    args.first().map(|arg| arg.trim().to_ascii_lowercase())
}

/// A setting under `pointer` in the effective config.yaml (with any managed overlay).
fn config_setting(pointer: &str) -> Option<serde_json::Value> {
    hermes_config::load_effective_config_yaml_value(&hermes_config::paths::config_path())
        .and_then(|root| root.pointer(pointer).cloned())
}

/// `/approvals [manual|off]`: shows or saves the profile's `approvals.mode`.
pub(super) fn handle_approvals_command(
    app: &mut App,
    args: &[&str],
) -> Result<CommandResult, AgentError> {
    let text = approvals_reply(&hermes_config::hermes_home(), first_arg(args).as_deref());
    reply(app, text)
}

fn approvals_reply(home: &Path, requested: Option<&str>) -> String {
    let requested = match requested {
        None | Some("") => return approval_state_text(approval_state_from_env()),
        Some(mode @ ("manual" | "off")) => mode,
        Some("smart") => {
            return format!(
                "Smart approval is not available in this build: no model judges commands here. {}",
                approval_state_text(approval_state_from_env())
            )
        }
        Some(_) => return APPROVALS_USAGE.to_string(),
    };
    if let Err(err) = set_user_config_value(home, "approvals.mode", requested) {
        return format!("Failed to save approval mode: {err}");
    }
    let state = approval_state_from_env();
    if state.saved != requested {
        return format!(
            "Approval mode remains {}; the requested value did not become effective.",
            state.saved
        );
    }
    approval_state_text(state)
}

/// The saved mode, then what applies in this session, as the terminal guard resolves it.
pub(super) fn approval_state_text(state: ApprovalState) -> String {
    let saved = match state.saved {
        "off" => "off",
        "smart" => "smart (this build has no smart approver, so it is enforced as manual)",
        _ => "manual",
    };
    let session = if state.bypass_active {
        "dangerous commands run without approval; hardline blocks still apply"
    } else if state.saved == "off" {
        "the saved off is not active, so dangerous commands still need approval. It applies only to attended local CLI and TUI sessions; cron, webhook, gateway and unattended runs stay protected"
    } else {
        "dangerous commands need approval"
    };
    let env = if state.env_override {
        " HERMES_YOLO_MODE is set for this process and overrides the saved mode in attended sessions."
    } else {
        ""
    };
    format!("Saved approval mode for this profile: {saved}. In this session: {session}.{env}")
}

/// `/autoprune [on|off|status]`: shows or saves `sessions.auto_prune`.
pub(super) fn handle_autoprune_command(
    app: &mut App,
    args: &[&str],
) -> Result<CommandResult, AgentError> {
    let text = autoprune_reply(&hermes_config::hermes_home(), first_arg(args).as_deref());
    reply(app, text)
}

fn autoprune_reply(home: &Path, requested: Option<&str>) -> String {
    let root =
        hermes_config::load_effective_config_yaml_value(&hermes_config::paths::config_path());
    let setting = root
        .as_ref()
        .and_then(|r| r.pointer("/sessions/auto_prune"))
        .and_then(|v| v.as_bool());
    let on = setting.unwrap_or(false);
    let days = root
        .as_ref()
        .and_then(|r| r.pointer("/sessions/retention_days"))
        .and_then(|v| v.as_u64())
        .unwrap_or(90);
    let state = if on { "on" } else { "off" };
    let target = match requested {
        None | Some("" | "status") => {
            let chosen = if setting.is_some() { "your setting" } else { "default" };
            return format!(
                "Auto-prune is {state} ({chosen}), retention {days} days. {AUTOPRUNE_USAGE}"
            );
        }
        Some("on" | "enable" | "yes") => true,
        Some("off" | "disable" | "no") => false,
        Some("later" | "snooze") => {
            return format!(
                "This build never asks about auto-prune, so there is nothing to put off. Auto-prune is {state}."
            )
        }
        Some(_) => return AUTOPRUNE_USAGE.to_string(),
    };
    let value = if target { "true" } else { "false" };
    if let Err(err) = set_user_config_value(home, "sessions.auto_prune", value) {
        return format!("Failed to save auto-prune: {err}");
    }
    if config_setting("/sessions/auto_prune").and_then(|v| v.as_bool()) != Some(target) {
        return format!(
            "Auto-prune remains {state}; the requested value did not become effective."
        );
    }
    if target {
        format!("Auto-prune is on: at start-up, ended sessions inactive for more than {days} days are deleted.")
    } else {
        "Auto-prune is off. `hermes sessions prune` still works any time.".to_string()
    }
}

/// `/battery [on|off|status]` (`/statusbar battery`): the battery level in the status bar,
/// saved as `display.battery`. Without an argument it toggles.
pub(super) fn handle_battery_command(
    app: &mut App,
    args: &[&str],
) -> Result<CommandResult, AgentError> {
    let text = battery_reply(&hermes_config::hermes_home(), first_arg(args).as_deref());
    reply(app, text)
}

fn battery_reply(home: &Path, requested: Option<&str>) -> String {
    let current = crate::battery::visible();
    let target = match requested {
        None | Some("") => !current,
        Some("on") => true,
        Some("off") => false,
        Some("status") => {
            let state = if current { "on" } else { "off" };
            return format!("Battery in the status bar: {state}. {}", battery_now());
        }
        Some(_) => return BATTERY_USAGE.to_string(),
    };
    crate::battery::set_visible(target);
    let saved = match set_user_config_value(home, "display.battery", &target.to_string()) {
        Ok(_) => String::new(),
        Err(err) => format!(" It could not be saved for the next start: {err}"),
    };
    if target {
        format!("Battery in the status bar: on. {}{saved}", battery_now())
    } else {
        format!("Battery in the status bar: off.{saved}")
    }
}

/// The live reading, or why there is none.
pub(super) fn battery_now() -> String {
    battery_now_text(crate::battery::SUPPORTED, crate::battery::read())
}

pub(super) fn battery_now_text(
    supported: bool,
    reading: Option<crate::battery::Reading>,
) -> String {
    match reading {
        _ if !supported => "This platform has no battery reader, so nothing is shown.".to_string(),
        Some(reading) => format!("Now: {}.", crate::battery::format(reading)),
        None => "No battery found, so nothing is shown.".to_string(),
    }
}

/// `/refine [focus]`: the memory/skill review, now, on this conversation.
pub(super) fn handle_refine_command(
    app: &mut App,
    args: &[&str],
) -> Result<CommandResult, AgentError> {
    if app.messages.is_empty() {
        return reply(
            app,
            "Nothing to refine yet: the conversation is empty.".to_string(),
        );
    }
    let focus = args.join(" ");
    drop(app.agent.spawn_refine_review(&app.messages, &focus));
    let focus = focus.trim();
    let text = if focus.is_empty() {
        "Refining in the background: lessons from this conversation are saved to memory and skills when the review finishes.".to_string()
    } else {
        format!("Refining in the background, focused on: {focus}. Lessons are saved to memory and skills when the review finishes.")
    };
    reply(app, text)
}
