//! Gateway slash command handler.
//!
//! Processes user-issued slash commands from messaging platforms
//! (Telegram, Discord, Slack, etc.) and returns responses or actions.

/// Result of processing a gateway slash command.
#[derive(Debug, Clone)]
pub enum GatewayCommandResult {
    /// Send a text reply to the user.
    Reply(String),
    /// Reset the session and send a reply.
    ResetSession(String),
    /// Switch the model and send a reply.
    SwitchModel { request: ModelSwitchRequest },
    /// Switch the personality and send a reply.
    SwitchPersonality { name: String, reply: String },
    /// Stop the currently running agent task.
    StopAgent(String),
    /// Queue a follow-up prompt for the currently active session.
    QueuePrompt { prompt: String },
    /// Steer the currently active session without starting a new turn.
    SteerPrompt { prompt: String },
    /// Forward a synthesized prompt into the normal agent loop.
    ForwardPrompt { prompt: String },
    /// Show usage statistics.
    ShowUsage(String),
    /// Compress the conversation context.
    CompressContext(String),
    /// Show insights about the conversation.
    ShowInsights(String),
    /// List, enable, or disable tools.
    ListTools { filter: Option<String> },
    /// Enable a specific tool.
    EnableTool { name: String },
    /// Disable a specific tool.
    DisableTool { name: String },
    /// List sessions.
    ListSessions,
    /// Search sessions by visible title or handle.
    SearchSessions { query: String },
    /// Switch to a specific session.
    SwitchSession { session_id: String },
    /// Show or set usage budget.
    ShowBudget { new_budget: Option<f64> },
    /// Toggle verbose mode.
    ToggleVerbose(String),
    /// Toggle YOLO (auto-approve) mode.
    ToggleYolo(String),
    /// Mute or unmute this chat (`/mute [duration]`).
    Mute(String),
    /// Set the home/working directory.
    SetHome { path: String, reply: String },
    /// Show the current session title.
    ShowTitle,
    /// Set or clear the current session title.
    SetTitle { title: String, reply: String },
    /// Show status information.
    ShowStatus(String),
    /// Show help text.
    ShowHelp(String),
    /// Trigger background task.
    BackgroundTask { prompt: String },
    /// BTW (side conversation) task.
    BtwTask { prompt: String },
    /// Toggle reasoning display.
    ToggleReasoning(String),
    /// Switch gateway turns into or out of priority processing.
    SwitchFast {
        service_tier: Option<String>,
        reply: String,
    },
    /// Retry the last message.
    Retry,
    /// Undo the last exchange.
    Undo,
    /// Approve a user for DM access.
    ApproveUser { user_id: String },
    /// Deny and revoke a user from DM access.
    DenyUser { user_id: String },
    /// Resolve a blocked command approval for this gateway session.
    ResolveCommandApproval {
        choice: hermes_tools::approval::ApprovalChoice,
        resolve_all: bool,
    },
    /// Reload MCP server registry/state.
    ReloadMcp,
    /// Refresh installed skill slash command inventory.
    ReloadSkills,
    /// Switch active provider.
    SwitchProvider { provider: String, reply: String },
    /// Switch active profile.
    SwitchProfile { profile: String, reply: String },
    /// Show or switch current branch.
    SwitchBranch { branch: Option<String> },
    /// Rollback conversation messages.
    Rollback { steps: usize },
    /// Check for updates.
    CheckUpdate,
    /// Show runtime version.
    ShowVersion(String),
    /// Unknown command.
    Unknown(String),
    /// No-op (command handled internally).
    Noop,
}

/// Requested persistence behavior for `/model`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelSwitchScope {
    /// Defer to config (`model_switch.persist_switch_by_default`, default true).
    Default,
    /// Persist the model switch as the gateway default.
    Global,
    /// Apply only to the current gateway session.
    Session,
}

/// Parsed `/model` command payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSwitchRequest {
    pub model: String,
    pub provider: Option<String>,
    pub scope: ModelSwitchScope,
    pub force_refresh: bool,
}

/// Metadata about a slash command.
pub struct CommandInfo {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub description: &'static str,
    pub usage: &'static str,
}

