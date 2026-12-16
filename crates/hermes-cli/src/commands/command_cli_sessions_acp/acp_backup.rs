const ACP_MULTIMODAL_PREFIX: &str = "__hermes_acp_parts_json__:";

fn looks_like_openai_parts(parts: &[serde_json::Value]) -> bool {
    !parts.is_empty()
        && parts.iter().all(|part| {
            part.as_object()
                .and_then(|obj| obj.get("type"))
                .and_then(|v| v.as_str())
                .is_some()
        })
}

fn flatten_openai_parts_to_text(parts: &[serde_json::Value]) -> String {
    let mut chunks: Vec<String> = Vec::new();
    for part in parts {
        let Some(obj) = part.as_object() else {
            continue;
        };
        let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "text" => {
                if let Some(text) = obj.get("text").and_then(|v| v.as_str()) {
                    if !text.is_empty() {
                        chunks.push(text.to_string());
                    }
                }
            }
            "image_url" | "input_image" => {
                let url = obj
                    .get("image_url")
                    .and_then(|v| v.get("url"))
                    .and_then(|v| v.as_str())
                    .or_else(|| obj.get("image_url").and_then(|v| v.as_str()))
                    .or_else(|| obj.get("url").and_then(|v| v.as_str()))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !url.is_empty() {
                    chunks.push(format!("[Attached image]\nURL: {url}"));
                }
            }
            _ => {
                if let Some(text) = obj.get("text").and_then(|v| v.as_str()) {
                    if !text.is_empty() {
                        chunks.push(text.to_string());
                    }
                }
            }
        }
    }
    chunks.join("\n")
}

fn acp_history_to_messages(
    history: &[serde_json::Value],
    fallback_user_text: &str,
) -> Vec<hermes_core::Message> {
    let mut messages = Vec::new();

    for item in history {
        let role = item.get("role").and_then(|v| v.as_str()).unwrap_or("");
        let content_value = item.get("content").or_else(|| item.get("text"));
        let content = match content_value {
            Some(serde_json::Value::String(s)) => s.to_string(),
            Some(serde_json::Value::Array(parts)) if looks_like_openai_parts(parts) => {
                // Only content with an image needs the prefixed parts form;
                // text sent that way reads, to the agent loop's answer checks,
                // as JSON with `__hermes_acp_parts_json__` among the user's
                // words, which no reply repeats, so every turn was re-asked.
                let text_only = parts
                    .iter()
                    .all(|part| part.get("type").and_then(|v| v.as_str()) == Some("text"));
                if role == "user" && !text_only {
                    let serialized = serde_json::to_string(parts)
                        .expect("serializing serde_json::Value is infallible");
                    format!("{ACP_MULTIMODAL_PREFIX}{serialized}")
                } else {
                    flatten_openai_parts_to_text(parts)
                }
            }
            Some(serde_json::Value::Object(obj)) => obj
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            _ => String::new(),
        };

        match role {
            "system" if !content.is_empty() => messages.push(hermes_core::Message::system(content)),
            "user" if !content.is_empty() => messages.push(hermes_core::Message::user(content)),
            "assistant" => {
                if let Some(tool_calls_val) = item.get("tool_calls") {
                    if let Ok(tool_calls) =
                        serde_json::from_value::<Vec<hermes_core::ToolCall>>(tool_calls_val.clone())
                    {
                        let assistant = hermes_core::Message::assistant_with_tool_calls(
                            if content.is_empty() {
                                None
                            } else {
                                Some(content)
                            },
                            tool_calls,
                        );
                        messages.push(assistant);
                        continue;
                    }
                }
                if !content.is_empty() {
                    messages.push(hermes_core::Message::assistant(content));
                }
            }
            "tool" if !content.is_empty() => {
                let tool_call_id = item
                    .get("tool_call_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool_call");
                messages.push(hermes_core::Message::tool_result(tool_call_id, content));
            }
            _ => {}
        }
    }

    let has_user_tail = messages
        .last()
        .map(|m| matches!(m.role, hermes_core::MessageRole::User))
        .unwrap_or(false);
    if !has_user_tail && !fallback_user_text.trim().is_empty() {
        messages.push(hermes_core::Message::user(fallback_user_text));
    }

    messages
}

fn acp_tool_arguments(arguments: &str) -> Option<serde_json::Value> {
    let trimmed = arguments.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(
        serde_json::from_str(trimmed)
            .unwrap_or_else(|_| serde_json::Value::String(arguments.to_string())),
    )
}

fn acp_events_from_agent_messages(
    session_id: &str,
    messages: &[hermes_core::Message],
) -> Vec<hermes_acp::AcpEvent> {
    let mut events = Vec::new();
    let mut tool_names_by_id: HashMap<String, String> = HashMap::new();
    let mut generated_ids = 0u64;

    for message in messages {
        match message.role {
            hermes_core::MessageRole::Assistant => {
                for tool_call in message.tool_calls.as_deref().unwrap_or(&[]) {
                    let tool_call_id = if tool_call.id.trim().is_empty() {
                        generated_ids = generated_ids.saturating_add(1);
                        format!("tc-{:08x}", generated_ids)
                    } else {
                        tool_call.id.clone()
                    };
                    tool_names_by_id.insert(tool_call_id.clone(), tool_call.function.name.clone());
                    events.push(hermes_acp::AcpEvent::tool_call_start(
                        session_id,
                        &tool_call_id,
                        &tool_call.function.name,
                        acp_tool_arguments(&tool_call.function.arguments),
                    ));
                }
            }
            hermes_core::MessageRole::Tool => {
                let Some(tool_call_id) = message.tool_call_id.as_deref() else {
                    continue;
                };
                let tool_name = tool_names_by_id
                    .get(tool_call_id)
                    .cloned()
                    .or_else(|| message.name.clone())
                    .unwrap_or_else(|| "tool".to_string());
                events.push(hermes_acp::AcpEvent::tool_call_complete(
                    session_id,
                    tool_call_id,
                    &tool_name,
                    message.content.clone(),
                ));
                if tool_name == "todo" {
                    if let Some(entries) =
                        hermes_acp::plan_entries_from_todo_result(message.content.as_deref())
                    {
                        events.push(hermes_acp::AcpEvent::plan_update(session_id, entries));
                    }
                }
            }
            _ => {}
        }
    }

    events
}

