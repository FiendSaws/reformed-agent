/// Typed execution mode for the unified agent loop driver.
///
/// Encapsulates streaming-only state (scrubber, housekeeping mute, turn-break
/// delimiters, and streaming-first LLM collection) without scattering streaming
/// conditionals through the core turn driver.
enum RunMode {
    Blocking,
    Streaming(StreamDriver),
}

struct StreamDriver {
    stream_mute: Arc<AtomicBool>,
    stream_needs_break: Arc<AtomicBool>,
    on_chunk: Box<dyn Fn(StreamChunk) + Send + Sync>,
}

enum LlmAttemptOutcome {
    Response(LlmResponse),
    EarlyReturn(Result<AgentResult, AgentError>),
}

impl StreamDriver {
    fn new(raw_emit: Box<dyn Fn(StreamChunk) + Send + Sync>) -> Self {
        let stream_mute = Arc::new(AtomicBool::new(false));
        let stream_needs_break = Arc::new(AtomicBool::new(false));
        let stream_scrubber = Arc::new(Mutex::new(StreamingContextScrubber::new()));
        let mute_for_emit = stream_mute.clone();
        let break_for_emit = stream_needs_break.clone();
        let scrubber_for_emit = stream_scrubber.clone();
        let on_chunk: Box<dyn Fn(StreamChunk) + Send + Sync> =
            Box::new(move |chunk: StreamChunk| {
                emit_scrubbed_stream_chunk(
                    chunk,
                    &raw_emit,
                    &mute_for_emit,
                    &break_for_emit,
                    &scrubber_for_emit,
                );
            });
        Self {
            stream_mute,
            stream_needs_break,
            on_chunk,
        }
    }

    fn emit_control(&self, extra: Value) {
        (self.on_chunk)(StreamChunk {
            delta: Some(hermes_core::StreamDelta {
                content: None,
                tool_calls: None,
                extra: Some(extra),
            }),
            finish_reason: None,
            usage: None,
        });
    }
}

fn emit_scrubbed_stream_chunk(
    chunk: StreamChunk,
    raw_emit: &(dyn Fn(StreamChunk) + Send + Sync),
    mute: &AtomicBool,
    needs_break: &AtomicBool,
    scrubber: &Mutex<StreamingContextScrubber>,
) {
    let StreamChunk {
        delta,
        finish_reason,
        usage,
    } = chunk;
    if let Some(delta_val) = delta {
        emit_delta_chunk(
            delta_val,
            finish_reason,
            usage,
            raw_emit,
            mute,
            needs_break,
            scrubber,
        );
        return;
    }
    let scrubbed_tail = scrubber.lock().unwrap_or_else(|e| e.into_inner()).flush();
    if !scrubbed_tail.is_empty() {
        raw_emit(StreamChunk {
            delta: Some(hermes_core::StreamDelta {
                content: Some(scrubbed_tail),
                tool_calls: None,
                extra: None,
            }),
            finish_reason: None,
            usage: None,
        });
    }
    raw_emit(StreamChunk {
        delta: None,
        finish_reason,
        usage,
    });
}

fn emit_delta_chunk(
    delta_val: hermes_core::StreamDelta,
    finish_reason: Option<String>,
    usage: Option<UsageStats>,
    raw_emit: &(dyn Fn(StreamChunk) + Send + Sync),
    mute: &AtomicBool,
    needs_break: &AtomicBool,
    scrubber: &Mutex<StreamingContextScrubber>,
) {
    let Some(content) = delta_val.content.clone() else {
        raw_emit(StreamChunk {
            delta: Some(delta_val),
            finish_reason,
            usage,
        });
        return;
    };
    if mute.load(Ordering::Acquire) {
        return;
    }
    let mut out = if needs_break.swap(false, Ordering::AcqRel) {
        format!("\n\n{}", content)
    } else {
        content
    };
    out = scrubber
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .feed(&out);
    if out.is_empty() {
        return;
    }
    raw_emit(StreamChunk {
        delta: Some(hermes_core::StreamDelta {
            content: Some(out),
            tool_calls: delta_val.tool_calls,
            extra: delta_val.extra,
        }),
        finish_reason,
        usage,
    });
}

struct LlmAttemptParams<'a> {
    turn_runtime_route: Option<&'a TurnRuntimeRoute>,
    active_model: &'a str,
    max_tokens: Option<u32>,
    inner_attempt: u32,
    api_start: Instant,
}