/// All registered gateway slash commands.
pub fn all_commands() -> Vec<CommandInfo> {
    vec![
        CommandInfo {
            name: "/start",
            aliases: &[],
            description: "Acknowledge platform start events without entering the agent loop",
            usage: "/start",
        },
        CommandInfo {
            name: "/new",
            aliases: &[],
            description: "Start a new conversation",
            usage: "/new",
        },
        CommandInfo {
            name: "/reset",
            aliases: &["/clear"],
            description: "Reset the current session",
            usage: "/reset",
        },
        CommandInfo {
            name: "/topic",
            aliases: &[],
            description: "Inspect or restore Telegram topic sessions",
            usage: "/topic [off|help|session-id]",
        },
        CommandInfo {
            name: "/model",
            aliases: &[],
            description: "Show or switch the LLM model",
            usage: "/model [name] [--session|--global] [--provider provider]",
        },
        CommandInfo {
            name: "/personality",
            aliases: &["/persona"],
            description: "Show or switch personality",
            usage: "/personality [name]",
        },
        CommandInfo {
            name: "/retry",
            aliases: &[],
            description: "Retry the last message",
            usage: "/retry",
        },
        CommandInfo {
            name: "/undo",
            aliases: &[],
            description: "Undo the last exchange",
            usage: "/undo",
        },
        CommandInfo {
            name: "/compress",
            aliases: &[],
            description: "Compress conversation context",
            usage: "/compress",
        },
        CommandInfo {
            name: "/usage",
            aliases: &["/cost"],
            description: "Show token usage and cost",
            usage: "/usage",
        },
        CommandInfo {
            name: "/stop",
            aliases: &["/cancel"],
            description: "Stop the running agent",
            usage: "/stop",
        },
        CommandInfo {
            name: "/background",
            aliases: &["/bg"],
            description: "Run a task in the background",
            usage: "/background <prompt>",
        },
        CommandInfo {
            name: "/queue",
            aliases: &["/q"],
            description: "Queue a follow-up for the active gateway session",
            usage: "/queue <prompt>",
        },
        CommandInfo {
            name: "/steer",
            aliases: &[],
            description: "Inject a non-interrupt steering instruction",
            usage: "/steer <prompt>",
        },
        CommandInfo {
            name: "/btw",
            aliases: &[],
            description: "Side conversation without context",
            usage: "/btw <prompt>",
        },
        CommandInfo {
            name: "/learn",
            aliases: &[],
            description: "Turn a user-provided lesson into durable Hermes learning work",
            usage: "/learn <lesson or behavior to learn>",
        },
        CommandInfo {
            name: "/reasoning",
            aliases: &["/think"],
            description: "Toggle reasoning display",
            usage: "/reasoning",
        },
        CommandInfo {
            name: "/fast",
            aliases: &[],
            description: "Switch to fast model",
            usage: "/fast",
        },
        CommandInfo {
            name: "/verbose",
            aliases: &[],
            description: "Toggle verbose output",
            usage: "/verbose",
        },
        CommandInfo {
            name: "/yolo",
            aliases: &[],
            description: "Toggle auto-approve mode",
            usage: "/yolo",
        },
        CommandInfo {
            name: "/sethome",
            aliases: &[],
            description: "Set the working directory",
            usage: "/sethome <path>",
        },
        CommandInfo {
            name: "/status",
            aliases: &[],
            description: "Show current status",
            usage: "/status",
        },
        CommandInfo {
            name: "/version",
            aliases: &[],
            description: "Show Reformed Agent version and build label",
            usage: "/version",
        },
        CommandInfo {
            name: "/agents",
            aliases: &["/tasks"],
            description: "Show active/background task state",
            usage: "/agents",
        },
        CommandInfo {
            name: "/mute",
            aliases: &[],
            description: "Ignore ordinary messages until expiry or /mute again",
            usage: "/mute [duration]",
        },
        CommandInfo {
            name: "/voice",
            aliases: &[],
            description: "Show voice mode status",
            usage: "/voice",
        },
        CommandInfo {
            name: "/title",
            aliases: &[],
            description: "Set or show session title metadata",
            usage: "/title [title]",
        },
        CommandInfo {
            name: "/resume",
            aliases: &[],
            description: "Resume or inspect session continuation state",
            usage: "/resume [query]",
        },
        CommandInfo {
            name: "/approve",
            aliases: &[],
            description: "Authorize a user id for DM access (admin only)",
            usage: "/approve <user_id>",
        },
        CommandInfo {
            name: "/deny",
            aliases: &[],
            description: "Revoke a user id from DM access (admin only)",
            usage: "/deny <user_id>",
        },
        CommandInfo {
            name: "/reload_mcp",
            aliases: &["/mcp_reload"],
            description: "Reload MCP tool/server registrations",
            usage: "/reload_mcp",
        },
        CommandInfo {
            name: "/reload-skills",
            aliases: &["/reload_skills"],
            description: "Refresh installed skill slash command inventory",
            usage: "/reload-skills",
        },
        CommandInfo {
            name: "/provider",
            aliases: &[],
            description: "Show or switch provider",
            usage: "/provider [name]",
        },
        CommandInfo {
            name: "/profile",
            aliases: &[],
            description: "Show or switch profile",
            usage: "/profile [name]",
        },
        CommandInfo {
            name: "/branch",
            aliases: &[],
            description: "Show or switch branch context",
            usage: "/branch [name]",
        },
        CommandInfo {
            name: "/rollback",
            aliases: &[],
            description: "Rollback N latest messages (default 2)",
            usage: "/rollback [steps]",
        },
        CommandInfo {
            name: "/update",
            aliases: &[],
            description: "Check for updates",
            usage: "/update",
        },
        CommandInfo {
            name: "/tools",
            aliases: &[],
            description: "List, enable, or disable tools",
            usage: "/tools [list|enable|disable] [name]",
        },
        CommandInfo {
            name: "/sessions",
            aliases: &[],
            description: "List, search, or switch sessions",
            usage: "/sessions [id|search <query>|find <query>]",
        },
        CommandInfo {
            name: "/budget",
            aliases: &[],
            description: "Show or set usage budget",
            usage: "/budget [amount]",
        },
        CommandInfo {
            name: "/insights",
            aliases: &[],
            description: "Show conversation insights",
            usage: "/insights",
        },
        CommandInfo {
            name: "/help",
            aliases: &["/commands"],
            description: "Show this help message",
            usage: "/help",
        },
    ]
}

fn normalize_command_args(args: &str) -> String {
    let mut normalized = args.to_string();
    for flag in ["provider", "global", "session", "refresh"] {
        for dash in ['\u{2012}', '\u{2013}', '\u{2014}', '\u{2015}'] {
            normalized = normalized.replace(&format!("{dash}{flag}"), &format!("--{flag}"));
        }
    }
    normalized
        .replace("\u{2014}\u{2014}", "--")
        .replace('\u{2014}', "--")
        .replace('\u{2013}', "-")
}