fn acp_usage_from_agent_usage(usage: &hermes_core::UsageStats) -> hermes_acp::Usage {
    hermes_acp::Usage {
        input_tokens: usage.prompt_tokens,
        output_tokens: usage.completion_tokens,
        total_tokens: usage.total_tokens,
        thought_tokens: None,
        cached_read_tokens: (usage.cache_read_tokens > 0).then_some(usage.cache_read_tokens),
    }
}

struct CliAcpPromptExecutor {
    config: Arc<hermes_config::GatewayConfig>,
    tool_registry: Arc<hermes_tools::ToolRegistry>,
    terminal_backend: Arc<dyn hermes_core::TerminalBackend>,
    interrupts: Arc<Mutex<HashMap<String, hermes_agent::InterruptController>>>,
    /// The server's sink: streamed text and reasoning go out as they arrive.
    event_sink: Arc<hermes_acp::EventSink>,
    /// The server's sessions, read for a cancel that came before a turn's
    /// interrupt was registered.
    session_manager: Arc<hermes_acp::SessionManager>,
}

/// Register a turn's interrupt for `session_id`. A cancel covering the turn
/// that the handler recorded before this (it records one before looking for
/// an interrupt) interrupts it at once, so no cancel falls between the two.
fn register_interrupt(
    interrupts: &Mutex<HashMap<String, hermes_agent::InterruptController>>,
    session_manager: &hermes_acp::SessionManager,
    session_id: &str,
) -> hermes_agent::InterruptController {
    let interrupt = hermes_agent::InterruptController::new();
    if let Ok(mut active) = interrupts.lock() {
        active.insert(session_id.to_string(), interrupt.clone());
    }
    if session_manager.cancel_pending(session_id) {
        interrupt.interrupt(None);
    }
    interrupt
}

/// Queues a steer the turn accepted but never delivered as the session's next prompt, ahead of
/// anything queued meanwhile, as upstream sends it. Call it once the turn's controller is out of
/// the registry. A later steer then finds no controller, or is refused by one it cloned before,
/// and either way the handler queues it instead.
fn requeue_leftover_steer(
    interrupt: &hermes_agent::InterruptController,
    sessions: &hermes_acp::SessionManager,
    session_id: &str,
) {
    if let Some(text) = interrupt.take_leftover_steer() {
        sessions.push_queued_prompt_front(session_id, &text);
    }
}

impl CliAcpPromptExecutor {
    fn tools_for_prompt(
        &self,
        session: &hermes_acp::SessionState,
        offered: &[hermes_core::ToolSchema],
    ) -> hermes_agent::agent_loop::ToolRegistry {
        let mut overrides = hermes_tools::ToolOverrides::new();
        if self.config.terminal.backend == hermes_config::TerminalBackendType::Local
            && std::path::Path::new(&session.cwd).is_absolute()
        {
            let handler = hermes_tools::tools::terminal::TerminalHandler::new(Arc::clone(
                &self.terminal_backend,
            ))
            .with_session_workdir(session.cwd.clone());
            overrides.insert("terminal".into(), Arc::new(handler));
        }
        crate::app::bridge_offered_tools_with(&self.tool_registry, offered, overrides)
    }

    fn current_tool_schemas(&self) -> Vec<hermes_core::ToolSchema> {
        hermes_tool_planning::resolve_platform_tool_schemas(
            self.config.as_ref(),
            "cli",
            &self.tool_registry,
        )
    }
}

/// Push reasoning and reply text to the server's sink as they stream, and
/// set `streamed` once any reply text has gone out.
fn acp_stream_callbacks(
    session_id: &str,
    event_sink: Arc<hermes_acp::EventSink>,
    streamed: Arc<std::sync::atomic::AtomicBool>,
) -> hermes_agent::AgentCallbacks {
    let thought_sink = event_sink.clone();
    let thought_session_id = session_id.to_string();
    let stream_session_id = session_id.to_string();
    hermes_agent::AgentCallbacks {
        on_thinking: Some(Box::new(move |thinking: &str| {
            if thinking.trim().is_empty() {
                return;
            }
            thought_sink.push(hermes_acp::AcpEvent::agent_thought_chunk(
                &thought_session_id,
                thinking,
            ));
        })),
        on_stream_delta: Some(Box::new(move |delta: &str| {
            if delta.is_empty() {
                return;
            }
            event_sink.push(hermes_acp::AcpEvent::message_delta(
                &stream_session_id,
                delta,
            ));
            streamed.store(true, std::sync::atomic::Ordering::Release);
        })),
        ..hermes_agent::AgentCallbacks::default()
    }
}

