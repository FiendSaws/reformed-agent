enum SemanticLoopOutcome {
    Ready(Box<LlmResponse>, Option<UsageStats>),
    EarlyReturn(Box<Result<AgentResult, AgentError>>),
}

enum LlmTurnOutcome {
    Response {
        response: LlmResponse,
        turn_governor_runtime: GovernorRuntimeState,
    },
    EarlyReturn(Result<AgentResult, AgentError>),
}

impl AgentLoop {
    async fn execute_llm_turn(&self, state: &mut RunLoopState, mode: &RunMode) -> LlmTurnOutcome {
        let (turn_runtime_route, active_model, turn_governor_runtime, llm_governor) =
            self.prepare_turn_route_and_governor(state);
        self.invoke_pre_llm_hook(state, &active_model);

        let mut llm_span = otel_genai::start_llm_span(
            state.total_turns,
            &active_model,
            &state.session_id,
            mode.is_streaming(),
        );
        let api_start = Instant::now();
        let (mut response, turn_usage_acc) = match self
            .run_llm_semantic_retry_loop(
                state,
                mode,
                turn_runtime_route.as_ref(),
                &active_model,
                llm_governor.max_tokens,
                api_start,
                &mut llm_span,
            )
            .await
        {
            SemanticLoopOutcome::Ready(r, u) => (*r, u),
            SemanticLoopOutcome::EarlyReturn(early) => return LlmTurnOutcome::EarlyReturn(*early),
        };

        let api_elapsed = api_start.elapsed().as_millis() as u64;
        self.record_llm_observability_and_post_hooks(
            state,
            turn_runtime_route.as_ref(),
            &mut response,
            turn_usage_acc,
            api_elapsed,
            llm_span,
        );
        if let Some(capped) = self.check_cost_guard(state, &response.message) {
            return LlmTurnOutcome::EarlyReturn(Ok(capped));
        }
        LlmTurnOutcome::Response {
            response,
            turn_governor_runtime,
        }
    }

    fn prepare_turn_route_and_governor(
        &self,
        state: &mut RunLoopState,
    ) -> (
        Option<TurnRuntimeRoute>,
        String,
        GovernorRuntimeState,
        TurnGovernor,
    ) {
        let turn_runtime_route = state
            .forced_runtime_route
            .clone()
            .or_else(|| self.resolve_smart_runtime_route(state.ctx.get_messages()));
        let active_model = turn_runtime_route
            .as_ref()
            .map(|r| r.model.clone())
            .unwrap_or_else(|| self.config.model.clone());
        let turn_governor_runtime = governor_runtime_state(
            &state.governor_llm_latency_window,
            &state.governor_tool_error_window,
            state.governor_consecutive_error_turns,
        );
        let llm_governor =
            governor_for_turn(&self.config, &state.ctx, 0, Some(&turn_governor_runtime));
        self.maybe_activate_reliability_guard(
            state,
            &active_model,
            turn_runtime_route.as_ref(),
            &turn_governor_runtime,
            &llm_governor,
        );
        self.record_turn_governor_snapshot(
            state,
            &active_model,
            &turn_governor_runtime,
            &llm_governor,
        );
        (
            turn_runtime_route,
            active_model,
            turn_governor_runtime,
            llm_governor,
        )
    }

    fn maybe_activate_reliability_guard(
        &self,
        state: &mut RunLoopState,
        active_model: &str,
        turn_runtime_route: Option<&TurnRuntimeRoute>,
        runtime: &GovernorRuntimeState,
        governor: &TurnGovernor,
    ) {
        let degraded = runtime.consecutive_error_turns >= 2
            || runtime
                .avg_llm_latency_ms
                .is_some_and(|v| v >= governor_latency_warn_ms());
        if state.forced_runtime_route.is_some()
            || !degraded
            || !(governor.error_degraded || governor.latency_degraded)
        {
            return;
        }
        if let Some(model) =
            self.resolve_reliability_degrade_model(active_model, turn_runtime_route)
        {
            state.forced_runtime_route = Some(self.turn_route_reliability_guard(model.clone()));
            self.emit_status(
                "lifecycle",
                &format!(
                    "Reliability guard switching route to `{}` after degradation.",
                    model
                ),
            );
            state.ctx.add_message(Message::system(format!(
                "Reliability guard: runtime degradation detected. Switching next turns to `{}`.",
                model
            )));
        }
    }

    fn record_turn_governor_snapshot(
        &self,
        state: &RunLoopState,
        active_model: &str,
        runtime: &GovernorRuntimeState,
        governor: &TurnGovernor,
    ) {
        tracing::debug!(
            turn = state.total_turns,
            model = active_model,
            governor_pressure = governor.pressure,
            governor_max_tokens = ?governor.max_tokens,
            governor_avg_latency_ms = ?runtime.avg_llm_latency_ms,
            governor_avg_tool_error_rate = runtime.avg_tool_error_rate,
            governor_consecutive_error_turns = runtime.consecutive_error_turns,
            "turn governor snapshot"
        );
        state.replay.record(
            "turn_start",
            serde_json::json!({
                "turn": state.total_turns,
                "model": active_model,
                "pressure": governor.pressure,
                "max_tokens": governor.max_tokens,
                "latency_degraded": governor.latency_degraded,
                "error_degraded": governor.error_degraded,
                "avg_llm_latency_ms": runtime.avg_llm_latency_ms,
                "avg_tool_error_rate": runtime.avg_tool_error_rate,
                "consecutive_error_turns": runtime.consecutive_error_turns,
            }),
        );
    }