fn parse_model_switch_args(args: &str) -> Result<ModelSwitchRequest, String> {
    let mut is_global = false;
    let mut is_session = false;
    let mut provider: Option<String> = None;
    let mut force_refresh = false;
    let mut model_parts = Vec::new();

    let tokens = args.split_whitespace().collect::<Vec<_>>();
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].to_ascii_lowercase().as_str() {
            "--global" => {
                is_global = true;
                i += 1;
            }
            "--session" => {
                is_session = true;
                i += 1;
            }
            "--refresh" => {
                force_refresh = true;
                i += 1;
            }
            "--provider" => {
                let Some(value) = tokens
                    .get(i + 1)
                    .map(|v| v.trim())
                    .filter(|v| !v.is_empty())
                else {
                    return Err(
                        "Usage: /model <name> [--provider provider] [--session|--global]"
                            .to_string(),
                    );
                };
                provider = Some((*value).to_string());
                i += 2;
            }
            other if other.starts_with("--provider=") => {
                let value = tokens[i]
                    .split_once('=')
                    .map(|(_, value)| value.trim())
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        "Usage: /model <name> [--provider provider] [--session|--global]"
                            .to_string()
                    })?;
                provider = Some(value.to_string());
                i += 1;
            }
            _ => {
                model_parts.push(tokens[i]);
                i += 1;
            }
        }
    }

    let raw_model = model_parts.join(" ");
    let model = raw_model.trim();
    if model.is_empty() {
        if force_refresh {
            return Err(
                "Gateway model catalog refresh requires a model value. Use `/model <name> --refresh`."
                    .to_string(),
            );
        }
        return Err("Usage: /model <name> [--session|--global] [--provider provider]".to_string());
    }

    let model = if model.contains(':') || provider.is_none() {
        model.to_string()
    } else {
        format!("{}:{}", provider.as_deref().unwrap_or_default(), model)
    };

    let scope = if is_session {
        ModelSwitchScope::Session
    } else if is_global {
        ModelSwitchScope::Global
    } else {
        ModelSwitchScope::Default
    };

    Ok(ModelSwitchRequest {
        model,
        provider,
        scope,
        force_refresh,
    })
}

fn parse_fast_service_tier(args: &str) -> Result<Option<String>, String> {
    let value = args.trim();
    if value.is_empty() {
        return Ok(Some("priority".to_string()));
    }
    match value.to_ascii_lowercase().as_str() {
        "fast" | "priority" => Ok(Some("priority".to_string())),
        "off" | "normal" | "standard" | "default" | "none" => Ok(None),
        _ => Err("Usage: /fast [fast|off]".to_string()),
    }
}

pub fn canonical_command_name(raw: &str) -> Option<String> {
    let token = raw
        .trim()
        .trim_start_matches('/')
        .split_whitespace()
        .next()?;
    let token = token.split('@').next().unwrap_or(token).trim();
    if token.is_empty() {
        return None;
    }
    Some(token.to_ascii_lowercase().replace('-', "_"))
}

pub fn is_registered_command_name(raw: &str) -> bool {
    let Some(name) = canonical_command_name(raw) else {
        return false;
    };
    all_commands().into_iter().any(|info| {
        canonical_command_name(info.name).as_deref() == Some(name.as_str())
            || info
                .aliases
                .iter()
                .any(|alias| canonical_command_name(alias).as_deref() == Some(name.as_str()))
    })
}

pub fn should_bypass_active_session(raw: Option<&str>) -> bool {
    raw.is_some_and(is_registered_command_name)
}

fn telegram_topic_help_text() -> String {
    "/topic — Telegram multi-session topic controls\n\n\
Usage:\n\
  /topic             Show Telegram topic-session status\n\
  /topic help        Show this message\n\
  /topic off         Disable Python-style topic binding state (no-op in Rust)\n\
  /topic <id>        Restore a previous session into the current topic\n\n\
Rust gateway behavior:\n\
  Telegram messages with a non-General topic thread are routed as independent \
session lanes using chat_id:thread_id. /new inside a topic resets only that \
topic lane; General topic (thread 1) and threadless messages stay in the root chat."
        .to_string()
}

fn telegram_topic_status_text() -> String {
    "Telegram topic sessions are handled natively by the Rust gateway. \
Non-General Telegram topics use independent session lanes; use /new inside a \
topic to reset only that topic, /sessions to list prior sessions, or \
/topic <session-id> to restore one into the current topic."
        .to_string()
}

fn telegram_topic_off_text() -> String {
    "Telegram Python-style topic binding mode is not enabled in the Rust gateway. \
There are no SQLite topic bindings to clear; existing Telegram topic lanes remain \
isolated by thread ID. The root DM remains a normal Hermes chat."
        .to_string()
}

const LEARN_AUTHORING_STANDARDS: &str = r###"Follow the Hermes skill-authoring standards exactly. These are the same HARDLINE rules a maintainer enforces in review:

Frontmatter:
- name: lowercase-hyphenated, <=64 chars, no spaces.
- description: ONE sentence, <=60 characters, ends with a period. State the capability, not the implementation. No marketing words (powerful, comprehensive, seamless, advanced, robust). Do NOT repeat the skill name. If the description contains a colon, wrap the whole value in double quotes. This is not cosmetic: the system-prompt skill index shows each description in full in every prompt, so a long one costs context on every turn; COUNT the characters and trim before saving.
- version: 0.1.0
- author: the human you are authoring this for, first; "Hermes Agent" second. Never credit only the tool.
- platforms: declare [macos], [linux], and/or [windows] if the skill uses OS-bound primitives. Prefer fixing it cross-platform first; gate only when the dependency is genuinely platform-bound.
- metadata.hermes.tags: a few Capitalized, Relevant, Tags.