#[async_trait::async_trait]
impl hermes_acp::AcpPromptExecutor for CliAcpPromptExecutor {
    async fn execute_prompt(
        &self,
        session: &hermes_acp::SessionState,
        user_text: &str,
        history: &[serde_json::Value],
    ) -> Result<hermes_acp::PromptExecutionOutput, String> {
        let model = session
            .model
            .clone()
            .or_else(|| self.config.model.clone())
            .unwrap_or_else(|| "dynamic".to_string());

        let provider = crate::app::build_provider(&self.config, &model);
        let mut agent_config = crate::app::build_agent_config(&self.config, &model);
        agent_config.session_id = Some(session.session_id.clone());

        let tool_schemas = self.current_tool_schemas();
        let agent_tools = Arc::new(self.tools_for_prompt(session, &tool_schemas));
        let interrupt =
            register_interrupt(&self.interrupts, &self.session_manager, &session.session_id);
        let streamed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let callbacks = acp_stream_callbacks(
            &session.session_id,
            self.event_sink.clone(),
            streamed.clone(),
        );
        let agent = hermes_agent::attach_discovered_memory(
            hermes_agent::AgentLoop::with_interrupt(
                agent_config,
                agent_tools,
                provider,
                interrupt.clone(),
            )
            .with_callbacks(callbacks),
        );
        let messages = acp_history_to_messages(history, user_text);

        // `run` asks the model for each turn without streaming, so nothing
        // reaches the callbacks before the turn ends; `run_stream` streams and
        // fires `on_stream_delta`, which feeds the sink.
        let result = agent
            .run_stream(messages, Some(tool_schemas), Some(Box::new(|_| {})))
            .await;
        if let Ok(mut active) = self.interrupts.lock() {
            active.remove(&session.session_id);
        }
        requeue_leftover_steer(&interrupt, &self.session_manager, &session.session_id);
        let result = result.map_err(|e| e.to_string())?;
        let response_text = result
            .messages
            .iter()
            .rev()
            .find(|m| matches!(m.role, hermes_core::MessageRole::Assistant))
            .and_then(|m| m.content.clone())
            .unwrap_or_default();

        let usage = result.usage.as_ref().map(acp_usage_from_agent_usage);
        let events = acp_events_from_agent_messages(&session.session_id, &result.messages);

        Ok(hermes_acp::PromptExecutionOutput {
            response_text,
            usage,
            total_turns: Some(result.total_turns),
            events,
            streamed_text: streamed.load(std::sync::atomic::Ordering::Acquire),
        })
    }

    fn steer_prompt(
        &self,
        session: &hermes_acp::SessionState,
        guidance: &str,
    ) -> Result<bool, String> {
        let controller = self
            .interrupts
            .lock()
            .map_err(|_| "ACP interrupt registry poisoned".to_string())?
            .get(&session.session_id)
            .cloned();
        if let Some(controller) = controller {
            Ok(controller.steer(guidance))
        } else {
            Ok(false)
        }
    }

