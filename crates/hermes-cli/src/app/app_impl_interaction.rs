impl App {
    /// Run the interactive REPL loop.
    ///
    /// This is the main entry point for interactive mode. It delegates
    /// to the TUI subsystem for rendering and event handling.
    pub async fn run_interactive(&mut self) -> Result<(), AgentError> {
        // The actual TUI loop is in crate::tui::run()
        // This method exists so non-TUI callers can drive the loop manually.
        if self.running {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
        Ok(())
    }

    /// Handle a line of user input.
    ///
    /// If the input starts with `/` it is treated as a slash command.
    /// Otherwise it is sent as a user message to the agent.
    pub async fn handle_input(&mut self, input: &str) -> Result<(), AgentError> {
        self.handle_input_with_charge_key(input, None).await
    }

    pub(crate) async fn handle_input_with_charge_key(
        &mut self,
        input: &str,
        prepared_charge_key: Option<&str>,
    ) -> Result<(), AgentError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Ok(());
        }

        // Store in input history
        self.input_history.push(trimmed.to_string());
        self.history_index = self.input_history.len();

        if trimmed.starts_with('/') {
            if self.stream_handle.is_some() {
                self.push_ui_user(trimmed);
            }
            // Parse the slash command and its arguments
            let parts: Vec<&str> = trimmed.splitn(2, ' ').collect();
            let cmd = parts[0];
            let mut args: Vec<&str> = parts
                .get(1)
                .map(|s| s.split_whitespace().collect())
                .unwrap_or_default();
            let prepared_arg = prepared_charge_key.map(|key| format!("--idempotency-key={key}"));
            if cmd == "/billing" && args.first() == Some(&"charge") {
                args.extend(prepared_arg.as_deref());
            }

            let result = crate::commands::handle_slash_command(self, cmd, &args).await?;
            if result == crate::commands::CommandResult::Quit {
                self.running = false;
            } else if let Some(seed) = self.take_pending_agent_seed() {
                self.submit_user_message(&seed).await?;
            }
        } else {
            // Regular user message
            self.submit_user_message(trimmed).await?;
        }

        Ok(())
    }

    /// Handle a slash command string (without the leading `/`).
    pub async fn handle_command(&mut self, cmd: &str) -> Result<(), AgentError> {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return Ok(());
        }

        let parts: Vec<&str> = trimmed.splitn(2, ' ').collect();
        let slash_cmd = if parts[0].starts_with('/') {
            parts[0]
        } else {
            // Prepend / if not present
            return self.handle_input(&format!("/{}", trimmed)).await;
        };

        if self.stream_handle.is_some() {
            self.push_ui_user(trimmed);
        }

        let args: Vec<&str> = parts
            .get(1)
            .map(|s| s.split_whitespace().collect())
            .unwrap_or_default();

        let result = crate::commands::handle_slash_command(self, slash_cmd, &args).await?;
        if result == crate::commands::CommandResult::Quit {
            self.running = false;
        } else if let Some(seed) = self.take_pending_agent_seed() {
            self.submit_user_message(&seed).await?;
        }
        Ok(())
    }

    /// Create a new session, clearing all messages.
    pub fn new_session(&mut self) {
        let old_session_id = self.session_id.clone();
        let old_message_count = self.messages.len();
        let old_has_session_objective = self.session_objective.is_some();
        self.invoke_session_lifecycle_hook(HookType::OnSessionFinalize, &old_session_id);
        self.discard_session_if_empty(
            &old_session_id,
            old_message_count,
            old_has_session_objective,
        );
        self.session_id = Uuid::new_v4().to_string();
        self.notify_memory_session_switch(&self.session_id, &old_session_id, false);
        self.messages.clear();
        self.ui_messages.clear();
        self.last_usage = None;
        self.session_usage = None;
        self.session_cost_usd = 0.0;
        self.pending_image_hint = None;
        self.session_objective = None;
        self.input_history.clear();
        self.history_index = 0;
        self.ensure_session_stub_snapshot();
        self.invoke_session_lifecycle_hook(HookType::OnSessionReset, &self.session_id);
        self.rebuild_agent_for_active_session();
    }

    /// Reset the current session (clear messages but keep session ID).
    pub fn reset_session(&mut self) {
        let session_id = self.session_id.clone();
        if let Err(err) = SessionPersistence::new(&self.state_root).reset_session_spend(&session_id)
        {
            self.push_ui_message(hermes_core::Message::system(format!(
                "Session reset failed: {err}"
            )));
            return;
        }
        let continuation_notice = format_reset_continuation_notice(&self.state_root, &session_id);
        self.invoke_session_lifecycle_hook(HookType::OnSessionFinalize, &session_id);
        self.notify_memory_session_switch(&session_id, "", true);
        self.messages.clear();
        self.ui_messages.clear();
        self.last_usage = None;
        self.session_usage = None;
        self.session_cost_usd = 0.0;
        self.pending_image_hint = None;
        self.session_objective = None;
        self.input_history.clear();
        self.history_index = 0;
        if let Some(notice) = continuation_notice {
            self.push_ui_message(hermes_core::Message::system(notice));
        }
        self.invoke_session_lifecycle_hook(HookType::OnSessionReset, &session_id);
    }

    fn emit_ui_or_stdout(&mut self, text: impl Into<String>) {
        let text = text.into();
        if self.stream_handle.is_some() {
            self.push_ui_assistant(text);
        } else {
            println!("{text}");
        }
    }

    fn invoke_session_lifecycle_hook(&self, hook: HookType, session_id: &str) {
        let Some(plugin_manager) = self.agent.plugin_manager.as_ref() else {
            return;
        };
        let Some(plugin_manager) = lock_or_warn(plugin_manager, hook.as_str()) else {
            return;
        };
        let context = serde_json::json!({
            "session_id": session_id,
            "platform": "cli",
        });
        let _ = plugin_manager.invoke_hook(hook, &context);
    }

    fn notify_memory_session_end(&self, messages: &[hermes_core::Message]) {
        let Some(memory_manager) = self.agent.memory_manager.as_ref() else {
            return;
        };
        let Some(memory_manager) = lock_or_warn(
            memory_manager,
            "interrupted session finalize memory_manager",
        ) else {
            return;
        };
        let as_values = messages
            .iter()
            .filter_map(|message| serde_json::to_value(message).ok())
            .collect::<Vec<_>>();
        memory_manager.on_session_end(&as_values);
    }

    fn invoke_interrupted_session_end_hook(&self, reason: &str) {
        let Some(plugin_manager) = self.agent.plugin_manager.as_ref() else {
            return;
        };
        let Some(plugin_manager) = lock_or_warn(plugin_manager, HookType::OnSessionEnd.as_str())
        else {
            return;
        };
        let context = serde_json::json!({
            "session_id": self.session_id.as_str(),
            "completed": false,
            "interrupted": true,
            "model": self.current_model.as_str(),
            "platform": "tui",
            "reason": reason,
        });
        let _ = plugin_manager.invoke_hook(HookType::OnSessionEnd, &context);
    }

    /// Flush the best available TUI transcript when the process exits before
    /// `AgentRunComplete` can publish the final agent result.
    pub fn finalize_interrupted_tui_session(
        &mut self,
        partial_assistant: Option<&str>,
        reason: &str,
    ) -> Result<(), AgentError> {
        if let Some(partial) = partial_assistant
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            let duplicate_tail = self
                .messages
                .last()
                .and_then(|message| message.content.as_deref())
                .is_some_and(|content| content.trim() == partial);
            if !duplicate_tail {
                self.messages.push(hermes_core::Message::assistant(partial));
            }
        }

        if self.messages.is_empty() && self.session_objective.is_none() {
            return Ok(());
        }

        self.persist_session_snapshot(None)?;
        self.notify_memory_session_end(&self.messages);
        self.invoke_interrupted_session_end_hook(reason);
        Ok(())
    }

    fn notify_memory_session_switch(
        &self,
        new_session_id: &str,
        parent_session_id: &str,
        reset: bool,
    ) {
        let Some(memory_manager) = self.agent.memory_manager.as_ref() else {
            return;
        };
        let Some(memory_manager) = lock_or_warn(memory_manager, "session switch memory_manager")
        else {
            return;
        };
        memory_manager.on_session_switch(new_session_id, parent_session_id, reset);
    }

    /// Set or clear a durable session objective.
    ///
    /// The objective is represented as a synthetic system message so it is
    /// applied consistently on every turn without requiring user re-entry.
    pub fn set_session_objective(&mut self, objective: Option<String>) {
        self.messages.retain(|m| {
            if m.role != hermes_core::MessageRole::System {
                return true;
            }
            !m.content
                .as_deref()
                .unwrap_or_default()
                .starts_with(Self::SESSION_OBJECTIVE_PREFIX)
        });

        self.session_objective = objective
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        if let Some(obj) = &self.session_objective {
            let system =
                hermes_core::Message::system(format!("{}{}", Self::SESSION_OBJECTIVE_PREFIX, obj));
            self.messages.insert(0, system);
        }
        self.prune_ui_after_current_messages();
    }

    /// Retry the last user message by re-sending it to the agent.
    ///
    /// Finds the last user message in history, removes all messages after it
    /// (including the assistant response), and re-runs the agent.
    pub async fn retry_last(&mut self) -> Result<(), AgentError> {
        // Find the last user message
        let last_user_idx = self
            .messages
            .iter()
            .rposition(|m| m.role == hermes_core::MessageRole::User);

        if let Some(idx) = last_user_idx {
            let last_user_msg = self.messages[idx].clone();
            // Truncate messages to just before the last user message
            self.messages.truncate(idx);
            // Re-add the user message
            self.messages.push(last_user_msg);
            // Re-run the agent
            self.run_agent().await?;
            self.prune_ui_after_current_messages();
        }

        Ok(())
    }

    /// Undo one or more user turns, returning the text staged for editing.
    pub fn undo_last(&mut self) -> Option<String> {
        self.undo_last_n(1)
    }

    pub fn undo_last_n(&mut self, user_turns: usize) -> Option<String> {
        let user_indices: Vec<usize> = self
            .messages
            .iter()
            .enumerate()
            .filter_map(|(idx, msg)| (msg.role == hermes_core::MessageRole::User).then_some(idx))
            .collect();
        if user_indices.is_empty() {
            return None;
        }
        let count = user_turns.max(1);
        let target_pos = user_indices.len().saturating_sub(count);
        let target_idx = user_indices[target_pos];
        let prefill = self.messages[target_idx]
            .content
            .as_deref()
            .unwrap_or_default()
            .to_string();

        match SessionPersistence::new(&self.state_root)
            .rewind_active_user_turns(&self.session_id, count)
        {
            Ok(Some(outcome)) => tracing::debug!(
                "Soft-rewound session {} at message {} (inactive={}, active={})",
                self.session_id,
                outcome.target_message_id,
                outcome.inactive_count,
                outcome.active_message_count
            ),
            Ok(None) => tracing::debug!(
                "No persisted session row available for undo in session {}",
                self.session_id
            ),
            Err(err) => tracing::debug!("Failed to soft-rewind persisted session: {}", err),
        }

        self.messages.truncate(target_idx);
        self.prune_ui_after_current_messages();
        if prefill.trim().is_empty() {
            self.pending_input_prefill = None;
        } else {
            self.pending_input_prefill = Some(prefill.clone());
        }
        Some(prefill)
    }

    /// Switch the active model, rebuilding the provider and agent loop.
    pub fn switch_model(&mut self, provider_model: &str) {
        if let Err(err) = self.try_switch_model(provider_model) {
            tracing::warn!(
                model = provider_model,
                error = %err,
                "Model switch failed; keeping previous model"
            );
        }
    }
}