Body section order (omit a section only if it genuinely has no content):
1. "# <Human Title>" then a 2-3 sentence intro: what it does, what it does NOT do, and the key dependency stance.
2. "## When to Use" - concrete trigger phrases.
3. "## Prerequisites" - exact env vars, install steps, credentials.
4. "## How to Run" - the canonical invocation, framed through Hermes tools.
5. "## Quick Reference" - a flat command/endpoint list.
6. "## Procedure" - numbered steps with copy-paste-exact commands.
7. "## Pitfalls" - known limits and things that look broken but are not.
8. "## Verification" - one command/check that proves the skill worked.

Hermes-tool framing:
- Reference Hermes tools by name: `terminal`, `read_file`, `write_file`, `search_files`, `patch`, `web_extract`, `web_search`, `vision_analyze`, `browser_navigate`, `delegate_task`, `image_generate`, `text_to_speech`, `cronjob`, `memory`, `skill_view`, `execute_code`.
- Do NOT name shell utilities the agent already has wrapped: say `read_file` not cat/head/tail, `search_files` not grep/rg/find/ls, `patch` not sed/awk, `web_extract` not curl-to-scrape, `write_file` not echo>file or heredocs.
- Third-party CLIs are fine inside scripts, but prose still frames them as "invoke through the `terminal` tool".

Quality bar:
- Prefer exact commands, endpoint URLs, function signatures, and config keys that appear verbatim in the source. Never invent flags, paths, or APIs.
- Keep it tight and scannable. Do not re-paste source docs.
- Do not write a router/index/hub skill that only points at other skills.
- Larger scripts/parsers belong in `scripts/`, references go in `references/`, and templates go in `templates/`."###;

fn build_learn_prompt(source: &str) -> String {
    format!(
        "[/learn] The user wants you to learn a reusable skill from the source(s) they described and save it.\n\n\
What to learn from:\n{source}\n\n\
Do this:\n\
1. Gather the material. Resolve whatever the user named using existing tools: `read_file`/`search_files` for local files or directories, `web_extract` for URLs, the current conversation history if they referred to something you just did, and the pasted text as-is. If scope is ambiguous, make a reasonable choice and note it; do not stall.\n\
2. Author one SKILL.md and save it with `skill_manage` (action=\"create\"). Pick a sensible category. If the procedure needs a non-trivial script, add it under the skill's `scripts/` with `skill_manage` write_file and reference it by relative path.\n\n\
{LEARN_AUTHORING_STANDARDS}\n\n\
When done, tell the user the skill name, its category, and a one-line summary of what it captured."
    )
}

