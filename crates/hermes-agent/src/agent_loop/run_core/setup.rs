impl AgentLoop {
    async fn init_run_state(
        &self,
        mut messages: Vec<Message>,
        tools: Option<Vec<ToolSchema>>,
        mode: &RunMode,
    ) -> RunLoopState {
        let mut ctx = ContextManager::default_budget();
        let session_id = self.config.session_id.as_deref().unwrap_or("").to_string();
        self.sanitize_and_expand_input_messages(&mut messages).await;
        let task_hint = latest_user_text(&messages);
        let tool_schemas = self.tool_schemas_for_turn(tools);
        let finalizers_apply = !tool_schemas.is_empty();
        let (advertised_tool_names, advertised_tool_names_display) = {
            let (names, display) = advertised_tool_name_index(&tool_schemas);
            (names.into_iter().map(str::to_owned).collect(), display)
        };

        self.refresh_code_index().await;
        let session_started_hooks_fired =
            self.install_system_prompt_and_start_hooks(&mut ctx, &task_hint, &tool_schemas);
        let (prefill_range, prefill_end) = self.install_prefill_messages(&mut ctx);
        self.install_messages_and_hints(&mut ctx, messages, &tool_schemas, prefill_end);

        let steers = TurnSteers::new(ctx.get_messages());
        let persist_user_idx = self.resolve_persist_user_idx(&ctx);
        let review_memory_at_end = self.advance_memory_nudge_counter();
        self.apply_memory_prefetch_and_preflight(&mut ctx, &tool_schemas, &session_id);
        let (replay, max_turns_limit) = self.init_replay_session(&session_id, mode);

        RunLoopState::new(RunLoopInit {
            ctx,
            session_id,
            task_hint,
            tool_schemas,
            finalizers_apply,
            advertised_tool_names,
            advertised_tool_names_display,
            session_started_hooks_fired,
            prefill_range,
            steers,
            persist_user_idx,
            review_memory_at_end,
            replay,
            max_turns_limit,
            spent_before_run_usd: self.session_spent_usd(),
        })
    }

    async fn sanitize_and_expand_input_messages(&self, messages: &mut [Message]) {
        for msg in messages.iter_mut() {
            if let Some(ref mut c) = msg.content {
                *c = sanitize_surrogates(c).into_owned();
            }
        }
        strip_budget_warnings_from_messages(messages);
        self.expand_context_references(messages).await;
    }

    fn install_system_prompt_and_start_hooks(
        &self,
        ctx: &mut ContextManager,
        task_hint: &str,
        tool_schemas: &[ToolSchema],
    ) -> bool {
        let (system_content, restored_system) =
            self.resolve_initial_system_prompt(task_hint, tool_schemas);
        ctx.add_message(Message::system(&system_content));
        if restored_system {
            return false;
        }
        let hook_ctx = serde_json::json!({
            "session_id": self.config.session_id,
            "model": self.config.model,
        });
        let results = self.invoke_hook(HookType::OnSessionStart, &hook_ctx);
        self.inject_hook_context(&results, ctx);
        true
    }

    fn install_prefill_messages(
        &self,
        ctx: &mut ContextManager,
    ) -> (Option<std::ops::Range<usize>>, usize) {
        let prefill_start = ctx.get_messages().len();
        for msg in &self.config.prefill_messages {
            ctx.add_message(msg.clone());
        }
        let prefill_end = ctx.get_messages().len();
        let prefill_range = (prefill_end > prefill_start).then_some(prefill_start..prefill_end);
        if prefill_range.is_some() {
            ctx.protect_prefill(prefill_start..prefill_end);
        }
        (prefill_range, prefill_end)
    }

    fn install_messages_and_hints(
        &self,
        ctx: &mut ContextManager,
        messages: Vec<Message>,
        tool_schemas: &[ToolSchema],
        prefill_end: usize,
    ) {
        for msg in messages {
            ctx.add_message(msg);
        }
        self.hydrate_todo_store(ctx);
        let hints = [
            contextlattice_connect_system_hint(ctx.get_messages()),
            exploratory_problem_solving_system_hint(ctx.get_messages()),
            web_research_system_hint(ctx.get_messages(), tool_schemas),
            terminal_command_system_hint(tool_schemas).map(str::to_owned),
            self.google_workspace_system_hint(ctx.get_messages(), tool_schemas),
            objective_mode_system_hint(ctx.get_messages()),
            contextlattice_intelligence_system_hint(ctx.get_messages(), tool_schemas),
        ];
        for hint in hints.into_iter().flatten() {
            ctx.add_message(Message::system(hint));
        }
        self.add_recovered_sub_agent_results(ctx, tool_schemas, prefill_end);
    }

    fn resolve_persist_user_idx(&self, ctx: &ContextManager) -> Option<usize> {
        self.config.persist_user_message.as_ref()?;
        ctx.get_messages()
            .iter()
            .enumerate()
            .rfind(|(_, m)| m.role == MessageRole::User)
            .map(|(i, _)| i)
    }

    fn advance_memory_nudge_counter(&self) -> bool {
        if self.config.memory_nudge_interval == 0
            || !self.tool_registry.names().iter().any(|n| n == "memory")
        {
            return false;
        }
        if let Ok(mut c) = self.evolution_counters.lock() {
            c.turns_since_memory = c.turns_since_memory.saturating_add(1);
            if c.turns_since_memory >= self.config.memory_nudge_interval {
                c.turns_since_memory = 0;
                return true;
            }
        }
        false
    }

    fn apply_memory_prefetch_and_preflight(
        &self,
        ctx: &mut ContextManager,
        tool_schemas: &[ToolSchema],
        session_id: &str,
    ) {
        let first_user = latest_user_text(ctx.get_messages());
        let mem_ctx_raw = self.memory_prefetch(&first_user, session_id);
        if !mem_ctx_raw.is_empty() {
            ctx.add_message(Message::system(&mem_ctx_raw));
        }
        self.prune_tool_results_on_cold_cache(ctx, tool_schemas);
        if self.config.preflight_context_compress {
            self.preflight_context_compress_with_status(ctx);
        }
    }

    fn init_replay_session(
        &self,
        session_id: &str,
        mode: &RunMode,
    ) -> (ReplayRecorder, Option<u32>) {
        let replay = ReplayRecorder::for_session(&self.config, session_id);
        let max_turns_limit = effective_max_turns(self.config.max_turns, self.config.isolated);
        replay.record(
            "session_start",
            serde_json::json!({
                "session_id": session_id,
                "mode": mode.replay_mode(),
                "model": self.config.model,
                "max_turns": self.config.max_turns,
                "max_turns_effective": max_turns_limit,
                "max_turns_unlimited": max_turns_limit.is_none(),
            }),
        );
        (replay, max_turns_limit)
    }
}

fn latest_user_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find(|m| matches!(m.role, hermes_core::MessageRole::User))
        .and_then(|m| m.content.clone())
        .unwrap_or_default()
}