    fn cancel_prompt(&self, session: &hermes_acp::SessionState) {
        let controller = self
            .interrupts
            .lock()
            .ok()
            .and_then(|active| active.get(&session.session_id).cloned());
        if let Some(controller) = controller {
            controller.interrupt(None);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AcpSetupDependencyCheck {
    dependency: &'static str,
    command: &'static str,
    interactive: bool,
    available: bool,
}

fn acp_command_exists(command: &str) -> bool {
    command_on_path(command)
}

fn acp_setup_browser_dependency_checks<F>(
    assume_yes: bool,
    mut command_exists: F,
) -> Result<Vec<AcpSetupDependencyCheck>, hermes_core::AgentError>
where
    F: FnMut(&str) -> bool,
{
    let interactive = !assume_yes;
    let mut checks = Vec::new();

    for (dependency, command) in [("node", "node"), ("browser", "agent-browser")] {
        let available = command_exists(command);
        checks.push(AcpSetupDependencyCheck {
            dependency,
            command,
            interactive,
            available,
        });
        if !available {
            return Err(hermes_core::AgentError::Config(format!(
                "ACP browser setup requires {dependency} dependency command `{command}`. Install it, then rerun `hermes acp setup-browser{}`.",
                if assume_yes { " --yes" } else { "" }
            )));
        }
    }

    Ok(checks)
}

/// Handle `hermes acp [action]`.
pub async fn handle_cli_acp(
    action: Option<String>,
    assume_yes: bool,
) -> Result<(), hermes_core::AgentError> {
    match action.as_deref().unwrap_or("start") {
        "start" => {
            let config = hermes_config::load_config(None)
                .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;

            let model = config
                .model
                .clone()
                .unwrap_or_else(|| "dynamic".to_string());
            let max_turns = config.max_turns as usize;

            // stdout carries the ACP messages.
            eprintln!(
                "Starting ACP server (model={}, max_turns={})...",
                model, max_turns
            );

            let tool_registry = Arc::new(hermes_tools::ToolRegistry::new());
            let terminal_backend = crate::terminal_backend::build_terminal_backend(&config);
            let skill_store = Arc::new(hermes_skills::FileSkillStore::new(
                hermes_config::skills_dir(),
            ));
            let skill_provider: Arc<dyn hermes_core::SkillProvider> =
                Arc::new(hermes_skills::SkillManager::new(skill_store));
            hermes_tools::register_builtin_tools(
                &tool_registry,
                Arc::clone(&terminal_backend),
                skill_provider,
            );
            crate::runtime_tool_wiring::wire_stdio_clarify_backend(&tool_registry);
            let cron_data_dir = hermes_config::cron_dir();
            tokio::fs::create_dir_all(&cron_data_dir)
                .await
                .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
            let cron_scheduler = Arc::new(build_runtime_cron_scheduler(
                &config,
                &model,
                cron_data_dir,
                &tool_registry,
            ));
            cron_scheduler
                .load_persisted_jobs()
                .await
                .map_err(|e| hermes_core::AgentError::Config(format!("cron load: {e}")))?;
            cron_scheduler.start().await;
            crate::runtime_tool_wiring::wire_cron_scheduler_backend(&tool_registry, cron_scheduler);
            let mcp_manager = Arc::new(tokio::sync::Mutex::new(hermes_mcp::McpManager::new(
                tool_registry.clone(),
            )));

            let event_sink = Arc::new(hermes_acp::EventSink::default());
            let session_manager = Arc::new(hermes_acp::SessionManager::new());
            let prompt_executor = Arc::new(CliAcpPromptExecutor {
                config: Arc::new(config.clone()),
                tool_registry: tool_registry.clone(),
                terminal_backend,
                interrupts: Arc::new(Mutex::new(HashMap::new())),
                event_sink: event_sink.clone(),
                session_manager: session_manager.clone(),
            });

            let permission_store = Arc::new(hermes_acp::PermissionStore::new());
            let handler = Arc::new(
                hermes_acp::HermesAcpHandler::new(
                    session_manager.clone(),
                    event_sink.clone(),
                    permission_store.clone(),
                )
                .with_mcp_components(tool_registry, mcp_manager)
                .with_prompt_executor(prompt_executor),
            );
            let server = hermes_acp::AcpServer::with_components(
                handler,
                session_manager,
                event_sink,
                permission_store,
            );

            server
                .run()
                .await
                .map_err(|e| hermes_core::AgentError::Io(format!("ACP server error: {}", e)))?;
        }
        "check" => {
            println!("Hermes ACP check OK");
        }
        "version" | "--version" => {
            handle_cli_version()?;
        }
        "setup" => {
            println!("ACP setup is handled by the Rust model/provider setup flow.");
            println!("Run `hermes acp --setup` or `hermes model` to configure a provider/model.");
        }
        "setup-browser" | "setup_browser" => {
            let checks = acp_setup_browser_dependency_checks(assume_yes, acp_command_exists)?;
            for check in checks {
                println!(
                    "ACP browser dependency {} (`{}`): OK{}",
                    check.dependency,
                    check.command,
                    if check.interactive {
                        ""
                    } else {
                        " (non-interactive)"
                    }
                );
            }
            println!("Hermes ACP browser setup OK");
        }
        "status" => {
            println!("ACP server: not running");
            println!("ACP runs as a stdio JSON-RPC server in the foreground.");
            println!("Start with `hermes acp start`.");
        }
        "stop" => {
            println!("ACP stop is not a separate command in stdio mode.");
            println!("If running, stop it by closing the parent process or sending Ctrl+C.");
        }
        "restart" => {
            println!("ACP restart in stdio mode is equivalent to stop + start.");
            println!("Use:");
            println!("  1) Stop the current process (Ctrl+C)");
            println!("  2) Run `hermes acp start`");
        }
        other => {
            println!("Unknown ACP action '{}'.", other);
            println!(
                "Available actions: start, status, stop, restart, check, setup, setup-browser, version"
            );
        }
    }
    Ok(())
}

const CLI_BACKUP_HERMES_PREFIX: &str = "hermes";
const CLI_BACKUP_EXTERNAL_PREFIX: &str = "external";

fn backup_secret_like_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    matches!(name, ".env" | "auth.json" | "state.db")
        || path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext, "env" | "json" | "conf"))
}

fn safe_relative_archive_path(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => out.push(part),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn backup_collect_regular_files(base: &Path) -> Vec<PathBuf> {
    let Ok(meta) = std::fs::symlink_metadata(base) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() {
        return Vec::new();
    }
    if meta.is_file() {
        return vec![base.to_path_buf()];
    }
    if !meta.is_dir() {
        return Vec::new();
    }

    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(base) else {
        return files;
    };
    for (path, meta) in entries.flatten().filter_map(|entry| {
        let path = entry.path();
        std::fs::symlink_metadata(&path)
            .ok()
            .map(|meta| (path, meta))
    }) {
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            files.extend(backup_collect_regular_files(&path));
        } else if meta.is_file() {
            files.push(path);
        }
    }
    files
}

/// Archives `hermes_dir` as `hermes/`, leaving out `state-snapshots`: up to 20 local copies of
/// the home's state that `/backup snapshot` keeps, which would make each archive about 20 times
/// larger, and the archive is itself a copy of that state.
fn append_home<W: std::io::Write>(
    tar: &mut tar::Builder<W>,
    hermes_dir: &Path,
) -> std::io::Result<()> {
    tar.append_dir(CLI_BACKUP_HERMES_PREFIX, hermes_dir)?;
    for entry in std::fs::read_dir(hermes_dir)? {
        let entry = entry?;
        if entry.file_name() == "state-snapshots" {
            continue;
        }
        let name = Path::new(CLI_BACKUP_HERMES_PREFIX).join(entry.file_name());
        match entry.path().is_dir() {
            true => tar.append_dir_all(&name, entry.path())?,
            false => tar.append_path_with_name(entry.path(), &name)?,
        }
    }
    Ok(())
}