/// Parse and dispatch a gateway slash command.
pub fn handle_command(input: &str) -> GatewayCommandResult {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') {
        return GatewayCommandResult::Unknown(format!("Not a command: {}", trimmed));
    }

    let parts: Vec<&str> = trimmed.splitn(2, ' ').collect();
    let cmd = canonical_command_name(parts[0])
        .map(|name| format!("/{name}"))
        .unwrap_or_else(|| parts[0].to_lowercase());
    let args = normalize_command_args(parts.get(1).map(|s| s.trim()).unwrap_or(""));

    match cmd.as_str() {
        "/start" => GatewayCommandResult::Noop,
        "/new" => GatewayCommandResult::ResetSession("🆕 New conversation started.".to_string()),
        "/reset" | "/clear" => GatewayCommandResult::ResetSession("🔄 Session reset.".to_string()),
        "/topic" => match args.to_ascii_lowercase().as_str() {
            "" | "status" => GatewayCommandResult::Reply(telegram_topic_status_text()),
            "help" | "?" | "-h" | "--help" => {
                GatewayCommandResult::Reply(telegram_topic_help_text())
            }
            "off" | "disable" | "stop" => GatewayCommandResult::Reply(telegram_topic_off_text()),
            _ => GatewayCommandResult::SwitchSession {
                session_id: args.clone(),
            },
        },
        "/model" => {
            if args.is_empty() {
                GatewayCommandResult::Reply(
                    "Current model shown in status. Use /model <name> to switch, or /model <name> --session for a one-off switch.".to_string(),
                )
            } else {
                match parse_model_switch_args(&args) {
                    Ok(request) => GatewayCommandResult::SwitchModel { request },
                    Err(msg) => GatewayCommandResult::Reply(msg),
                }
            }
        }
        "/personality" | "/persona" => {
            if args.is_empty() {
                GatewayCommandResult::Reply("Use /personality <name> to switch.".to_string())
            } else {
                GatewayCommandResult::SwitchPersonality {
                    name: args.clone(),
                    reply: format!("🎭 Personality switched to: {}", args),
                }
            }
        }
        "/retry" => GatewayCommandResult::Retry,
        "/undo" => GatewayCommandResult::Undo,
        "/approve" => {
            let words = args.split_whitespace().collect::<Vec<_>>();
            if words.is_empty() {
                GatewayCommandResult::ResolveCommandApproval {
                    choice: hermes_tools::approval::ApprovalChoice::Once,
                    resolve_all: false,
                }
            } else if words.as_slice() == ["all"] {
                GatewayCommandResult::ResolveCommandApproval {
                    choice: hermes_tools::approval::ApprovalChoice::Once,
                    resolve_all: true,
                }
            } else if words.as_slice() == ["all", "session"] {
                GatewayCommandResult::ResolveCommandApproval {
                    choice: hermes_tools::approval::ApprovalChoice::Session,
                    resolve_all: true,
                }
            } else if words.as_slice() == ["session"] {
                GatewayCommandResult::ResolveCommandApproval {
                    choice: hermes_tools::approval::ApprovalChoice::Session,
                    resolve_all: false,
                }
            } else if words.as_slice() == ["always"] {
                GatewayCommandResult::ResolveCommandApproval {
                    choice: hermes_tools::approval::ApprovalChoice::Always,
                    resolve_all: false,
                }
            } else {
                GatewayCommandResult::ApproveUser {
                    user_id: args.clone(),
                }
            }
        }
        "/deny" => {
            let words = args.split_whitespace().collect::<Vec<_>>();
            if words.is_empty() {
                GatewayCommandResult::ResolveCommandApproval {
                    choice: hermes_tools::approval::ApprovalChoice::Deny,
                    resolve_all: false,
                }
            } else if words.as_slice() == ["all"] {
                GatewayCommandResult::ResolveCommandApproval {
                    choice: hermes_tools::approval::ApprovalChoice::Deny,
                    resolve_all: true,
                }
            } else {
                GatewayCommandResult::DenyUser {
                    user_id: args.clone(),
                }
            }
        }
        "/compress" => GatewayCommandResult::CompressContext("📦 Context compressed.".to_string()),
        "/usage" | "/cost" => {
            GatewayCommandResult::ShowUsage("Usage statistics will be shown.".to_string())
        }
        "/stop" | "/cancel" => GatewayCommandResult::StopAgent("⏹ Agent stopped.".to_string()),
        "/background" | "/bg" => {
            if args.is_empty() {
                GatewayCommandResult::Reply("Usage: /background <prompt>".to_string())
            } else {
                GatewayCommandResult::BackgroundTask {
                    prompt: args.clone(),
                }
            }
        }
        "/queue" | "/q" => {
            if args.is_empty() {
                GatewayCommandResult::Reply(hermes_config::i18n::t("gateway.queue.usage", &[]))
            } else {
                GatewayCommandResult::QueuePrompt {
                    prompt: args.clone(),
                }
            }
        }
        "/steer" => {
            if args.is_empty() {
                GatewayCommandResult::Reply(hermes_config::i18n::t("gateway.steer.usage", &[]))
            } else {
                GatewayCommandResult::SteerPrompt {
                    prompt: args.clone(),
                }
            }
        }
        "/btw" => {
            if args.is_empty() {
                GatewayCommandResult::Reply("Usage: /btw <prompt>".to_string())
            } else {
                GatewayCommandResult::BtwTask {
                    prompt: args.clone(),
                }
            }
        }
        "/learn" => {
            if args.is_empty() {
                GatewayCommandResult::Reply(
                    "Usage: /learn <lesson or behavior to learn>".to_string(),
                )
            } else {
                GatewayCommandResult::ForwardPrompt {
                    prompt: build_learn_prompt(&args),
                }
            }
        }
        "/reasoning" | "/think" => {
            GatewayCommandResult::ToggleReasoning("🧠 Reasoning display toggled.".to_string())
        }
        "/fast" => match parse_fast_service_tier(&args) {
            Ok(Some(service_tier)) => GatewayCommandResult::SwitchFast {
                service_tier: Some(service_tier),
                reply: "⚡ Priority processing enabled for this gateway session.".to_string(),
            },
            Ok(None) => GatewayCommandResult::SwitchFast {
                service_tier: None,
                reply: "⚡ Priority processing disabled for this gateway session.".to_string(),
            },
            Err(msg) => GatewayCommandResult::Reply(msg),
        },
        "/verbose" => GatewayCommandResult::ToggleVerbose("📝 Verbose mode toggled.".to_string()),
        "/yolo" => GatewayCommandResult::ToggleYolo(
            "🤠 YOLO mode toggled. Auto-approving all actions.".to_string(),
        ),
        "/sethome" => {
            if args.is_empty() {
                GatewayCommandResult::Reply("Usage: /sethome <path>".to_string())
            } else {
                GatewayCommandResult::SetHome {
                    path: args.clone(),
                    reply: format!("🏠 Home directory set to: {}", args),
                }
            }
        }
        "/status" => {
            GatewayCommandResult::ShowStatus("Status information will be shown.".to_string())
        }
        "/version" => GatewayCommandResult::ShowVersion(hermes_core::version::version_label()),
        "/agents" | "/tasks" => GatewayCommandResult::Reply(
            "🧵 Active task state is shown by /background list in this Rust gateway.".to_string(),
        ),
        "/mute" => GatewayCommandResult::Mute(args),
        "/voice" => GatewayCommandResult::Reply(
            "🎙 Voice mode status is platform-specific; configured voice routes remain available."
                .to_string(),
        ),
        "/title" => {
            if args.is_empty() {
                GatewayCommandResult::ShowTitle
            } else {
                GatewayCommandResult::SetTitle {
                    title: args.clone(),
                    reply: format!("🏷 Session title set to: {}", args),
                }
            }
        }
        "/resume" => GatewayCommandResult::Reply(
            "↩️ Resume state is loaded from the configured session store when available."
                .to_string(),
        ),
        "/reload_mcp" | "/mcp_reload" => GatewayCommandResult::ReloadMcp,
        "/reload_skills" => GatewayCommandResult::ReloadSkills,
        "/provider" => {
            if args.is_empty() {
                GatewayCommandResult::Reply(
                    "Current provider shown in status. Use /provider <name> to switch.".to_string(),
                )
            } else {
                GatewayCommandResult::SwitchProvider {
                    provider: args.clone(),
                    reply: format!("🔌 Provider switched to: {}", args),
                }
            }
        }
        "/profile" => {
            if args.is_empty() {
                GatewayCommandResult::Reply(
                    "Current profile shown in status. Use /profile <name> to switch.".to_string(),
                )
            } else {
                GatewayCommandResult::SwitchProfile {
                    profile: args.clone(),
                    reply: format!("👤 Profile switched to: {}", args),
                }
            }
        }
        "/branch" => {
            if args.is_empty() {
                GatewayCommandResult::SwitchBranch { branch: None }
            } else {
                GatewayCommandResult::SwitchBranch {
                    branch: Some(args.clone()),
                }
            }
        }
        "/rollback" => {
            if args.is_empty() {
                GatewayCommandResult::Rollback { steps: 2 }
            } else {
                match args.parse::<usize>() {
                    Ok(steps) => GatewayCommandResult::Rollback { steps },
                    Err(_) => GatewayCommandResult::Reply("Usage: /rollback [steps]".to_string()),
                }
            }
        }
        "/update" => GatewayCommandResult::CheckUpdate,
        "/tools" => {
            let tokens: Vec<&str> = args.split_whitespace().collect();
            match tokens.as_slice() {
                [] => GatewayCommandResult::ListTools { filter: None },
                ["list", rest @ ..] => GatewayCommandResult::ListTools {
                    filter: if rest.is_empty() {
                        None
                    } else {
                        Some(rest.join(" "))
                    },
                },
                ["enable", rest @ ..] if !rest.is_empty() => GatewayCommandResult::EnableTool {
                    name: rest.join(" "),
                },
                ["disable", rest @ ..] if !rest.is_empty() => GatewayCommandResult::DisableTool {
                    name: rest.join(" "),
                },
                ["enable"] | ["disable"] => GatewayCommandResult::Reply(
                    "Usage: /tools [list] [filter] | /tools enable <name> | /tools disable <name>"
                        .to_string(),
                ),
                [only] => GatewayCommandResult::ListTools {
                    filter: Some((*only).to_string()),
                },
                _ => GatewayCommandResult::Reply(
                    "Usage: /tools [list] [filter] | /tools enable <name> | /tools disable <name>"
                        .to_string(),
                ),
            }
        }
        "/sessions" => {
            if args.is_empty() {
                GatewayCommandResult::ListSessions
            } else {
                let parts = args.split_whitespace().collect::<Vec<_>>();
                match parts.as_slice() {
                    ["search"] | ["find"] => {
                        GatewayCommandResult::Reply("Usage: /sessions search <query>".to_string())
                    }
                    ["search", rest @ ..] | ["find", rest @ ..] => {
                        GatewayCommandResult::SearchSessions {
                            query: rest.join(" "),
                        }
                    }
                    _ => GatewayCommandResult::SwitchSession {
                        session_id: args.to_string(),
                    },
                }
            }
        }
        "/budget" => {
            if args.is_empty() {
                GatewayCommandResult::ShowBudget { new_budget: None }
            } else {
                match args.trim().parse::<f64>() {
                    Ok(v) if v.is_finite() && v >= 0.0 => GatewayCommandResult::ShowBudget {
                        new_budget: Some(v),
                    },
                    _ => GatewayCommandResult::Reply(
                        "Usage: /budget [amount] — amount must be a non-negative number."
                            .to_string(),
                    ),
                }
            }
        }
        "/insights" => GatewayCommandResult::ShowInsights(
            "📌 Conversation insights will be shown here.".to_string(),
        ),
        "/help" | "/commands" => {
            let mut help = String::from("📖 **Available Commands:**\n\n");
            for cmd_info in all_commands() {
                help.push_str(&format!(
                    "  `{}` — {}\n",
                    cmd_info.usage, cmd_info.description
                ));
            }
            GatewayCommandResult::ShowHelp(help)
        }
        _ => GatewayCommandResult::Unknown(format!(
            "Unknown command: {}. Type /help for available commands.",
            cmd
        )),
    }
}