    fn invoke_pre_llm_hook(&self, state: &mut RunLoopState, active_model: &str) {
        let hook_ctx = serde_json::json!({"turn": state.total_turns, "model": active_model});
        let pre_results = self.invoke_hook(HookType::PreLlmCall, &hook_ctx);
        self.inject_hook_context(&pre_results, &mut state.ctx);
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_llm_semantic_retry_loop(
        &self,
        state: &mut RunLoopState,
        mode: &RunMode,
        turn_runtime_route: Option<&TurnRuntimeRoute>,
        active_model: &str,
        max_tokens: Option<u32>,
        api_start: Instant,
        llm_span: &mut otel_genai::LlmSpanRecorder,
    ) -> SemanticLoopOutcome {
        let mut inner_empty = 0u32;
        let mut inner_thinking = 0u32;
        let mut inner_attempt = 0u32;
        let mut turn_usage_acc: Option<UsageStats> = None;
        loop {
            if self.interrupt.take_interrupt_graceful().is_some() {
                return SemanticLoopOutcome::EarlyReturn(Box::new(Ok(
                    state.graceful_interrupt(self)
                )));
            }
            self.deliver_pending_steer(&mut state.ctx, &mut state.steers);
            let params = LlmAttemptParams {
                turn_runtime_route,
                active_model,
                max_tokens,
                inner_attempt,
                api_start,
            };
            let r = match mode.call_llm_attempt(self, state, &params, llm_span).await {
                LlmAttemptOutcome::Response(r) => r,
                LlmAttemptOutcome::EarlyReturn(early) => {
                    return SemanticLoopOutcome::EarlyReturn(Box::new(early));
                }
            };
            inner_attempt = inner_attempt.saturating_add(1);
            self.accumulate_attempt_usage(state, &r, llm_span, &mut turn_usage_acc);
            if !self.should_retry_semantic_response(
                state,
                &r,
                mode.is_streaming(),
                &mut inner_thinking,
                &mut inner_empty,
            ) {
                return SemanticLoopOutcome::Ready(Box::new(r), turn_usage_acc);
            }
        }
    }

    fn accumulate_attempt_usage(
        &self,
        state: &mut RunLoopState,
        r: &LlmResponse,
        llm_span: &mut otel_genai::LlmSpanRecorder,
        turn_usage_acc: &mut Option<UsageStats>,
    ) {
        let cost = r
            .usage
            .as_ref()
            .and_then(|u| estimate_usage_cost_usd(u, r.model.as_str(), &self.config))
            .unwrap_or(0.0);
        state.session_cost_usd += cost;
        if let Some(ref u) = r.usage {
            llm_span.observe_usage(r.model.as_str(), u);
            *turn_usage_acc = Some(merge_usage(turn_usage_acc.take(), u));
        }
    }

    fn should_retry_semantic_response(
        &self,
        state: &mut RunLoopState,
        r: &LlmResponse,
        is_streaming: bool,
        inner_thinking: &mut u32,
        inner_empty: &mut u32,
    ) -> bool {
        let spent_usd = state.spent_before_run_usd + state.session_cost_usd;
        let has_tools = r
            .message
            .tool_calls
            .as_ref()
            .is_some_and(|tc| !tc.is_empty());
        if self
            .config
            .max_cost_usd
            .is_some_and(|limit| spent_usd >= limit)
            || has_tools
            || Self::assistant_visible_text(&r.message)
        {
            return false;
        }
        let has_reasoning = Self::assistant_has_reasoning(&r.message);
        if has_reasoning && *inner_thinking < self.config.thinking_prefill_max_retries {
            *inner_thinking += 1;
            self.emit_status(
                "lifecycle",
                &format!(
                    "Reasoning-only response — retrying ({}/{})",
                    *inner_thinking, self.config.thinking_prefill_max_retries
                ),
            );
            state.ctx.add_message(r.message.clone());
            return true;
        }
        if !has_reasoning
            && r.finish_reason.as_deref() != Some("stop")
            && *inner_empty < self.config.empty_content_max_retries
        {
            *inner_empty += 1;
            let suffix = if is_streaming { " (stream path)" } else { "" };
            tracing::warn!(
                "empty assistant response{suffix} — retrying ({}/{})",
                *inner_empty,
                self.config.empty_content_max_retries
            );
            self.emit_status(
                "lifecycle",
                &format!(
                    "Empty assistant response — retrying ({}/{})",
                    *inner_empty, self.config.empty_content_max_retries
                ),
            );
            return true;
        }
        false
    }

    fn record_llm_observability_and_post_hooks(
        &self,
        state: &mut RunLoopState,
        turn_runtime_route: Option<&TurnRuntimeRoute>,
        response: &mut LlmResponse,
        turn_usage_acc: Option<UsageStats>,
        api_elapsed: u64,
        llm_span: otel_genai::LlmSpanRecorder,
    ) {
        state.total_api_time_ms += api_elapsed;
        self.update_route_learning(
            turn_runtime_route,
            Some(response.model.as_str()),
            api_elapsed,
            true,
        );
        push_window_u64(
            &mut state.governor_llm_latency_window,
            api_elapsed,
            state.governor_window_limit,
        );
        let response_tool_call_count = response.message.tool_calls.as_ref().map_or(0, Vec::len);
        self.record_llm_span_and_replay(
            state,
            turn_runtime_route,
            response,
            api_elapsed,
            response_tool_call_count,
            llm_span,
        );
        self.apply_post_llm_hooks_and_usage(
            state,
            response,
            turn_usage_acc,
            api_elapsed,
            response_tool_call_count,
        );
    }

    fn record_llm_span_and_replay(
        &self,
        state: &RunLoopState,
        turn_runtime_route: Option<&TurnRuntimeRoute>,
        response: &LlmResponse,
        api_elapsed: u64,
        response_tool_call_count: usize,
        mut llm_span: otel_genai::LlmSpanRecorder,
    ) {
        llm_span.record_response(
            response.model.as_str(),
            api_elapsed,
            response.finish_reason.as_deref(),
            response_tool_call_count,
        );
        let finish_reason = response.finish_reason.as_deref().unwrap_or("");
        llm_span.span().in_scope(|| {
            tracing::info!(
                target: "hermes.langfuse",
                turn = state.total_turns,
                model = %response.model,
                api_time_ms = api_elapsed,
                tool_call_count = response_tool_call_count,
                finish_reason,
                "llm response"
            );
        });
        drop(llm_span);
        state.replay.record(
            "llm_response",
            serde_json::json!({
                "turn": state.total_turns,
                "model": response.model,
                "finish_reason": response.finish_reason,
                "api_time_ms": api_elapsed,
                "tool_call_count": response_tool_call_count,
                "has_visible_text": Self::assistant_visible_text(&response.message),
                "route_learning": self.route_learning_snapshot(
                    turn_runtime_route,
                    Some(response.model.as_str()),
                ),
            }),
        );
    }

    fn apply_post_llm_hooks_and_usage(
        &self,
        state: &mut RunLoopState,
        response: &mut LlmResponse,
        turn_usage_acc: Option<UsageStats>,
        api_elapsed: u64,
        response_tool_call_count: usize,
    ) {
        let post_ctx = serde_json::json!({
            "turn": state.total_turns,
            "api_time_ms": api_elapsed,
            "has_tool_calls": response_tool_call_count > 0,
        });
        let post_results = self.invoke_hook(HookType::PostLlmCall, &post_ctx);
        self.inject_hook_context(&post_results, &mut state.ctx);
        self.apply_hook_output_transforms(&post_results, &mut response.message.content);
        if let Some(ref usage) = turn_usage_acc {
            state.turn_meter.record_tokens(
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.cache_read_tokens,
            );
            state.accumulated_usage = Some(merge_usage(state.accumulated_usage.take(), usage));
        }
    }

    fn check_cost_guard(
        &self,
        state: &mut RunLoopState,
        reply_message: &Message,
    ) -> Option<AgentResult> {
        let limit = self.config.max_cost_usd?;
        let total_spent = state.spent_before_run_usd + state.session_cost_usd;
        if !state.cost_warned && total_spent >= limit * self.config.cost_guard_degrade_at_ratio {
            state.cost_warned = true;
            if state.forced_runtime_route.is_none() {
                if let Some(model) = self.resolve_cost_degrade_model() {
                    state.forced_runtime_route = Some(self.turn_route_cost_guard(model.clone()));
                    state.ctx.add_message(Message::system(format!(
                        "Cost guard: session spend is now ${:.4}/${:.4}. Switching to cheaper model `{}`.",
                        total_spent, limit, model
                    )));
                } else {
                    state.ctx.add_message(Message::system(format!(
                        "Cost guard warning: session spend is now ${:.4}/${:.4}.",
                        total_spent, limit
                    )));
                }
            }
        }
        if total_spent < limit {
            return None;
        }
        Self::keep_capped_reply(&mut state.ctx, reply_message);
        state.ctx.add_message(Message::system(format!(
            "Cost guard tripped: session spend ${:.4} exceeded max_cost_usd ${:.4}. Stopping loop.",
            total_spent, limit
        )));
        self.memory_on_session_end(state.ctx.get_messages());
        Some(AgentResult {
            messages: self.messages_for_persisted_result(
                &state.ctx,
                state.persist_user_idx,
                state.prefill_range.clone(),
            ),
            finished_naturally: false,
            total_turns: state.total_turns,
            tool_errors: std::mem::take(&mut state.tool_errors),
            usage: state.accumulated_usage.take(),
            interrupted: false,
            session_cost_usd: Some(total_spent - state.spent_before_run_usd),
            session_started_hooks_fired: state.session_started_hooks_fired,
            compressed_transcripts: state.ctx.take_compressed_transcripts(),
        })
    }
}