impl RunMode {
    fn replay_mode(&self) -> &'static str {
        match self {
            Self::Blocking => "run",
            Self::Streaming(_) => "stream",
        }
    }

    fn is_streaming(&self) -> bool {
        matches!(self, Self::Streaming(_))
    }

    fn unmute_if_muted(&self) {
        if let Self::Streaming(driver) = self {
            if driver.stream_mute.swap(false, Ordering::AcqRel) {
                driver.emit_control(serde_json::json!({
                    "control": "mute_post_response",
                    "enabled": false
                }));
            }
        }
    }

    fn update_housekeeping_mute(&self, tool_calls: &[ToolCall], assistant_msg: &Message) {
        let Self::Streaming(driver) = self else {
            return;
        };
        let all_housekeeping = tool_calls.iter().all(|tc| {
            matches!(
                tc.function.name.as_str(),
                "memory" | "todo" | "skill_manage" | "session_search"
            )
        });
        let should_mute =
            all_housekeeping && AgentLoop::assistant_visible_text_after_think_blocks(assistant_msg);
        if driver.stream_mute.swap(should_mute, Ordering::AcqRel) != should_mute {
            driver.emit_control(serde_json::json!({
                "control": "mute_post_response",
                "enabled": should_mute
            }));
        }
    }

    fn emit_turn_break(&self) {
        if let Self::Streaming(driver) = self {
            driver.stream_needs_break.store(true, Ordering::Release);
            driver.emit_control(serde_json::json!({"control": "stream_break"}));
        }
    }

    async fn call_llm_attempt(
        &self,
        agent: &AgentLoop,
        state: &mut RunLoopState,
        params: &LlmAttemptParams<'_>,
        llm_span: &mut otel_genai::LlmSpanRecorder,
    ) -> LlmAttemptOutcome {
        if let Self::Streaming(driver) = self {
            if params.inner_attempt == 0 {
                return call_streaming_attempt(agent, state, driver, params, llm_span).await;
            }
        }
        call_blocking_attempt(agent, state, params).await
    }
}

async fn call_streaming_attempt(
    agent: &AgentLoop,
    state: &mut RunLoopState,
    driver: &StreamDriver,
    params: &LlmAttemptParams<'_>,
    llm_span: &mut otel_genai::LlmSpanRecorder,
) -> LlmAttemptOutcome {
    match agent
        .collect_stream_llm_response(
            &state.ctx,
            &state.tool_schemas,
            params.turn_runtime_route,
            params.active_model,
            params.max_tokens,
            &*driver.on_chunk,
        )
        .await
    {
        Ok(StreamCollectOutcome::Complete(resp)) => LlmAttemptOutcome::Response(resp),
        Ok(StreamCollectOutcome::LifetimeExceeded(cap)) => {
            LlmAttemptOutcome::EarlyReturn(Err(AgentError::Timeout(format!(
                "Response still streaming after {}s. Raise agent.stream_max_lifetime or set it to 0 to disable the cap.",
                cap.as_secs_f64()
            ))))
        }
        Ok(StreamCollectOutcome::Interrupted(partial)) => {
            handle_stream_interrupt(agent, state, partial, llm_span)
        }
        Err(e @ AgentError::Config(_)) => LlmAttemptOutcome::EarlyReturn(Err(e)),
        Err(e) => {
            let api_elapsed = params.api_start.elapsed().as_millis() as u64;
            agent.update_route_learning(
                params.turn_runtime_route,
                Some(params.active_model),
                api_elapsed,
                false,
            );
            LlmAttemptOutcome::EarlyReturn(Err(e))
        }
    }
}

fn handle_stream_interrupt(
    agent: &AgentLoop,
    state: &mut RunLoopState,
    partial: LlmResponse,
    llm_span: &mut otel_genai::LlmSpanRecorder,
) -> LlmAttemptOutcome {
    if let Some(ref u) = partial.usage {
        llm_span.observe_usage(partial.model.as_str(), u);
        state.accumulated_usage = Some(merge_usage(state.accumulated_usage.clone(), u));
        if let Some(cost) = estimate_usage_cost_usd(u, partial.model.as_str(), &agent.config) {
            match agent.charge_session_budget(cost) {
                Ok(charged) => state.session_cost_usd += charged,
                Err(e) => return LlmAttemptOutcome::EarlyReturn(Err(e)),
            }
        }
    }
    state.ctx.add_message(partial.message);
    LlmAttemptOutcome::EarlyReturn(Ok(state.graceful_interrupt(agent)))
}

async fn call_blocking_attempt(
    agent: &AgentLoop,
    state: &mut RunLoopState,
    params: &LlmAttemptParams<'_>,
) -> LlmAttemptOutcome {
    match agent
        .call_llm_with_retry(
            &state.ctx,
            &state.tool_schemas,
            params.turn_runtime_route,
            params.max_tokens,
        )
        .await
    {
        Ok(r) => LlmAttemptOutcome::Response(r),
        Err(AgentError::Interrupted { .. }) => {
            LlmAttemptOutcome::EarlyReturn(Ok(state.graceful_interrupt(agent)))
        }
        Err(e) => {
            let api_elapsed = params.api_start.elapsed().as_millis() as u64;
            agent.update_route_learning(
                params.turn_runtime_route,
                Some(params.active_model),
                api_elapsed,
                false,
            );
            LlmAttemptOutcome::EarlyReturn(Err(e))
        }
    }
}