impl App {
    /// Switch the active model transactionally.
    ///
    /// The new provider/agent is built before mutating `current_model`, runtime
    /// env, or session persistence so a failed rebuild is a no-op for the
    /// current conversation.
    pub fn try_switch_model(&mut self, provider_model: &str) -> Result<(), AgentError> {
        let next_model = provider_model.trim();
        if next_model.is_empty() {
            return Err(AgentError::Config("model cannot be empty".to_string()));
        }
        if let Some(preset) = Self::moa_preset_name_for_model(next_model) {
            let Some(next_model) = Self::moa_virtual_model_name(next_model) else {
                return Err(AgentError::Config(format!(
                    "unsupported MoA preset '{preset}'; supported presets: {MOA_DEFAULT_PRESET}"
                )));
            };
            self.current_model = next_model;
            sync_runtime_model_env(&self.config, &self.current_model);
            self.persist_session_model_switch("virtual MoA model switch");
            tracing::info!(
                "Switched model to virtual MoA preset: {}",
                self.current_model
            );
            return Ok(());
        }

        let next_agent = self.build_agent_for_model(next_model)?;
        self.current_model = next_model.to_string();
        sync_runtime_model_env(&self.config, &self.current_model);
        self.agent = next_agent;
        self.persist_session_model_switch("model switch");

        tracing::info!("Switched model to: {}", provider_model);
        Ok(())
    }

