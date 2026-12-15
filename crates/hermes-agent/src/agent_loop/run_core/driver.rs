impl AgentLoop {
    async fn run_unified(
        &self,
        messages: Vec<Message>,
        tools: Option<Vec<ToolSchema>>,
        mode: RunMode,
    ) -> Result<AgentResult, AgentError> {
        let mut state = self.init_run_state(messages, tools, &mode).await;
        let result = self.run_unified_loop(&mut state, &mode).await;
        mode.unmute_if_muted();
        result
    }

    async fn run_unified_loop(
        &self,
        state: &mut RunLoopState,
        mode: &RunMode,
    ) -> Result<AgentResult, AgentError> {
        loop {
            if let Some(early) = self.prepare_turn_or_stop(state, mode).await? {
                return Ok(early);
            }
            let (response, turn_governor_runtime) = match self.execute_llm_turn(state, mode).await {
                LlmTurnOutcome::Response {
                    response,
                    turn_governor_runtime,
                } => (response, turn_governor_runtime),
                LlmTurnOutcome::EarlyReturn(res) => return res,
            };
            if let Some(res) = self
                .dispatch_turn_response(state, mode, response, turn_governor_runtime)
                .await
            {
                return res;
            }
        }
    }

    async fn prepare_turn_or_stop(
        &self,
        state: &mut RunLoopState,
        mode: &RunMode,
    ) -> Result<Option<AgentResult>, AgentError> {
        if self.interrupt.take_interrupt_graceful().is_some() {
            return Ok(Some(state.graceful_interrupt(self)));
        }
        if let Some(result) = self.check_max_turns_reached(state).await? {
            return Ok(Some(result));
        }
        self.begin_next_turn(state, mode).await;
        Ok(None)
    }

    async fn dispatch_turn_response(
        &self,
        state: &mut RunLoopState,
        mode: &RunMode,
        response: LlmResponse,
        turn_governor_runtime: GovernorRuntimeState,
    ) -> Option<Result<AgentResult, AgentError>> {
        let history_includes_tool = state
            .ctx
            .get_messages()
            .iter()
            .any(|m| m.role == MessageRole::Tool);
        let (assistant_msg, parsed_tool_calls) = self.record_assistant_message(state, &response);
        if mode.is_streaming()
            && self.maybe_retry_truncated_tool_calls(state, &response, &assistant_msg)
        {
            return None;
        }
        state.truncated_tool_call_retries = 0;
        if let Some(ref cb) = self.callbacks.on_step_complete {
            cb(state.total_turns);
        }
        let assistant_idx = state.ctx.get_messages().len().saturating_sub(1);
        let tool_calls = Self::filter_named_tool_calls(
            state,
            parsed_tool_calls,
            assistant_idx,
            mode.is_streaming(),
        );
        if tool_calls.is_empty() {
            return self
                .handle_no_tool_calls_turn(state, mode, &assistant_msg, history_includes_tool)
                .await
                .map(Ok);
        }
        match self
            .execute_tool_turn(
                state,
                mode,
                &assistant_msg,
                assistant_idx,
                &response,
                &turn_governor_runtime,
                tool_calls,
            )
            .await
        {
            ToolStepOutcome::Continue => None,
            ToolStepOutcome::Return(res) => Some(res),
        }
    }

    fn record_assistant_message(
        &self,
        state: &mut RunLoopState,
        response: &LlmResponse,
    ) -> (Message, Vec<ToolCall>) {
        let (assistant_msg, parsed_tool_calls, parsed_textual) =
            Self::coerce_textual_tool_calls(response.message.clone());
        if parsed_textual {
            self.emit_status(
                "lifecycle",
                "Parsed textual tool-call markup from assistant output; executing parsed calls.",
            );
        }
        state.ctx.add_message(assistant_msg.clone());
        Self::record_last_content_with_tools(state, &assistant_msg);
        (assistant_msg, parsed_tool_calls)
    }

    async fn check_max_turns_reached(
        &self,
        state: &mut RunLoopState,
    ) -> Result<Option<AgentResult>, AgentError> {
        let Some(max_turns) = state.max_turns_limit else {
            return Ok(None);
        };
        if state.total_turns < max_turns {
            return Ok(None);
        }
        tracing::warn!(
            "Max turns ({}) exceeded, requesting final summary",
            max_turns
        );
        if let Some(msg) = self.handle_max_iterations(&mut state.ctx).await? {
            state.ctx.add_message(msg);
        }
        self.memory_on_session_end(state.ctx.get_messages());
        state.replay.record(
            "session_end",
            serde_json::json!({
                "reason": "max_turns",
                "total_turns": state.total_turns,
                "session_cost_usd": state.session_cost_usd,
            }),
        );
        Ok(Some(self.stopped_result(state)))
    }

    async fn begin_next_turn(&self, state: &mut RunLoopState, mode: &RunMode) {
        state.total_turns += 1;
        tracing::debug!("Agent turn {}", state.total_turns);
        self.refresh_oauth_store_tokens_if_needed().await;
        if self.config.skill_creation_nudge_interval > 0
            && self
                .tool_registry
                .names()
                .iter()
                .any(|n| n == "skill_manage")
        {
            if let Ok(mut c) = self.evolution_counters.lock() {
                c.iters_since_skill = c.iters_since_skill.saturating_add(1);
            }
        }
        let record_checkpoint = |state: &mut RunLoopState| {
            if self.config.checkpoint_interval_turns > 0
                && (state.total_turns - 1).is_multiple_of(self.config.checkpoint_interval_turns)
            {
                state.last_checkpoint_messages = Some(state.ctx.get_messages().to_vec());
                state.steers.checkpoint();
            }
        };
        if mode.is_streaming() {
            self.memory_on_turn_start(state.total_turns, "");
            record_checkpoint(state);
        } else {
            record_checkpoint(state);
            self.memory_on_turn_start(state.total_turns, "");
        }
        if self.config.memory_flush_interval > 0
            && state.total_turns > 0
            && state
                .total_turns
                .is_multiple_of(self.config.memory_flush_interval)
        {
            let msgs = state.ctx.get_messages();
            let (u, a) = extract_last_user_assistant(msgs);
            self.memory_sync(&u, &a, &state.session_id, msgs);
        }
    }

    fn record_last_content_with_tools(state: &mut RunLoopState, assistant_msg: &Message) {
        if assistant_msg
            .tool_calls
            .as_ref()
            .is_some_and(|v| !v.is_empty())
            && Self::assistant_visible_text_after_think_blocks(assistant_msg)
        {
            state.last_content_with_tools = assistant_msg
                .content
                .as_deref()
                .map(strip_think_blocks_for_ack)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
    }

    fn maybe_retry_truncated_tool_calls(
        &self,
        state: &mut RunLoopState,
        response: &LlmResponse,
        assistant_msg: &Message,
    ) -> bool {
        if response.finish_reason.as_deref() == Some("length")
            && assistant_msg
                .tool_calls
                .as_ref()
                .is_some_and(|c| !c.is_empty())
            && state.truncated_tool_call_retries < self.config.truncated_tool_call_max_retries
        {
            state.truncated_tool_call_retries = state.truncated_tool_call_retries.saturating_add(1);
            self.emit_status(
                "lifecycle",
                &format!(
                    "Truncated tool arguments — retrying ({}/{})",
                    state.truncated_tool_call_retries, self.config.truncated_tool_call_max_retries
                ),
            );
            let _ = state.ctx.get_messages_mut().pop();
            return true;
        }
        false
    }

    fn filter_named_tool_calls(
        state: &mut RunLoopState,
        parsed_tool_calls: Vec<ToolCall>,
        assistant_idx: usize,
        strip_unnamed: bool,
    ) -> Vec<ToolCall> {
        if !strip_unnamed {
            return parsed_tool_calls;
        }
        let calls: Vec<ToolCall> = parsed_tool_calls
            .into_iter()
            .filter(|tc| !tc.function.name.is_empty())
            .collect();
        if calls.is_empty() {
            if let Some(stored) = state.ctx.get_messages_mut().get_mut(assistant_idx) {
                stored.tool_calls = None;
            }
        }
        calls
    }
}