#[cfg(test)]
#[path = "commands_usage_tests.rs"]
mod usage_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn test_new_command() {
        let new_session = handle_command("/new");
        assert_matches!(new_session, GatewayCommandResult::ResetSession(_));
    }

    #[test]
    fn test_model_switch() {
        assert!(matches!(
            handle_command("/model nousresearch/hermes-4-70b"),
            GatewayCommandResult::SwitchModel { ref request }
                if request.model == "nousresearch/hermes-4-70b"
                    && request.scope == ModelSwitchScope::Default
                    && request.provider.is_none()
        ));
    }

    #[test]
    fn test_model_switch_parses_scope_provider_and_unicode_dashes() {
        let em_dash = '\u{2014}';
        let en_dash = '\u{2013}';

        let em_input = format!("/model glm-5.2 {}provider zai {}session", em_dash, em_dash);
        assert!(matches!(
            handle_command(&em_input),
            GatewayCommandResult::SwitchModel { ref request }
                if request.model == "zai:glm-5.2"
                    && request.provider.as_deref() == Some("zai")
                    && request.scope == ModelSwitchScope::Session
        ));

        let en_input = format!("/model zai/glm-5.2 {}global", en_dash);
        assert!(matches!(
            handle_command(&en_input),
            GatewayCommandResult::SwitchModel { ref request }
                if request.model == "zai/glm-5.2" && request.scope == ModelSwitchScope::Global
        ));

        assert!(matches!(
            handle_command("/model zai/glm-5.2 --global --session"),
            GatewayCommandResult::SwitchModel { ref request }
                if request.scope == ModelSwitchScope::Session
        ));
    }

    #[test]
    fn test_help_command() {
        assert_matches!(
            handle_command("/help"),
            GatewayCommandResult::ShowHelp(text) if text.contains("Available Commands")
        );
        assert_matches!(
            handle_command("/commands"),
            GatewayCommandResult::ShowHelp(text)
                if text.contains("Available Commands")
                    && text.contains("`/start`")
                    && text.contains("`/version`")
                    && text.contains("Ignore ordinary messages until expiry or /mute again")
        );
    }

    #[test]
    fn test_version_command_returns_shared_version_label() {
        assert_matches!(
            handle_command("/version"),
            GatewayCommandResult::ShowVersion(text) if text == hermes_core::version::version_label()
        );
        assert!(should_bypass_active_session(Some("/version")));
    }

    #[test]
    fn test_start_noop_and_fast_service_tier() {
        use GatewayCommandResult::SwitchFast;

        assert_matches!(handle_command("/start"), GatewayCommandResult::Noop);
        for (command, expected) in [("/fast", Some("priority")), ("/fast off", None)] {
            assert_matches!(
                handle_command(command),
                SwitchFast { service_tier, .. } if service_tier.as_deref() == expected,
                "{command}"
            );
        }
        assert_matches!(
            handle_command("/fast turbo"),
            GatewayCommandResult::Reply(text) if text.contains("Usage")
        );
    }

    #[test]
    fn test_topic_command_help_off_and_restore() {
        assert_matches!(
            handle_command("/topic"),
            GatewayCommandResult::Reply(text)
                if text.contains("Telegram topic sessions") && text.contains("Rust gateway")
        );
        assert_matches!(
            handle_command("/topic help"),
            GatewayCommandResult::Reply(text)
                if text.contains("/topic off")
                    && text.contains("/topic <id>")
                    && text.contains("General topic")
        );
        assert_matches!(
            handle_command("/topic off"),
            GatewayCommandResult::Reply(text)
                if text.contains("not enabled in the Rust gateway")
                    && text.contains("no SQLite topic bindings")
        );
        assert_matches!(
            handle_command("/topic session-123"),
            GatewayCommandResult::SwitchSession { session_id } if session_id == "session-123"
        );
    }

    #[test]
    fn test_unknown_command() {
        assert_matches!(handle_command("/xyz123"), GatewayCommandResult::Unknown(_));
    }

    #[test]
    fn test_reload_skills_command() {
        for command in ["/reload-skills", "/reload_skills"] {
            let reload = handle_command(command);
            assert_matches!(reload, GatewayCommandResult::ReloadSkills, "{command}");
        }
    }

    #[test]
    fn test_background_without_args() {
        assert!(matches!(
            handle_command("/background"),
            GatewayCommandResult::Reply(ref msg) if msg.contains("Usage")
        ));
    }

    #[test]
    fn test_background_with_args() {
        assert!(matches!(
            handle_command("/background check disk space"),
            GatewayCommandResult::BackgroundTask { ref prompt } if prompt == "check disk space"
        ));
    }

    #[test]
    fn learn_command_forwards_structured_learning_prompt() {
        assert!(matches!(
            handle_command("/learn prefer targeted tests before full cargo test"),
            GatewayCommandResult::ForwardPrompt { ref prompt }
                if prompt.contains("[/learn]")
                    && prompt.contains("learn a reusable skill")
                    && prompt.contains("prefer targeted tests before full cargo test")
                    && prompt.contains("skill_manage")
        ));
    }

    #[test]
    fn learn_prompt_embeds_full_skill_authoring_standards() {
        let result = handle_command("/learn package an ffmpeg workflow");
        assert!(matches!(
            result,
            GatewayCommandResult::ForwardPrompt { ref prompt } if {
                let lower = prompt.to_ascii_lowercase();
                assert!(lower.contains("<=60"));
                assert!(lower.contains("count the characters"));
                // The skill index in the system prompt shows each description whole.
                assert!(!lower.contains("truncate"), "{prompt}");
                assert!(lower.contains("skill index shows each description in full"));
                assert!(lower.contains("platforms"));
                assert!(lower.contains("author"));
                for tool in ["read_file", "search_files", "patch", "write_file"] {
                    assert!(prompt.contains(tool), "{tool}");
                }
                assert!(prompt.contains("scripts/"));
                assert!(prompt.contains("references/"));
                assert!(prompt.contains("templates/"));
                true
            }
        ));
    }

    #[test]
    fn learn_command_requires_lesson_text_and_is_registered() {
        assert!(matches!(
            handle_command("/learn"),
            GatewayCommandResult::Reply(ref msg) if msg.contains("Usage: /learn")
        ));
        assert!(is_registered_command_name("/learn"));
        assert!(should_bypass_active_session(Some("/learn")));
    }

    #[test]
    fn test_case_insensitive() {
        assert!(matches!(
            handle_command("/NEW"),
            GatewayCommandResult::ResetSession(_)
        ));
    }

    #[test]
    fn test_alias_commands() {
        assert!(matches!(
            handle_command("/clear"),
            GatewayCommandResult::ResetSession(_)
        ));
        assert!(matches!(
            handle_command("/cancel"),
            GatewayCommandResult::StopAgent(_)
        ));
        assert!(matches!(
            handle_command("/reload-mcp"),
            GatewayCommandResult::ReloadMcp
        ));
        assert!(matches!(
            handle_command("/stop@HermesBot"),
            GatewayCommandResult::StopAgent(_)
        ));
    }

    #[test]
    fn test_active_session_bypass_registry() {
        for cmd in [
            "stop",
            "new",
            "reset",
            "approve",
            "deny",
            "status",
            "agents",
            "tasks",
            "background",
            "steer",
            "learn",
            "start",
            "help",
            "commands",
            "update",
            "queue",
            "model",
            "reasoning",
            "voice",
            "insights",
            "title",
            "resume",
            "retry",
            "undo",
            "compress",
            "usage",
            "reload-mcp",
            "sethome",
            "topic",
        ] {
            assert!(should_bypass_active_session(Some(cmd)), "{cmd}");
        }
        assert!(!should_bypass_active_session(Some("foobar")));
        assert!(!should_bypass_active_session(Some("path/to/file.py")));
        assert!(!should_bypass_active_session(None));
    }

    #[test]
    fn test_admin_commands() {
        assert!(matches!(
            handle_command("/approve alice"),
            GatewayCommandResult::ApproveUser { ref user_id } if user_id == "alice"
        ));
        assert!(matches!(
            handle_command("/deny bob"),
            GatewayCommandResult::DenyUser { ref user_id } if user_id == "bob"
        ));
    }

    #[test]
    fn test_command_approval_resolution_commands() {
        use hermes_tools::approval::ApprovalChoice::{Always, Deny, Once, Session};

        for (command, expected_choice, expected_all) in [
            ("/approve", Once, false),
            ("/approve all", Once, true),
            ("/approve session", Session, false),
            ("/approve all session", Session, true),
            ("/approve always", Always, false),
            ("/deny", Deny, false),
            ("/deny all", Deny, true),
        ] {
            let result = handle_command(command);
            assert!(
                matches!(&result, GatewayCommandResult::ResolveCommandApproval { choice, resolve_all }
                    if choice == &expected_choice && *resolve_all == expected_all),
                "{command}: {result:?}"
            );
        }
    }

    #[test]
    fn prompt_commands_report_missing_input_and_keep_supplied_text() {
        for (command, usage) in [
            ("/queue", "Usage: /queue <prompt>"),
            ("/steer", "Usage: /steer <prompt>"),
            ("/btw", "Usage: /btw <prompt>"),
        ] {
            assert!(
                matches!(handle_command(command), GatewayCommandResult::Reply(text) if text == usage)
            );
        }
        assert!(
            matches!(handle_command("/q review the notes"), GatewayCommandResult::QueuePrompt { prompt } if prompt == "review the notes")
        );
        assert!(
            matches!(handle_command("/steer review the notes"), GatewayCommandResult::SteerPrompt { prompt } if prompt == "review the notes")
        );
        assert!(
            matches!(handle_command("/btw review the notes"), GatewayCommandResult::BtwTask { prompt } if prompt == "review the notes")
        );
    }

    #[test]
    fn test_profile_provider_and_rollback_commands() {
        assert!(matches!(
            handle_command("/provider openai"),
            GatewayCommandResult::SwitchProvider { ref provider, .. } if provider == "openai"
        ));
        assert!(matches!(
            handle_command("/profile prod"),
            GatewayCommandResult::SwitchProfile { ref profile, .. } if profile == "prod"
        ));
        for (command, expected_steps) in [("/rollback", 2), ("/rollback 0", 0), ("/rollback 5", 5)]
        {
            assert!(
                matches!(handle_command(command), GatewayCommandResult::Rollback { steps }
                if steps == expected_steps),
                "{command}"
            );
        }
        for command in [
            "/rollback five",
            "/rollback -1",
            "/rollback 2x",
            "/rollback 99999999999999999999999",
        ] {
            assert!(
                matches!(handle_command(command), GatewayCommandResult::Reply(text)
                if text == "Usage: /rollback [steps]"),
                "{command}"
            );
        }
    }

    #[test]
    fn test_title_commands() {
        assert_matches!(handle_command("/title"), GatewayCommandResult::ShowTitle);
        assert_matches!(
            handle_command("/title Release readiness"),
            GatewayCommandResult::SetTitle { title, reply }
                if title == "Release readiness" && reply.contains("Release readiness")
        );
    }

    #[test]
    fn test_tools_list_enable_disable() {
        for (command, expected) in [
            ("/tools", None),
            ("/tools list", None),
            ("/tools list grep", Some("grep")),
            ("/tools my_filter", Some("my_filter")),
        ] {
            assert!(
                matches!(
                    handle_command(command),
                    GatewayCommandResult::ListTools { ref filter } if filter.as_deref() == expected
                ),
                "{command}"
            );
        }
        assert!(matches!(
            handle_command("/tools enable fs_read"),
            GatewayCommandResult::EnableTool { ref name } if name == "fs_read"
        ));
        assert!(matches!(
            handle_command("/tools disable shell"),
            GatewayCommandResult::DisableTool { ref name } if name == "shell"
        ));
        assert!(matches!(
            handle_command("/tools enable"),
            GatewayCommandResult::Reply(ref msg) if msg.contains("Usage")
        ));
    }

    #[test]
    fn test_sessions_and_budget_and_insights() {
        use GatewayCommandResult::ShowBudget;

        let sessions = handle_command("/sessions");
        assert_matches!(sessions, GatewayCommandResult::ListSessions);
        for (command, expected) in [
            ("/sessions search an94", "an94"),
            ("/sessions find AN-94 build", "AN-94 build"),
        ] {
            assert_matches!(
                handle_command(command),
                GatewayCommandResult::SearchSessions { query } if query == expected,
                "{command}"
            );
        }
        assert_matches!(
            handle_command("/sessions search"),
            GatewayCommandResult::Reply(text) if text.contains("/sessions search <query>")
        );
        for (command, expected) in [
            ("/sessions abc-123", "abc-123"),
            ("/sessions multi word id", "multi word id"),
        ] {
            assert_matches!(
                handle_command(command),
                GatewayCommandResult::SwitchSession { session_id } if session_id == expected,
                "{command}"
            );
        }
        let budget = handle_command("/budget");
        assert_matches!(budget, ShowBudget { new_budget: None });
        assert_matches!(
            handle_command("/budget 12.5"),
            ShowBudget { new_budget } if new_budget == Some(12.5)
        );
        for command in ["/budget -1", "/budget nan"] {
            assert_matches!(
                handle_command(command),
                GatewayCommandResult::Reply(text) if text.contains("Usage"),
                "{command}"
            );
        }
        let insights = handle_command("/insights");
        assert_matches!(insights, GatewayCommandResult::ShowInsights(text) if !text.is_empty());
    }
}