    fn persist_session_model_switch(&self, label: &str) {
        match SessionPersistence::new(&self.state_root)
            .update_session_model(&self.session_id, &self.current_model)
        {
            Ok(true) => tracing::debug!(
                "Persisted {label} for session {} to {}",
                self.session_id,
                self.current_model
            ),
            Ok(false) => {}
            Err(err) => tracing::debug!("Failed to persist {label} to session DB: {err}"),
        }
    }

    #[cfg(test)]
    pub(crate) fn force_model_rebuild_failure_for_test(&mut self, provider_model: &str) {
        self.fail_model_rebuild_for = Some(provider_model.to_string());
    }

    /// Warn before a user-initiated model switch if the current transcript is
    /// likely to trigger preflight compression under the new context window.
    pub fn model_switch_preflight_warning(&self, provider_model: &str) -> Option<String> {
        let values = self
            .messages
            .iter()
            .filter_map(|message| serde_json::to_value(message).ok())
            .collect::<Vec<_>>();
        let estimate = estimate_messages_tokens_rough(&values);
        build_model_switch_preflight_warning(Some(&self.current_model), provider_model, estimate)
    }

    /// Continue `session_id`: the agent and its sub-agent orchestrator are
    /// rebuilt for it, so they read and write that session's records.
    pub fn resume_session_id(&mut self, session_id: String) {
        self.session_id = session_id;
        if self.config.agent.max_session_cost_usd.is_some() {
            match SessionPersistence::new(&self.state_root).session_spend_usd(&self.session_id) {
                Ok(spent) => self.session_cost_usd = spent,
                Err(err) => self.push_ui_message(hermes_core::Message::system(format!(
                    "Cannot read session spend: {err}"
                ))),
            }
        }
        self.rebuild_agent_for_active_session();
    }