fn collect_memory_provider_external_backup_files(
    hermes_dir: &Path,
    home_dir: &Path,
) -> Vec<(PathBuf, PathBuf)> {
    let declared_paths: Vec<PathBuf> = hermes_agent::memory_plugins::discover_available_providers()
        .into_iter()
        .flat_map(|provider| provider.backup_paths())
        .collect();
    // Windows resolves the account's known folder independently of the
    // test's HOME. Rebase provider declarations before any file lookup.
    #[cfg(all(test, windows))]
    let declared_paths = declared_paths
        .into_iter()
        .filter_map(|path| Some(home_dir.join(path.strip_prefix(dirs::home_dir()?).ok()?)));
    collect_external_backup_files_from_paths(declared_paths, hermes_dir, home_dir)
}

fn resolve_external_backup_entry(
    file: &Path,
    home_resolved: &Path,
    seen: &mut HashSet<PathBuf>,
) -> Option<(PathBuf, PathBuf)> {
    let file_resolved = file.canonicalize().ok()?;
    if !seen.insert(file_resolved.clone()) {
        return None;
    }
    let rel_to_home = file_resolved.strip_prefix(home_resolved).ok()?;
    let mut archive_path = PathBuf::from(CLI_BACKUP_EXTERNAL_PREFIX);
    archive_path.push(rel_to_home);
    Some((file_resolved, archive_path))
}

fn collect_external_backup_files_from_paths(
    declared_paths: impl IntoIterator<Item = PathBuf>,
    hermes_dir: &Path,
    home_dir: &Path,
) -> Vec<(PathBuf, PathBuf)> {
    let Ok(home_resolved) = home_dir.canonicalize() else {
        return Vec::new();
    };
    let hermes_resolved = hermes_dir.canonicalize().ok();
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for declared in declared_paths {
        let Ok(resolved) = declared.canonicalize() else {
            continue;
        };
        if !resolved.starts_with(&home_resolved) {
            continue;
        }
        if hermes_resolved
            .as_ref()
            .is_some_and(|hermes| resolved.starts_with(hermes))
        {
            continue;
        }
        for file in backup_collect_regular_files(&resolved) {
            if let Some(entry) = resolve_external_backup_entry(&file, &home_resolved, &mut seen) {
                out.push(entry);
            }
        }
    }

    out
}

fn restore_archive_entry_target(
    member: &Path,
    hermes_dir: &Path,
    home_dir: &Path,
) -> Option<PathBuf> {
    let safe = safe_relative_archive_path(member)?;
    let mut components = safe.components();
    let first = components.next()?.as_os_str().to_string_lossy().to_string();
    let rel: PathBuf = components.as_path().to_path_buf();
    if rel.as_os_str().is_empty() {
        return None;
    }
    // The desktop gateway's waiting prompts are not restored: they would run again.
    let store = |path: &Path| {
        path.to_str()
            .is_some_and(hermes_desktop_gateway::chat::is_admissions_file)
    };
    match first.as_str() {
        CLI_BACKUP_EXTERNAL_PREFIX => Some(home_dir.join(rel)),
        CLI_BACKUP_HERMES_PREFIX => (!store(&rel)).then(|| hermes_dir.join(rel)),
        _ => (!store(&safe)).then(|| hermes_dir.join(safe)),
    }
}

// Fixed limits apply to the whole archive, including members skipped during extraction.
const MAX_BACKUP_RESTORE_ENTRIES: usize = 10_000;
const MAX_BACKUP_RESTORE_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BACKUP_RESTORE_TOTAL_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
struct BackupRestoreLimits {
    max_entries: usize,
    max_entry_bytes: u64,
    max_total_bytes: u64,
}

impl Default for BackupRestoreLimits {
    fn default() -> Self {
        Self {
            max_entries: MAX_BACKUP_RESTORE_ENTRIES,
            max_entry_bytes: MAX_BACKUP_RESTORE_ENTRY_BYTES,
            max_total_bytes: MAX_BACKUP_RESTORE_TOTAL_BYTES,
        }
    }
}

fn restore_backup_archive(
    archive: tar::Archive<flate2::read::GzDecoder<std::fs::File>>,
    hermes_dir: &Path,
    home_dir: &Path,
) -> Result<(usize, usize), hermes_core::AgentError> {
    restore_backup_archive_with_limits(
        archive,
        hermes_dir,
        home_dir,
        BackupRestoreLimits::default(),
    )
}

fn restore_backup_archive_with_limits(
    archive: tar::Archive<flate2::read::GzDecoder<std::fs::File>>,
    hermes_dir: &Path,
    home_dir: &Path,
    limits: BackupRestoreLimits,
) -> Result<(usize, usize), hermes_core::AgentError> {
    let checked = checked_backup(archive, limits)?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(checked));
    std::fs::create_dir_all(hermes_dir).map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
    read_backup_entries(&mut archive, limits, Some((hermes_dir, home_dir)))
}