    fn rebuild_agent_for_active_session(&mut self) {
        match self.build_agent_for_model(&self.current_model) {
            Ok(agent) => {
                self.agent = agent;
            }
            Err(err) => {
                tracing::warn!(
                    model = %self.current_model,
                    error = %err,
                    "Agent rebuild failed; keeping previous agent"
                );
            }
        }
    }

    fn build_agent_for_model(&self, provider_model: &str) -> Result<Arc<AgentLoop>, AgentError> {
        self.build_agent_for_model_with_schemas(provider_model, &self.tool_schemas)
    }

    fn build_agent_for_model_with_schemas(
        &self,
        provider_model: &str,
        tool_schemas: &[ToolSchema],
    ) -> Result<Arc<AgentLoop>, AgentError> {
        #[cfg(test)]
        if self
            .fail_model_rebuild_for
            .as_deref()
            .is_some_and(|model| model == provider_model)
        {
            return Err(AgentError::Config(format!(
                "test forced rebuild failure for {provider_model}"
            )));
        }

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let provider = build_provider(&self.config, provider_model);
            let mut agent_config = build_agent_config(&self.config, provider_model);
            agent_config.session_id = Some(self.session_id.clone());
            let agent_tool_registry =
                Arc::new(bridge_offered_tools(&self.tool_registry, tool_schemas));

            let agent_inner = hermes_agent::attach_discovered_memory(AgentLoop::new(
                agent_config,
                agent_tool_registry,
                provider,
            ))
            .with_session_budget_root(self.state_root.clone())
            .with_callbacks(Self::stream_callbacks(self.stream_handle_shared.clone()));
            let orchestrator = Arc::new(SubAgentOrchestrator::from_parent(
                &agent_inner,
                self.state_root.clone(),
            ));
            Arc::new(agent_inner.with_sub_agent_orchestrator(orchestrator))
        }));

        Self::finish_model_switch_rebuild(result, provider_model)
    }

    fn finish_model_switch_rebuild(
        result: std::thread::Result<Arc<AgentLoop>>,
        provider_model: &str,
    ) -> Result<Arc<AgentLoop>, AgentError> {
        result.map_err(|_| {
            AgentError::Config(format!(
                "model switch rebuild panicked for {provider_model}"
            ))
        })
    }

    fn narrow_agent_to_intersection(&mut self, next_schemas: &[ToolSchema]) {
        let next_names: BTreeSet<&str> = next_schemas.iter().map(|s| s.name.as_str()).collect();
        self.tool_schemas.retain(|schema| {
            next_names.contains(schema.name.as_str())
                && self.agent.tool_registry.get(&schema.name).is_some()
        });
        let mut narrowed_registry = (*self.agent.tool_registry).clone();
        narrowed_registry.retain_offered(&self.tool_schemas);
        let narrowed_registry = Arc::new(narrowed_registry);
        let prev_agent = self.agent.clone();
        let state_root = self.state_root.clone();
        let rebuilt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let loop_base = prev_agent.clone_with_tool_registry(narrowed_registry);
            let orchestrator = Arc::new(SubAgentOrchestrator::from_parent(&loop_base, state_root));
            Arc::new(loop_base.with_sub_agent_orchestrator(orchestrator))
        }));
        self.apply_narrowed_agent_rebuild(rebuilt);
    }

    fn apply_narrowed_agent_rebuild(&mut self, rebuilt: std::thread::Result<Arc<AgentLoop>>) {
        match rebuilt {
            Ok(agent) => self.agent = agent,
            Err(_) => {
                self.tool_schemas.clear();
                self.agent = Arc::new(
                    self.agent
                        .clone_with_tool_registry(Arc::new(AgentToolRegistry::new())),
                );
            }
        }
    }

    pub fn refresh_agent_tool_snapshot(&mut self) -> AgentToolSnapshotRefresh {
        let before = sorted_tool_schema_names(&self.tool_schemas);
        let next_schemas = hermes_tool_planning::resolve_platform_tool_schemas(
            &self.config,
            "cli",
            &self.tool_registry,
        );
        let rebuild_error =
            match self.build_agent_for_model_with_schemas(&self.current_model, &next_schemas) {
                Ok(agent) => {
                    self.tool_schemas = next_schemas;
                    self.agent = agent;
                    self.tool_snapshot_sync_error = None;
                    None
                }
                Err(err) => {
                    let message = format!("agent tool snapshot rebuild failed: {err}");
                    tracing::warn!(
                        model = %self.current_model,
                        error = %message,
                        "Agent rebuild failed during tool snapshot refresh; failing closed"
                    );
                    self.narrow_agent_to_intersection(&next_schemas);
                    self.tool_snapshot_sync_error = Some(message.clone());
                    Some(message)
                }
            };
        let after = sorted_tool_schema_names(&self.tool_schemas);
        let before_set: BTreeSet<_> = before.iter().cloned().collect();
        let after_set: BTreeSet<_> = after.iter().cloned().collect();

        AgentToolSnapshotRefresh {
            before_count: before.len(),
            after_count: after.len(),
            added: after_set.difference(&before_set).cloned().collect(),
            removed: before_set.difference(&after_set).cloned().collect(),
            rebuild_error,
        }
    }

    /// Switch the active personality.
    pub fn switch_personality(&mut self, name: &str) {
        self.current_personality = Some(name.to_string());
        tracing::info!("Switched personality to: {}", name);
    }

    /// Return the normalized runtime provider for the active model.
    pub fn current_runtime_provider(&self) -> String {
        let (provider_name, _) = resolve_provider_and_model(&self.config, &self.current_model);
        normalize_runtime_provider_name(provider_name.as_str())
    }

    /// Refresh and verify runtime credentials for the active provider.
    ///
    /// This is the command-surface lifecycle helper used by `/auth`.
    pub async fn verify_runtime_auth(&mut self, force_refresh: bool) -> Result<String, AgentError> {
        let provider = self.current_runtime_provider();
        let before_present = provider_api_key_from_env(&provider).is_some();
        self.refresh_runtime_provider_credentials_if_needed(force_refresh)
            .await;
        let after = provider_api_key_from_env(&provider);
        let after_present = after.is_some();
        let status = if let Some(key) = after {
            format!(
                "present (masked={} chars)",
                key.chars().count().max(1).saturating_sub(8).max(1)
            )
        } else {
            "missing".to_string()
        };
        let refresh_mode = if force_refresh { "forced" } else { "passive" };
        let changed = if before_present == after_present {
            "unchanged"
        } else {
            "updated"
        };
        Ok(format!(
            "Auth verify\nprovider: {}\nmode: {}\ncredential: {}\nstate: {}\nmodel: {}",
            provider, refresh_mode, status, changed, self.current_model
        ))
    }

    async fn run_messages_with_current_agent(
        &mut self,
        messages: Vec<hermes_core::Message>,
        stream_enabled: bool,
    ) -> Result<hermes_core::AgentResult, AgentError> {
        self.run_messages_with_current_agent_tools(messages, stream_enabled, true)
            .await
    }

    pub(crate) fn check_tool_snapshot_sync(&self, include_tools: bool) -> Result<(), AgentError> {
        if let Some(err) = &self.tool_snapshot_sync_error {
            return Err(AgentError::Config(err.clone()));
        }
        if include_tools
            && self
                .tool_schemas
                .iter()
                .any(|schema| self.agent.tool_registry.get(&schema.name).is_none())
        {
            return Err(AgentError::Config(
                "agent tool snapshot is out of sync with active tool schemas".to_string(),
            ));
        }
        Ok(())
    }

    pub(crate) async fn run_messages_with_current_agent_tools(
        &mut self,
        messages: Vec<hermes_core::Message>,
        stream_enabled: bool,
        include_tools: bool,
    ) -> Result<hermes_core::AgentResult, AgentError> {
        self.check_tool_snapshot_sync(include_tools)?;
        self.agent.set_session_spent_usd(self.session_cost_usd);
        let result = self
            .run_messages_on_agent(messages, stream_enabled, include_tools)
            .await;
        // Counted here, not when a result is applied: objective continuations
        // and quorum voters never apply theirs.
        if let Ok(result) = &result {
            self.count_run_cost(result);
        }
        result
    }

    async fn run_messages_on_agent(
        &self,
        messages: Vec<hermes_core::Message>,
        stream_enabled: bool,
        include_tools: bool,
    ) -> Result<hermes_core::AgentResult, AgentError> {
        // `None` would offer every tool the agent holds.
        let tool_schemas = Some(if include_tools {
            self.tool_schemas.clone()
        } else {
            Vec::new()
        });
        if stream_enabled && self.config.streaming.enabled {
            let stream_handle = self.stream_handle.clone();
            let stream_cb: Option<Box<dyn Fn(hermes_core::StreamChunk) + Send + Sync>> =
                stream_handle.map(|h| {
                    Box::new(move |chunk: hermes_core::StreamChunk| {
                        h.send_chunk(chunk);
                    }) as Box<dyn Fn(hermes_core::StreamChunk) + Send + Sync>
                });
            self.agent
                .run_stream(messages, tool_schemas, stream_cb)
                .await
        } else {
            self.agent.run(messages, tool_schemas).await
        }
    }
}

include!("app_impl_interaction/quorum_fanout.rs");

impl App {
    /// Run the agent on the current message history.
    ///
    /// Sends all messages to the agent loop and appends the result.
    /// Checks the interrupt controller before running and clears it after.
    async fn run_agent(&mut self) -> Result<(), AgentError> {
        let run_started_at = Instant::now();
        self.maybe_autopin_contextlattice_topic_from_objective();
        Self::emit_phase_event(
            &self.stream_handle_shared,
            "preflight",
            "runtime preflight + credential hydration",
            5,
        );
        self.emit_contextlattice_connectivity_status().await;
        let provider = self.current_runtime_provider();
        let force_refresh = Self::should_force_preflight_auth_refresh(provider.as_str());
        self.refresh_runtime_provider_credentials_if_needed(force_refresh)
            .await;
        if force_refresh {
            Self::emit_lifecycle_event(
                &self.stream_handle_shared,
                format!("preflight auth refresh forced for provider {}", provider),
            );
        }
        if let Some(policy) = self.quorum_mode_armed_for_turn() {
            self.quorum_armed_once = false;
            self.clear_quorum_system_hints_inplace();
            self.interrupt_controller.clear_interrupt();
            match self.run_quorum_fanout_turn(run_started_at, policy).await {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(err) => return Err(err),
            }
        }
        Self::emit_phase_event(
            &self.stream_handle_shared,
            "dispatch",
            "dispatching model request",
            15,
        );
        self.interrupt_controller.clear_interrupt();
        let mut remediation_attempted = false;
        let mut auth_refresh_attempts = 0usize;
        let auth_refresh_retry_limit = Self::auth_refresh_retry_limit();
        let mut transient_retry_attempts = 0usize;
        let transient_retry_limit = Self::transient_retry_limit();
        let mut objective_continuation_attempts = 0usize;
        let objective_continuation_limit = Self::objective_continuation_retry_limit();
        loop {
            Self::emit_lifecycle_event(
                &self.stream_handle_shared,
                format!(
                    "dispatching request to {} (messages={})",
                    self.current_model,
                    self.messages.len()
                ),
            );
            Self::emit_phase_event(
                &self.stream_handle_shared,
                "inference",
                "model inference + tool execution",
                35,
            );
            let baseline_len = self.messages.len();
            let (messages, reformulated) = self.build_inference_messages();
            if reformulated {
                Self::emit_lifecycle_event(
                    &self.stream_handle_shared,
                    "runtime prompt reformulation injected (anti-scheming + context + tool routing + contradiction self-check)",
                );
            }
            let result = self.run_messages_with_current_agent(messages, true).await;

            match result {
                Ok(result) => {
                    let total_turns = result.total_turns;
                    let interrupted = result.interrupted;
                    let finished_naturally = result.finished_naturally;
                    if objective_continuation_attempts < objective_continuation_limit {
                        if let Some(reason) = self
                            .should_force_objective_continuation(&result, baseline_len)
                            .await
                        {
                            let compressed = result.compressed_transcripts;
                            self.messages = result.messages;
                            // Save the turns this run compressed before the
                            // continuation replaces its result.
                            self.autosave_compressed_continuation_snapshot(&compressed);
                            self.messages.push(hermes_core::Message::system(
                                Self::objective_continuation_system_prompt(&reason),
                            ));
                            self.prune_ui_after_current_messages();
                            objective_continuation_attempts += 1;
                            Self::emit_lifecycle_event(
                                &self.stream_handle_shared,
                                format!(
                                    "objective continuation enforcer triggered ({}/{}): {}",
                                    objective_continuation_attempts,
                                    objective_continuation_limit,
                                    reason
                                ),
                            );
                            Self::emit_phase_event(
                                &self.stream_handle_shared,
                                "objective",
                                "auto-continuing objective loop for concrete execution",
                                50,
                            );
                            continue;
                        }
                    }
                    if let Err(err) = self.apply_agent_result_and_persist(result) {
                        tracing::warn!("session autosave skipped: {}", err);
                    }
                    Self::emit_lifecycle_event(
                        &self.stream_handle_shared,
                        format!(
                            "run finished in {:.2}s (total_turns={})",
                            run_started_at.elapsed().as_secs_f64(),
                            total_turns
                        ),
                    );
                    Self::emit_phase_event(
                        &self.stream_handle_shared,
                        "finalize",
                        "transcript finalization + persistence",
                        100,
                    );
                    if let Some(handle) = &self.stream_handle {
                        handle.send_done();
                    }
                    if interrupted {
                        tracing::info!("Agent loop returned interrupted=true (graceful stop)");
                        self.emit_ui_or_stdout("[Agent execution interrupted]");
                    } else if !finished_naturally {
                        tracing::warn!(
                            "Agent stopped after {} turns (did not finish naturally)",
                            total_turns
                        );
                        if let Some(note) = self.cost_guard_note().map(str::to_string) {
                            self.emit_ui_or_stdout(format!("[{note}]"));
                        }
                    }
                    break;
                }
                Err(e) if self.handle_agent_interrupted_error(run_started_at, &e) => break,
                Err(e) => {
                    Self::emit_lifecycle_event(
                        &self.stream_handle_shared,
                        format!(
                            "run error after {:.2}s: {}",
                            run_started_at.elapsed().as_secs_f64(),
                            e
                        ),
                    );
                    Self::emit_phase_event(
                        &self.stream_handle_shared,
                        "recovery",
                        "error handling + remediation",
                        60,
                    );
                    if Self::is_provider_auth_or_session_error(&e) {
                        if auth_refresh_attempts < auth_refresh_retry_limit {
                            if self.force_auth_refresh_after_error().await {
                                auth_refresh_attempts += 1;
                                Self::emit_lifecycle_event(
                                    &self.stream_handle_shared,
                                    format!(
                                        "auth refresh retry {}/{}",
                                        auth_refresh_attempts, auth_refresh_retry_limit
                                    ),
                                );
                                continue;
                            }
                        } else {
                            Self::emit_lifecycle_event(
                                &self.stream_handle_shared,
                                format!(
                                    "auth refresh retries exhausted ({})",
                                    auth_refresh_retry_limit
                                ),
                            );
                        }
                    }
                    if Self::is_transient_retryable_error(&e)
                        && transient_retry_attempts < transient_retry_limit
                    {
                        transient_retry_attempts += 1;
                        let backoff_ms = (transient_retry_attempts as u64)
                            .saturating_mul(1_000)
                            .max(800);
                        Self::emit_lifecycle_event(
                            &self.stream_handle_shared,
                            format!(
                                "transient runtime error retry {}/{} after {}ms: {}",
                                transient_retry_attempts, transient_retry_limit, backoff_ms, e
                            ),
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                        continue;
                    }
                    if !remediation_attempted {
                        if let Some((next_model, notice)) =
                            self.model_auto_remediation_target(&e).await
                        {
                            tracing::warn!(
                                "Model auto-remediation triggered: {} -> {}",
                                self.current_model,
                                next_model
                            );
                            self.emit_ui_or_stdout(notice);
                            Self::emit_lifecycle_event(
                                &self.stream_handle_shared,
                                format!("auto-remediation switching model to {}", next_model),
                            );
                            self.switch_model(&next_model);
                            remediation_attempted = true;
                            continue;
                        }
                    }
                    if let Some(handle) = &self.stream_handle {
                        handle.send_done();
                    }
                    return Err(e);
                }
            }
        }

        Ok(())
    }

    fn autosave_compressed_continuation_snapshot(&self, compressed: &[Vec<hermes_core::Message>]) {
        if !compressed.is_empty() {
            if let Err(err) = self.persist_compressed_session_snapshot(compressed) {
                tracing::warn!("session autosave skipped: {}", err);
            }
        }
    }

    fn handle_agent_interrupted_error(
        &mut self,
        run_started_at: Instant,
        err: &AgentError,
    ) -> bool {
        let AgentError::Interrupted { message } = err else {
            return false;
        };
        self.interrupt_controller.clear_interrupt();
        Self::emit_lifecycle_event(
            &self.stream_handle_shared,
            format!(
                "run interrupted after {:.2}s",
                run_started_at.elapsed().as_secs_f64()
            ),
        );
        if let Some(handle) = &self.stream_handle {
            handle.send_done();
        }
        if let Some(redirect) = message.as_deref() {
            tracing::info!("Agent interrupted with redirect: {}", redirect);
        } else {
            tracing::info!("Agent interrupted by user");
        }
        self.emit_ui_or_stdout("[Agent execution interrupted]");
        true
    }
}

fn lock_or_warn<'a, T>(
    mutex: &'a StdMutex<T>,
    label: &str,
) -> Option<std::sync::MutexGuard<'a, T>> {
    match mutex.lock() {
        Ok(guard) => Some(guard),
        Err(_) => {
            tracing::warn!(label, "Mutex lock poisoned");
            None
        }
    }
}