// Save only the compressed bytes read during preflight. A concurrent save
// cannot change the input between validation and extraction.
fn checked_backup(
    archive: tar::Archive<flate2::read::GzDecoder<std::fs::File>>,
    limits: BackupRestoreLimits,
) -> Result<std::fs::File, hermes_core::AgentError> {
    use std::io::{Read, Seek, Write};

    fn with_context<T>(step: &str, result: std::io::Result<T>) -> std::io::Result<T> {
        result.map_err(|e| std::io::Error::new(e.kind(), format!("{step}: {e}")))
    }

    struct Snapshot<'a> {
        source: std::fs::File,
        copy: &'a mut std::fs::File,
    }

    impl Read for Snapshot<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.source.read(buf)?;
            with_context("Write backup snapshot", self.copy.write_all(&buf[..n]))?;
            Ok(n)
        }
    }

    let mut source = archive.into_inner().into_inner();
    with_context("Rewind backup", source.rewind())?;
    let mut copy = with_context("Create backup snapshot", tempfile::tempfile())?;
    let reader = Snapshot {
        source,
        copy: &mut copy,
    };
    let mut preflight = tar::Archive::new(flate2::read::GzDecoder::new(reader));
    read_backup_entries(&mut preflight, limits, None)?;
    with_context("Rewind backup snapshot", copy.rewind())?;
    Ok(copy)
}

fn read_backup_entries<R: std::io::Read>(
    archive: &mut tar::Archive<R>,
    limits: BackupRestoreLimits,
    destinations: Option<(&Path, &Path)>,
) -> Result<(usize, usize), hermes_core::AgentError> {
    let mut restored = 0usize;
    let mut restored_external = 0usize;
    let mut entry_count = 0usize;
    let mut total_bytes = 0u64;

    let entries = archive
        .entries()
        .map_err(|e| hermes_core::AgentError::Io(format!("Read archive error: {}", e)))?;
    for entry in entries {
        entry_count += 1;
        if entry_count > limits.max_entries {
            return Err(hermes_core::AgentError::Io(format!(
                "Archive exceeds maximum entry count limit ({})",
                limits.max_entries
            )));
        }
        let mut entry = entry
            .map_err(|e| hermes_core::AgentError::Io(format!("Archive entry error: {}", e)))?;
        let entry_path = entry
            .path()
            .map_err(|e| hermes_core::AgentError::Io(format!("Archive path error: {}", e)))?
            .into_owned();
        // PAX metadata can override the size in the raw tar header.
        let entry_size = entry.size();
        if entry_size > limits.max_entry_bytes {
            return Err(hermes_core::AgentError::Io(format!(
                "Archive entry {} exceeds maximum size limit ({} > {} bytes)",
                entry_path.display(),
                entry_size,
                limits.max_entry_bytes
            )));
        }
        total_bytes = total_bytes
            .checked_add(entry_size)
            .filter(|&sum| sum <= limits.max_total_bytes)
            .ok_or_else(|| {
                hermes_core::AgentError::Io(format!(
                    "Archive exceeds maximum total extracted size limit ({} bytes)",
                    limits.max_total_bytes
                ))
            })?;
        let Some((hermes_dir, home_dir)) = destinations else {
            continue;
        };
        let Some(target) = restore_archive_entry_target(&entry_path, hermes_dir, home_dir) else {
            continue;
        };
        let is_external = safe_relative_archive_path(&entry_path)
            .and_then(|p| p.components().next().map(|c| c.as_os_str().to_owned()))
            .is_some_and(|first| first == CLI_BACKUP_EXTERNAL_PREFIX);
        let entry_type = entry.header().entry_type();

        if entry_type.is_dir() {
            std::fs::create_dir_all(&target)
                .map_err(|e| hermes_core::AgentError::Io(format!("Create dir error: {}", e)))?;
            continue;
        }
        if !(entry_type.is_file() || entry_type == tar::EntryType::Regular) {
            continue;
        }
        let parent = target.parent().expect("backup target has parent directory");
        std::fs::create_dir_all(parent)
            .map_err(|e| hermes_core::AgentError::Io(format!("Create dir error: {}", e)))?;
        entry
            .unpack(&target)
            .map_err(|e| hermes_core::AgentError::Io(format!("Extract error: {}", e)))?;
        if is_external {
            restored_external += 1;
            if backup_secret_like_file(&target) {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Ok(mut permissions) = std::fs::metadata(&target).map(|m| m.permissions())
                    {
                        permissions.set_mode(0o600);
                        let _ = std::fs::set_permissions(&target, permissions);
                    }
                }
            }
        }
        restored += 1;
    }

    Ok((restored, restored_external))
}

/// Handle `hermes backup [output]`.
pub async fn handle_cli_backup(output: Option<String>) -> Result<(), hermes_core::AgentError> {
    let hermes_dir = hermes_config::hermes_home();
    if !hermes_dir.exists() {
        println!(
            "Hermes home directory not found at {}",
            hermes_dir.display()
        );
        return Ok(());
    }
    let out = output.unwrap_or_else(|| {
        format!(
            "hermes-backup-{}.tar.gz",
            jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S")
        )
    });
    println!("Backing up {} -> {}", hermes_dir.display(), out);

    let archive_out = out.clone();
    let external_files = tokio::task::spawn_blocking(move || {
        let out = archive_out;
        let tar_gz = std::fs::File::create(&out)
            .map_err(|e| hermes_core::AgentError::Io(format!("Cannot create {}: {}", out, e)))?;
        let enc = flate2::write::GzEncoder::new(tar_gz, flate2::Compression::default());
        let mut tar = tar::Builder::new(enc);
        append_home(&mut tar, &hermes_dir)
            .map_err(|e| hermes_core::AgentError::Io(format!("Tar error: {}", e)))?;
        let home_dir = crate::account_home().unwrap_or_else(|| PathBuf::from("."));
        let external_files = collect_memory_provider_external_backup_files(&hermes_dir, &home_dir);
        for (file, archive_path) in &external_files {
            tar.append_path_with_name(file, archive_path)
                .map_err(|e| hermes_core::AgentError::Io(format!("Tar external error: {}", e)))?;
        }
        // Finish the gzip stream explicitly: dropping the encoder ignores a
        // failed final write and leaves a truncated archive.
        tar.into_inner()
            .and_then(flate2::write::GzEncoder::finish)
            .map_err(|e| hermes_core::AgentError::Io(format!("Tar finish error: {}", e)))?;
        Ok::<_, hermes_core::AgentError>(external_files)
    })
    .await
    .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))?;

    let size = tokio::fs::metadata(&out)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    println!("Backup complete: {} ({} KB)", out, size / 1024);
    if !external_files.is_empty() {
        println!(
            "Included {} memory-provider file(s) stored outside HERMES_HOME.",
            external_files.len()
        );
    }
    Ok(())
}