include!("app_impl_interaction/session_snapshots.rs");
include!("app_impl_interaction/model_remediation.rs");

impl App {
    /// Navigate backward in input history.
    pub fn history_prev(&mut self) -> Option<&str> {
        if self.history_index > 0 {
            self.history_index -= 1;
            self.input_history
                .get(self.history_index)
                .map(|s| s.as_str())
        } else {
            None
        }
    }

    /// Navigate forward in input history.
    pub fn history_next(&mut self) -> Option<&str> {
        if self.history_index < self.input_history.len() {
            self.history_index += 1;
            if self.history_index < self.input_history.len() {
                self.input_history
                    .get(self.history_index)
                    .map(|s| s.as_str())
            } else {
                None
            }
        } else {
            None
        }
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "app_impl_interaction_coverage_gen.rs"]
mod coverage_gen_app_app_impl_interaction;

fn format_reset_continuation_notice(
    state_root: &std::path::Path,
    session_id: &str,
) -> Option<String> {
    match hermes_agent::sub_agent_orchestrator::continuation::supersede_continuations_for_session_report(
        state_root,
        session_id,
        "Session reset requested by user.",
    ) {
        Ok(report) if !report.pending_locked_ids.is_empty() => Some(format!(
            "Session reset: {} background subagent(s) remain busy and pending cancellation: {}.",
            report.pending_locked_ids.len(),
            report.pending_locked_ids.join(", ")
        )),
        Ok(_) => None,
        Err(err) => Some(format!(
            "Session reset warning: could not cancel persisted subagents ({err})."
        )),
    }
}

/// Builds the gateway `/stop` callback that supersedes persisted subagent
/// continuations under `hermes_home` without coupling `hermes-gateway` to
/// `hermes-agent`.
pub fn build_gateway_stop_continuation_handler(
    hermes_home: std::path::PathBuf,
) -> hermes_gateway::SessionStopContinuationHandler {
    std::sync::Arc::new(move |session_ids: &[String]| {
        let mut pending = std::collections::BTreeSet::new();
        let mut had_error = false;
        for session_id in session_ids {
            match hermes_agent::sub_agent_orchestrator::continuation::supersede_continuations_for_session_report(
                &hermes_home,
                session_id,
                "User requested /stop for the active gateway task.",
            ) {
                Ok(report) => pending.extend(report.pending_locked_ids),
                Err(_) => had_error = true,
            }
        }
        hermes_gateway::StopContinuationOutcome {
            pending_locked_ids: pending.into_iter().collect(),
            had_error,
        }
    })
}

#[cfg(test)]
#[path = "app_impl_interaction_stop_cancel_tests.rs"]
mod stop_cancel_tests;