/// Handle `hermes import <path>`.
pub async fn handle_cli_import(path: String) -> Result<(), hermes_core::AgentError> {
    let src = std::path::Path::new(&path);
    if !src.exists() {
        return Err(hermes_core::AgentError::Io(format!(
            "Backup archive not found: {}",
            path
        )));
    }
    println!("Importing configuration from: {}", path);

    let hermes_dir = hermes_config::hermes_home();
    let archive_path = path.clone();
    let restore_dir = hermes_dir.clone();
    let (restored, restored_external) = tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&archive_path).map_err(|e| {
            hermes_core::AgentError::Io(format!("Cannot open {}: {}", archive_path, e))
        })?;
        let dec = flate2::read::GzDecoder::new(file);
        let archive = tar::Archive::new(dec);
        let home_dir = crate::account_home().unwrap_or_else(|| PathBuf::from("."));
        restore_backup_archive(archive, &restore_dir, &home_dir)
    })
    .await
    .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))?;

    println!(
        "Import complete. {} files restored to {}",
        restored,
        hermes_dir.display()
    );
    if restored_external > 0 {
        println!(
            "Restored {} memory-provider file(s) outside HERMES_HOME.",
            restored_external
        );
    }
    Ok(())
}

/// Handle `hermes version`.
pub fn handle_cli_version() -> Result<(), hermes_core::AgentError> {
    println!("{}", hermes_core::version::version_label());
    Ok(())
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "acp_backup_coverage_gen.rs"]
mod coverage_gen_commands_command_cli_sessions_acp_acp_backup;

#[cfg(test)]
mod restore_limit_tests {
    use super::*;

    fn build_tar_gz(path: &Path, entries: &[(&str, &[u8])]) {
        let file = std::fs::File::create(path).unwrap();
        let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut tar = tar::Builder::new(enc);
        for &(name, body) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_mode(0o644);
            header.set_size(u64::try_from(body.len()).unwrap());
            tar.append_data(&mut header, name, body).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn restore_backup_archive_rejects_excessive_entry_count() {
        let sandbox = tempfile::tempdir().unwrap();
        let archive_path = sandbox.path().join("many.tar.gz");
        let hermes = sandbox.path().join("hermes");
        let home = sandbox.path().join("home");
        build_tar_gz(
            &archive_path,
            &[
                ("hermes/a.txt", b"a"),
                ("hermes/b.txt", b"b"),
                ("hermes/c.txt", b"c"),
            ],
        );
        let file = std::fs::File::open(&archive_path).unwrap();
        let archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let err = restore_backup_archive_with_limits(
            archive,
            &hermes,
            &home,
            BackupRestoreLimits {
                max_entries: 2,
                max_entry_bytes: 1024,
                max_total_bytes: 4096,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("maximum entry count limit"));
        assert!(!hermes.exists());
    }

    #[test]
    fn restore_backup_archive_rejects_oversized_entry() {
        let sandbox = tempfile::tempdir().unwrap();
        let archive_path = sandbox.path().join("big-entry.tar.gz");
        let hermes = sandbox.path().join("hermes");
        let home = sandbox.path().join("home");
        build_tar_gz(&archive_path, &[("hermes/big.bin", b"0123456789")]);
        let file = std::fs::File::open(&archive_path).unwrap();
        let archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let err = restore_backup_archive_with_limits(
            archive,
            &hermes,
            &home,
            BackupRestoreLimits {
                max_entries: 10,
                max_entry_bytes: 5,
                max_total_bytes: 4096,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("maximum size limit"));
    }

    #[test]
    fn restore_backup_archive_rejects_excessive_total_size() {
        let sandbox = tempfile::tempdir().unwrap();
        let archive_path = sandbox.path().join("big-total.tar.gz");
        let hermes = sandbox.path().join("hermes");
        let home = sandbox.path().join("home");
        std::fs::create_dir_all(&hermes).unwrap();
        std::fs::write(hermes.join("one.bin"), b"original").unwrap();
        build_tar_gz(
            &archive_path,
            &[("hermes/one.bin", b"12345"), ("hermes/two.bin", b"67890")],
        );
        let file = std::fs::File::open(&archive_path).unwrap();
        let archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let err = restore_backup_archive_with_limits(
            archive,
            &hermes,
            &home,
            BackupRestoreLimits {
                max_entries: 10,
                max_entry_bytes: 8,
                max_total_bytes: 9,
            },
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("maximum total extracted size limit"));
        assert_eq!(std::fs::read(hermes.join("one.bin")).unwrap(), b"original");
        assert!(!hermes.join("two.bin").exists());
    }

    #[test]
    fn skipped_entries_count_towards_limits_on_both_passes() {
        let sandbox = tempfile::tempdir().unwrap();
        let path = sandbox.path().join("skipped.tar.gz");
        let dest = sandbox.path().join("restore");
        // A prefix without a relative path is skipped during extraction.
        build_tar_gz(&path, &[("hermes", b"1234"), ("hermes/ok", b"56")]);
        let open = || {
            let file = std::fs::File::open(&path).unwrap();
            tar::Archive::new(flate2::read::GzDecoder::new(file))
        };
        let limits = |max_entries, max_entry_bytes, max_total_bytes| BackupRestoreLimits {
            max_entries,
            max_entry_bytes,
            max_total_bytes,
        };
        for (budget, reason) in [
            (limits(1, 4, 6), "maximum entry count limit"),
            (limits(2, 3, 6), "maximum size limit"),
            (limits(2, 4, 5), "maximum total extracted size limit"),
        ] {
            for destinations in [None, Some((dest.as_path(), dest.as_path()))] {
                let err = read_backup_entries(&mut open(), budget, destinations).unwrap_err();
                assert!(err.to_string().contains(reason), "{err}");
                assert!(!dest.exists());
            }
        }
        let count = restore_backup_archive_with_limits(open(), &dest, &dest, limits(2, 4, 6));
        assert_eq!(count.unwrap(), (1, 0));
        assert_eq!(std::fs::read(dest.join("ok")).unwrap(), b"56");
    }

    #[test]
    fn restore_counts_the_effective_pax_size() {
        let sandbox = tempfile::tempdir().unwrap();
        let path = sandbox.path().join("pax.tar.gz");
        let file = std::fs::File::create(&path).unwrap();
        let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut tar = tar::Builder::new(enc);
        tar.append_pax_extensions([("size", b"5".as_slice())])
            .unwrap();
        let mut header = tar::Header::new_ustar();
        header.set_size(0);
        header.set_mode(0o600);
        tar.append_data(&mut header, "hermes/data", b"hello".as_slice())
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();

        let dest = sandbox.path().join("restore");
        for (max_entry_bytes, max_total_bytes, reason) in [
            (4, 5, "maximum size limit"),
            (5, 4, "maximum total extracted size limit"),
        ] {
            let file = std::fs::File::open(&path).unwrap();
            let archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
            let limits = BackupRestoreLimits {
                max_entries: 1,
                max_entry_bytes,
                max_total_bytes,
            };
            let err =
                restore_backup_archive_with_limits(archive, &dest, &dest, limits).unwrap_err();
            assert!(err.to_string().contains(reason), "{err}");
            assert!(!dest.exists());
        }
        let file = std::fs::File::open(path).unwrap();
        let archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        restore_backup_archive(archive, &dest, &dest).unwrap();
        assert_eq!(std::fs::read(dest.join("data")).unwrap(), b"hello");
    }

    #[test]
    #[cfg(unix)]
    fn non_seekable_backup_reports_the_rewind_and_leaves_the_destination_alone() {
        use std::os::fd::OwnedFd;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let (source, writer) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(writer);
        let file = std::fs::File::from(OwnedFd::from(source));
        let archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let err = restore_backup_archive(archive, &dest, &dest).unwrap_err();
        assert!(err.to_string().contains("Rewind backup:"), "{err}");
        assert!(!dest.exists());
    }

    #[test]
    fn rewriting_the_input_after_preflight_cannot_change_the_restore() {
        let dir = tempfile::tempdir().unwrap();
        let backup = dir.path().join("backup.tar.gz");
        let dest = dir.path().join("dest");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("existing"), b"keep").unwrap();
        build_tar_gz(&backup, &[("hermes/saved", b"original")]);
        let file = std::fs::File::open(&backup).unwrap();
        let archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let limits = BackupRestoreLimits {
            max_entries: 1,
            ..Default::default()
        };
        let checked = checked_backup(archive, limits).unwrap();
        build_tar_gz(
            &backup,
            &[("hermes/existing", b"changed"), ("hermes/late", b"late")],
        );
        let mut snapshot = tar::Archive::new(flate2::read::GzDecoder::new(checked));
        read_backup_entries(&mut snapshot, limits, Some((&dest, &dest))).unwrap();
        assert_eq!(std::fs::read(dest.join("existing")).unwrap(), b"keep");
        assert_eq!(std::fs::read(dest.join("saved")).unwrap(), b"original");
        assert!(!dest.join("late").exists());
    }

    #[test]
    fn restore_backup_archive_succeeds_within_limits() {
        let sandbox = tempfile::tempdir().unwrap();
        let archive_path = sandbox.path().join("ok.tar.gz");
        let hermes = sandbox.path().join("hermes");
        let home = sandbox.path().join("home");
        build_tar_gz(
            &archive_path,
            &[("hermes/one.txt", b"hello"), ("hermes/two.txt", b"world")],
        );
        let file = std::fs::File::open(&archive_path).unwrap();
        let archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let (restored, external) = restore_backup_archive_with_limits(
            archive,
            &hermes,
            &home,
            BackupRestoreLimits {
                max_entries: 10,
                max_entry_bytes: 16,
                max_total_bytes: 10,
            },
        )
        .unwrap();
        assert_eq!((restored, external), (2, 0));
        assert_eq!(std::fs::read(hermes.join("one.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(hermes.join("two.txt")).unwrap(), b"world");
    }
}
