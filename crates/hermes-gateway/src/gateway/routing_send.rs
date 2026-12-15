impl Gateway {
    /// Non-streaming message routing: invoke agent, send complete response.
    async fn route_non_streaming(&self, turn: TurnDeliveryContext<'_>) -> Result<(), GatewayError> {
        let TurnDeliveryContext {
            incoming,
            messages,
            session_key,
            browser,
            generation,
            fence,
        } = turn;
        self.emit_hook_event(
            "agent:start",
            serde_json::json!({
                "platform": incoming.platform,
                "chat_id": incoming.chat_id,
                "user_id": incoming.user_id,
                "session_id": session_key,
                "streaming": false
            }),
        )
        .await;
        let deferred_messages = Arc::new(StdMutex::new(Vec::new()));
        let deferred_release = Arc::new(AtomicBool::new(false));
        let mut runtime_context = self
            .build_runtime_context(incoming, session_key, browser, generation)
            .await;
        runtime_context.deferred_post_delivery_messages = Some(deferred_messages.clone());
        runtime_context.deferred_post_delivery_released = Some(deferred_release.clone());
        let pending_reply = self
            .reply_begin(incoming, session_key, fence.clone())
            .await?;
        let context_handler = self.message_handler_with_context.read().await.clone();
        let response_result = if let Some(handler) = context_handler {
            handler(messages, runtime_context).await
        } else {
            let handler = self.message_handler.read().await;
            let Some(handler) = handler.as_ref() else {
                self.reply_finish(pending_reply, fence.clone()).await;
                return Err(GatewayError::Platform(
                    "No message handler configured".into(),
                ));
            };
            let messages = self.inject_runtime_hints(session_key, messages).await;
            handler(messages).await
        };
        let response = match response_result {
            Ok(text) => text,
            Err(e) => {
                self.reply_finish(pending_reply, fence.clone()).await;
                self.emit_hook_event(
                    "agent:end",
                    serde_json::json!({
                        "platform": incoming.platform,
                        "chat_id": incoming.chat_id,
                        "user_id": incoming.user_id,
                        "session_id": session_key,
                        "streaming": false,
                        "success": false,
                        "error": e.to_string()
                    }),
                )
                .await;
                return Err(e);
            }
        };

        // Add assistant response to session
        if self
            .session_manager
            .update_turn_messages(session_key, generation, |messages| {
                messages.push(Message::assistant(&response));
            })
            .await
            .is_some()
        {
            self.bump_output_usage(session_key, response.chars().count())
                .await;
        }

        // Send response back to the platform
        self.reply_begin_send_fenced(pending_reply.as_ref(), &response, fence.clone())
            .await?;
        let reply_thread_id = Self::reply_thread_id(incoming);
        self.send_notify_message_threaded(
            &incoming.platform,
            &incoming.chat_id,
            &response,
            None,
            reply_thread_id,
        )
        .await?;
        self.reply_finish(pending_reply, fence).await;
        self.flush_post_delivery_messages(
            &incoming.platform,
            &incoming.chat_id,
            reply_thread_id,
            deferred_messages,
            deferred_release,
        )
        .await;
        self.emit_hook_event(
            "agent:end",
            serde_json::json!({
                "platform": incoming.platform,
                "chat_id": incoming.chat_id,
                "user_id": incoming.user_id,
                "session_id": session_key,
                "streaming": false,
                "success": true,
                "response_chars": response.chars().count()
            }),
        )
        .await;

        Ok(())
    }

    /// Streaming message routing: progressively edit messages as tokens arrive.
    async fn route_streaming(&self, turn: TurnDeliveryContext<'_>) -> Result<(), GatewayError> {
        let TurnDeliveryContext {
            incoming,
            messages,
            session_key,
            browser,
            generation,
            fence,
        } = turn;
        self.emit_hook_event(
            "agent:start",
            serde_json::json!({
                "platform": incoming.platform,
                "chat_id": incoming.chat_id,
                "user_id": incoming.user_id,
                "session_id": session_key,
                "streaming": true
            }),
        )
        .await;
        let deferred_messages = Arc::new(StdMutex::new(Vec::new()));
        let deferred_release = Arc::new(AtomicBool::new(false));
        let mut runtime_context = self
            .build_runtime_context(incoming, session_key, browser, generation)
            .await;
        runtime_context.deferred_post_delivery_messages = Some(deferred_messages.clone());
        runtime_context.deferred_post_delivery_released = Some(deferred_release.clone());
        let context_handler = self.streaming_handler_with_context.read().await.clone();
        let legacy_messages = self
            .inject_runtime_hints(session_key, messages.clone())
            .await;

        // Send an initial streaming anchor message. The anchor and the partial
        // stream sends below preview the reply; the final send is the reply.
        let reply_thread_id = Self::reply_thread_id(incoming).map(str::to_string);
        let pending_reply = self
            .reply_begin(incoming, session_key, fence.clone())
            .await?;
        if let Err(e) = self
            .send_message_with_options(
                &incoming.platform,
                &incoming.chat_id,
                "...",
                None,
                SendMessageOptions::non_conversational_threaded(reply_thread_id.as_deref()),
            )
            .await
        {
            self.reply_finish(pending_reply, fence.clone()).await;
            return Err(e);
        }

        let stream_handle = self
            .stream_manager
            .start_stream(&incoming.platform, &incoming.chat_id)
            .await;
        let stream_id = stream_handle.id;

        // Set up the chunk callback that updates the stream and edits the message
        let stream_manager = self.stream_manager.clone();
        let platform = incoming.platform.clone();
        let chat_id = incoming.chat_id.clone();
        let thread_id = reply_thread_id.clone();
        let gateway_adapters = self.adapters.read().await.clone();
        let sid = stream_id.clone();

        let on_chunk: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |chunk: String| {
            let sm = stream_manager.clone();
            let sid = sid.clone();
            let platform = platform.clone();
            let chat_id = chat_id.clone();
            let thread_id = thread_id.clone();
            let adapters = gateway_adapters.clone();

            tokio::spawn(async move {
                if sm.update_stream(&sid, &chunk).await != Some(true) {
                    return;
                }
                if let (Some(content), Some(adapter)) =
                    (sm.get_stream_content(&sid).await, adapters.get(&platform))
                {
                    let _ = adapter
                        .send_message_with_options(
                            &chat_id,
                            &content,
                            None,
                            SendMessageOptions::non_conversational_threaded(thread_id.as_deref()),
                        )
                        .await;
                }
            });
        });

        // Invoke the streaming handler
        let response_result = if let Some(handler) = context_handler {
            handler(messages, runtime_context, on_chunk).await
        } else {
            let handler = self.streaming_handler.read().await;
            match handler.as_ref() {
                Some(handler) => handler(legacy_messages, on_chunk).await,
                None => Err(GatewayError::Platform(
                    "No streaming handler configured".into(),
                )),
            }
        };
        self.stream_manager.finish_stream(&stream_id).await;
        let response = match response_result {
            Ok(text) => text,
            Err(e) => {
                self.reply_finish(pending_reply, fence.clone()).await;
                self.emit_hook_event(
                    "agent:end",
                    serde_json::json!({
                        "platform": incoming.platform,
                        "chat_id": incoming.chat_id,
                        "user_id": incoming.user_id,
                        "session_id": session_key,
                        "streaming": true,
                        "success": false,
                        "error": e.to_string()
                    }),
                )
                .await;
                return Err(e);
            }
        };

        // Add assistant response to session
        if self
            .session_manager
            .update_turn_messages(session_key, generation, |messages| {
                messages.push(Message::assistant(&response));
            })
            .await
            .is_some()
        {
            self.bump_output_usage(session_key, response.chars().count())
                .await;
        }
        if !response.trim().is_empty() {
            self.reply_begin_send_fenced(pending_reply.as_ref(), &response, fence.clone())
                .await?;
            self.send_notify_message_threaded(
                &incoming.platform,
                &incoming.chat_id,
                &response,
                None,
                reply_thread_id.as_deref(),
            )
            .await?;
        }
        self.reply_finish(pending_reply, fence).await;
        self.flush_post_delivery_messages(
            &incoming.platform,
            &incoming.chat_id,
            reply_thread_id.as_deref(),
            deferred_messages,
            deferred_release,
        )
        .await;
        self.emit_hook_event(
            "agent:end",
            serde_json::json!({
                "platform": incoming.platform,
                "chat_id": incoming.chat_id,
                "user_id": incoming.user_id,
                "session_id": session_key,
                "streaming": true,
                "success": true,
                "response_chars": response.chars().count()
            }),
        )
        .await;

        Ok(())
    }

    async fn inject_runtime_hints(
        &self,
        session_key: &str,
        messages: Vec<Message>,
    ) -> Vec<Message> {
        let default_model = self.default_model.read().await.clone();
        let (state, pending_system_notes) = {
            let mut states = self.runtime_state.write().await;
            let state = states.entry(session_key.to_string()).or_default();
            let pending = std::mem::take(&mut state.pending_system_notes);
            (state.clone(), pending)
        };

        let mut hints = Vec::new();
        if let Some(model) = state.model.or(default_model) {
            hints.push(format!("model={}", model));
        }
        if let Some(provider) = state.provider {
            hints.push(format!("provider={}", provider));
        }
        if let Some(profile) = state.profile {
            hints.push(format!("profile={}", profile));
        }
        if let Some(branch) = state.branch {
            hints.push(format!("branch={}", branch));
        }
        if let Some(service_tier) = state
            .service_tier
            .or_else(|| normalize_service_tier(self.config.service_tier.as_deref()))
        {
            hints.push(format!("service_tier={service_tier}"));
        }
        if hints.is_empty() && pending_system_notes.is_empty() {
            return messages;
        }

        let mut out = Vec::with_capacity(messages.len() + 1 + pending_system_notes.len());
        if !hints.is_empty() {
            out.push(Message::system(format!(
                "[gateway_runtime]\n{}",
                hints.join("\n")
            )));
        }
        for note in pending_system_notes {
            out.push(Message::system(note));
        }
        out.extend(messages);
        out
    }

    async fn build_runtime_context(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
        browser: Option<BrowserLease>,
        generation: &SessionGeneration,
    ) -> GatewayRuntimeContext {
        let default_model = self.default_model.read().await.clone();
        let state = self
            .runtime_state
            .read()
            .await
            .get(session_key)
            .cloned()
            .unwrap_or_default();
        let mcp_reload_generation = *self.mcp_reload_generation.read().await;

        GatewayRuntimeContext {
            session_key: session_key.to_string(),
            logical_session_id: self
                .session_manager
                .logical_session_id(session_key, generation)
                .await,
            browser,
            session_generation: Some(generation.clone()),
            platform: incoming.platform.clone(),
            chat_id: incoming.chat_id.clone(),
            thread_id: incoming.thread_id.clone(),
            user_id: incoming.user_id.clone(),
            model: state.model.or(default_model),
            provider: state.provider,
            profile: state.profile,
            branch: state.branch,
            personality: state.personality,
            home: state.home,
            service_tier: state
                .service_tier
                .or_else(|| normalize_service_tier(self.config.service_tier.as_deref())),
            tool_progress: state.tool_progress,
            verbose: state.verbose,
            yolo: self
                .session_manager
                .with_current_generation(session_key, Some(generation.clone()), || {
                    hermes_tools::approval::is_session_yolo_enabled(session_key)
                })
                .await
                .unwrap_or(false),
            reasoning: state.reasoning,
            mcp_reload_generation,
            busy_control: Some(BusyControlRegistration::new(
                session_key,
                self.busy_sessions.clone(),
            )),
            deferred_post_delivery_messages: None,
            deferred_post_delivery_released: None,
        }
    }
    fn reply_thread_id(incoming: &IncomingMessage) -> Option<&str> {
        incoming
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
    }

    /// Make a callback that defers notifications whilst the turn has a pending reply.
    pub fn post_delivery_notify_callback(
        self: &Arc<Self>,
        context: &GatewayRuntimeContext,
    ) -> Arc<dyn Fn(&str) + Send + Sync> {
        let queue = context.deferred_post_delivery_messages.clone();
        let released = context.deferred_post_delivery_released.clone();
        let platform = context.platform.clone();
        let chat_id = context.chat_id.clone();
        let thread_id = context.thread_id.clone();
        let gateway = self.clone();
        Arc::new(move |text| {
            if let (Some(queue), Some(released)) = (&queue, &released) {
                if let Ok(mut pending) = queue.lock() {
                    // Check before enqueueing under the same lock the reply drain takes.
                    if !released.load(Ordering::Acquire) {
                        pending.push(text.to_string());
                        return;
                    }
                }
            }
            let gateway = gateway.clone();
            let platform = platform.clone();
            let chat_id = chat_id.clone();
            let thread_id = thread_id.clone();
            let text = text.to_string();
            tokio::spawn(async move {
                let _ = gateway
                    .send_notify_message_threaded(
                        &platform,
                        &chat_id,
                        &text,
                        None,
                        thread_id.as_deref(),
                    )
                    .await;
            });
        })
    }

    async fn flush_post_delivery_messages(
        &self,
        platform: &str,
        chat_id: &str,
        thread_id: Option<&str>,
        pending: Arc<StdMutex<Vec<String>>>,
        released: Arc<AtomicBool>,
    ) {
        released.store(true, Ordering::Release);
        let queued = match pending.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(_) => Vec::new(),
        };
        for message in queued {
            if let Err(e) = self
                .send_message_threaded(platform, chat_id, &message, None, thread_id)
                .await
            {
                warn!(
                    platform = platform,
                    chat_id = chat_id,
                    error = %e,
                    "Failed to flush deferred post-delivery message"
                );
            }
        }
    }

    async fn bump_input_usage(&self, session_key: &str, chars: usize) {
        let mut usage = self.usage_stats.write().await;
        let stat = usage.entry(session_key.to_string()).or_default();
        stat.user_messages += 1;
        stat.input_chars += chars as u64;
        stat.last_updated_at = Some(Timestamp::now());
    }

    async fn bump_output_usage(&self, session_key: &str, chars: usize) {
        let mut usage = self.usage_stats.write().await;
        let stat = usage.entry(session_key.to_string()).or_default();
        stat.assistant_messages += 1;
        stat.output_chars += chars as u64;
        stat.last_updated_at = Some(Timestamp::now());
    }

    async fn build_usage_text(&self, session_key: &str) -> String {
        let usage = self.usage_stats.read().await;
        let stat = usage.get(session_key).cloned().unwrap_or_default();
        let approx_input_tokens = stat.input_chars / 4;
        let approx_output_tokens = stat.output_chars / 4;
        let mut text = format!(
            "📊 Usage\n- user messages: {}\n- assistant messages: {}\n- input chars: {} (~{} tokens)\n- output chars: {} (~{} tokens)",
            stat.user_messages,
            stat.assistant_messages,
            stat.input_chars,
            approx_input_tokens,
            stat.output_chars,
            approx_output_tokens
        );
        let nous_credits = hermes_core::credits::render_last_nous_credits_lines();
        if !nous_credits.is_empty() {
            text.push_str("\n\n");
            text.push_str(&nous_credits.join("\n"));
        }
        text
    }

    fn summarize_removed_messages(messages: &[Message]) -> Result<String, String> {
        let mut bullets = Vec::new();
        for msg in messages {
            let Some(raw) = msg.content.as_ref() else {
                continue;
            };
            let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
            if compact.is_empty() {
                continue;
            }
            let truncated = if compact.chars().count() > 180 {
                let mut head = compact.chars().take(177).collect::<String>();
                head.push_str("...");
                head
            } else {
                compact
            };
            bullets.push(format!("• {}: {}", role_label(msg.role), truncated));
            if bullets.len() >= 6 {
                break;
            }
        }

        if bullets.is_empty() {
            return Err("no textual content available to summarize".to_string());
        }

        let mut out =
            String::from("[CONTEXT COMPACTION] Earlier conversation was compacted. Key points:\n");
        out.push_str(&bullets.join("\n"));
        Ok(out)
    }

    async fn compress_context(
        &self,
        session_key: &str,
        generation: &SessionGeneration,
        max_messages: usize,
    ) -> Option<CompressionOutcome> {
        self.compress_context_with_before_replace(
            session_key,
            generation,
            max_messages,
            std::future::ready(()),
        )
        .await
    }

    async fn compress_context_with_before_replace(
        &self,
        session_key: &str,
        generation: &SessionGeneration,
        max_messages: usize,
        before_replace: impl std::future::Future<Output = ()>,
    ) -> Option<CompressionOutcome> {
        let current = self
            .session_manager
            .turn_messages(session_key, generation)
            .await?;
        if current.len() <= max_messages {
            return Some(CompressionOutcome::Unchanged);
        }

        let mut compressed = Vec::new();
        let mut head_count = 0usize;
        if current
            .first()
            .is_some_and(|first| first.role == MessageRole::System)
        {
            compressed.push(current[0].clone());
            head_count = 1;
        }
        let keep_tail = max_messages.saturating_sub(compressed.len());
        let mut tail: Vec<Message> = current.iter().rev().take(keep_tail).cloned().collect();
        tail.reverse();
        let tail_start = current.len().saturating_sub(keep_tail);
        let middle = &current[head_count..tail_start];
        let removed_messages = middle.len();

        let mut summary_warning = None;
        match Self::summarize_removed_messages(middle) {
            Ok(summary) => compressed.push(Message::assistant(&summary)),
            Err(err) => {
                compressed.push(Message::assistant(format!(
                    "[CONTEXT COMPACTION] Summary generation was unavailable. {removed_messages} message(s) were removed to free context space but could not be summarized. Continue from recent messages and current workspace state."
                )));
                summary_warning = Some(format!(
                    "⚠️ Context compression summary failed ({err}). {removed_messages} historical message(s) were removed and replaced with a placeholder."
                ));
            }
        }
        compressed.extend(tail);
        before_replace.await;

        let replaced = self
            .session_manager
            .replace_turn_messages_if_unchanged(session_key, generation, &current, compressed)
            .await?;
        Some(if replaced {
            CompressionOutcome::Compressed {
                removed_messages,
                summary_warning,
            }
        } else {
            CompressionOutcome::HistoryChanged
        })
    }

    async fn build_status_text(&self, session_key: &str) -> String {
        let default_model = self.default_model.read().await.clone();
        let state = self
            .runtime_state
            .read()
            .await
            .get(session_key)
            .cloned()
            .unwrap_or_default();
        let usage = self
            .usage_stats
            .read()
            .await
            .get(session_key)
            .cloned()
            .unwrap_or_default();
        let title = self.session_manager.get_title(session_key).await;
        let messages = self.session_manager.get_messages(session_key).await;
        let running_tasks = self
            .background_tasks
            .list_tasks()
            .into_iter()
            .filter(|(_, status, _)| *status == TaskStatus::Running)
            .count();
        let (busy_active, busy_pending) = {
            let busy = self.busy_sessions.read().await;
            (busy.is_active(session_key), busy.pending_len(session_key))
        };

        format!(
            "🧭 Gateway status\n- title: {}\n- model: {}\n- provider: {}\n- profile: {}\n- branch: {}\n- personality: {}\n- service tier: {}\n- reasoning: {}\n- verbose: {}\n- tool progress: {}\n- busy input: {}\n- busy ack: {}\n- busy active: {}\n- busy queued: {}\n- yolo: {}\n- home: {}\n- messages in session: {}\n- running background tasks: {}\n- mcp generation: {}\n- input/output chars: {}/{}",
            title.unwrap_or_else(|| "(untitled)".to_string()),
            state
                .model
                .or(default_model)
                .unwrap_or_else(|| "default".to_string()),
            state.provider.unwrap_or_else(|| "default".to_string()),
            state.profile.unwrap_or_else(|| "default".to_string()),
            state.branch.unwrap_or_else(|| "main".to_string()),
            state.personality.unwrap_or_else(|| "default".to_string()),
            state
                .service_tier
                .or_else(|| normalize_service_tier(self.config.service_tier.as_deref()))
                .unwrap_or_else(|| "default".to_string()),
            if state.reasoning { "ON" } else { "OFF" },
            if state.verbose { "ON" } else { "OFF" },
            state.tool_progress.unwrap_or_else(|| "default".to_string()),
            self.config.display.normalized_busy_input_mode(),
            if self.config.display.busy_ack_enabled() {
                "ON"
            } else {
                "OFF"
            },
            if busy_active { "yes" } else { "no" },
            busy_pending,
            if hermes_tools::approval::is_session_yolo_enabled(session_key) { "ON" } else { "OFF" },
            state.home.unwrap_or_else(|| "(not set)".to_string()),
            messages.len(),
            running_tasks,
            *self.mcp_reload_generation.read().await,
            usage.input_chars,
            usage.output_chars
        )
    }

    async fn handle_background_command(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
        prompt: &str,
        isolated_context: bool,
        browser: Option<BrowserLease>,
        generation: &SessionGeneration,
    ) -> Result<bool, GatewayError> {
        let trimmed = prompt.trim();
        if trimmed.eq_ignore_ascii_case("list") {
            let tasks = self.background_tasks.list_tasks();
            let summary = if tasks.is_empty() {
                "No background tasks.".to_string()
            } else {
                let mut out = String::from("🧵 Background tasks:\n");
                for (id, status, task_prompt) in tasks {
                    out.push_str(&format!("- {} [{:?}] {}\n", id, status, task_prompt));
                }
                out
            };
            self.send_message(&incoming.platform, &incoming.chat_id, &summary, None)
                .await?;
            return Ok(true);
        }
        if let Some(task_id) = trimmed.strip_prefix("cancel ").map(str::trim) {
            let ok = self.background_tasks.cancel(task_id);
            let msg = if ok {
                format!("Cancelled background task {}", task_id)
            } else {
                format!("Task {} was not running or not found", task_id)
            };
            self.send_message(&incoming.platform, &incoming.chat_id, &msg, None)
                .await?;
            return Ok(true);
        }
        if let Some(task_id) = trimmed.strip_prefix("status ").map(str::trim) {
            let msg = match self.background_tasks.get_status(task_id) {
                Some(TaskStatus::Running) => format!("Task {} is running", task_id),
                Some(TaskStatus::Completed) => {
                    let result = self
                        .background_tasks
                        .get_result(task_id)
                        .unwrap_or_default();
                    format!("Task {} completed.\n{}", task_id, result)
                }
                Some(TaskStatus::Failed(err)) => format!("Task {} failed: {}", task_id, err),
                Some(TaskStatus::Cancelled) => format!("Task {} was cancelled", task_id),
                None => format!("Task {} not found", task_id),
            };
            self.send_message(&incoming.platform, &incoming.chat_id, &msg, None)
                .await?;
            return Ok(true);
        }

        let legacy_handler = self.message_handler.read().await.as_ref().cloned();
        let context_handler = self
            .message_handler_with_context
            .read()
            .await
            .as_ref()
            .cloned();
        if context_handler.is_none() && legacy_handler.is_none() {
            return Err(GatewayError::Platform(
                "No message handler configured".into(),
            ));
        }
        let task_id = if isolated_context {
            Self::python_async_task_id("btw")
        } else {
            Self::python_async_task_id("bg")
        };
        self.background_tasks
            .submit_with_id(task_id.clone(), trimmed.to_string())
            .map_err(GatewayError::Platform)?;

        let preview = Self::gateway_command_preview(trimmed);
        let ack = if isolated_context {
            format!("💬 /btw: \"{}\"\nReply will appear here shortly.", preview)
        } else {
            hermes_config::i18n::t(
                "gateway.background.started",
                &[("preview", &preview), ("task_id", &task_id)],
            )
        };
        self.send_message(&incoming.platform, &incoming.chat_id, &ack, None)
            .await
            .inspect_err(|_| {
                self.background_tasks.cancel(&task_id);
            })?;
        let manager = self.background_tasks.clone();
        let task_id_for_task = task_id.clone();
        let adapters = self.adapters.read().await.clone();
        let platform = incoming.platform.clone();
        let chat_id = incoming.chat_id.clone();
        let thread_id = Self::reply_thread_id(incoming).map(str::to_string);
        let notify_task_id = task_id.clone();
        // Python `GatewayRunner._run_background_task`: only `user_message=prompt` (fresh session).
        // Python `_run_btw_task`: `conversation_history` snapshot + ephemeral user turn (no tools).
        let original_messages = if isolated_context {
            let Some(mut history) = self
                .session_manager
                .turn_messages(session_key, generation)
                .await
            else {
                manager.fail(
                    &task_id_for_task,
                    "The gateway conversation has ended.".to_string(),
                );
                return Ok(true);
            };
            let btw_user = format!(
                "[Ephemeral /btw side question. Answer using the conversation \
                 context. No tools available. Be direct and concise.]\n\n{}",
                trimmed
            );
            history.push(Message::user(btw_user));
            history
        } else {
            vec![Message::user(trimmed)]
        };
        let runtime_context = self
            .build_runtime_context(incoming, session_key, browser, generation)
            .await;
        tokio::spawn(async move {
            let result = if let Some(handler) = context_handler {
                handler(original_messages, runtime_context).await
            } else {
                let handler = legacy_handler.expect("message handler checked before submission");
                handler(original_messages).await
            };

            match result {
                Ok(result) => {
                    manager.complete(&task_id_for_task, result.clone());
                    if let Some(adapter) = adapters.get(&platform) {
                        let prefix = if isolated_context {
                            "💬 /btw result".to_string()
                        } else {
                            format!("✅ Background task {notify_task_id} completed")
                        };
                        let _ = adapter
                            .send_message_with_options(
                                &chat_id,
                                &format!("{prefix}:\n{result}"),
                                None,
                                SendMessageOptions::notify_threaded(thread_id.as_deref()),
                            )
                            .await;
                    }
                }
                Err(err) => {
                    let error = err.to_string();
                    manager.fail(&task_id_for_task, error.clone());
                    if let Some(adapter) = adapters.get(&platform) {
                        let prefix = if isolated_context {
                            "❌ /btw failed".to_string()
                        } else {
                            format!("❌ Background task {notify_task_id} failed")
                        };
                        let _ = adapter
                            .send_message_with_options(
                                &chat_id,
                                &format!("{prefix}: {error}"),
                                None,
                                SendMessageOptions::notify_threaded(thread_id.as_deref()),
                            )
                            .await;
                    }
                }
            }
        });

        Ok(true)
    }

    fn dedup_key(incoming: &IncomingMessage) -> Option<String> {
        let message_id = incoming.message_id.as_deref()?.trim();
        if message_id.is_empty() {
            return None;
        }
        Some(format!(
            "{}:{}:{}",
            incoming.platform.trim().to_ascii_lowercase(),
            incoming.chat_id.trim(),
            message_id
        ))
    }

    async fn should_suppress_duplicate(&self, incoming: &IncomingMessage) -> bool {
        let Some(key) = Self::dedup_key(incoming) else {
            return false;
        };
        self.message_deduplicator.write().await.seen_or_record(key)
    }

    /// `preview = prompt[:60] + ("..." if len(prompt) > 60 else "")` (Python gateway).
    fn gateway_command_preview(prompt: &str) -> String {
        let t = prompt.trim();
        let mut it = t.chars();
        let head: String = it.by_ref().take(60).collect();
        if it.next().is_some() {
            format!("{}...", head)
        } else {
            head
        }
    }

    /// Python: `f"{kind}_{%H%M%S}_{os.urandom(3).hex()}"` style task ids (`bg_…`, `btw_…`).
    fn python_async_task_id(kind: &str) -> String {
        let ts = jiff::Timestamp::now().strftime("%H%M%S");
        let salt = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.subsec_nanos() as u64) ^ d.as_secs().wrapping_mul(0x9e37_79b9_85f0_a7b5))
            .unwrap_or(0xABCDEF);
        format!("{}_{}_{:06x}", kind, ts, salt & 0xFFFFFF)
    }

    fn extract_command_name(text: &str) -> Option<String> {
        text.trim_start()
            .strip_prefix('/')?
            .split_whitespace()
            .next()
            .map(str::to_ascii_lowercase)
    }

    // -----------------------------------------------------------------------
    // Message sending (delegates to adapters)
    // -----------------------------------------------------------------------

    /// Send a text message to a specific platform chat.
    pub async fn send_message(
        &self,
        platform: &str,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        self.send_message_threaded(platform, chat_id, text, parse_mode, None)
            .await
    }

    /// Send a text message to a specific platform chat, optionally preserving
    /// the platform-native thread id for threaded platforms such as Slack.
    pub async fn send_message_threaded(
        &self,
        platform: &str,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
        thread_id: Option<&str>,
    ) -> Result<(), GatewayError> {
        self.send_message_with_options(
            platform,
            chat_id,
            text,
            parse_mode,
            SendMessageOptions::threaded(thread_id),
        )
        .await
    }

    /// Send a final user-visible reply, allowing adapters to make final-answer
    /// delivery choices distinct from operational progress/status sends.
    pub async fn send_notify_message_threaded(
        &self,
        platform: &str,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
        thread_id: Option<&str>,
    ) -> Result<(), GatewayError> {
        self.send_message_with_options(
            platform,
            chat_id,
            text,
            parse_mode,
            SendMessageOptions::notify_threaded(thread_id),
        )
        .await
    }

    /// Send a status note, such as tool progress, that is not part of the
    /// conversation. Adapters may keep it out of history or out of a reply.
    pub async fn send_non_conversational_message(
        &self,
        platform: &str,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        self.send_message_with_options(
            platform,
            chat_id,
            text,
            parse_mode,
            SendMessageOptions::non_conversational_threaded(None),
        )
        .await
    }

    /// Send plain text that is not part of the conversation into a thread,
    /// exactly as given: media and image markers stay in the text.
    pub async fn send_non_conversational_threaded(
        &self,
        platform: &str,
        chat_id: &str,
        text: &str,
        thread_id: Option<&str>,
    ) -> Result<(), GatewayError> {
        self.send_message_with_options(
            platform,
            chat_id,
            text,
            None,
            SendMessageOptions::non_conversational_threaded(thread_id),
        )
        .await
    }

    /// Send a message to a caller-supplied platform chat/topic.
    ///
    /// This keeps explicit tool targets distinct from gateway-origin replies
    /// that may intentionally use platform-level home/publish overrides.
    pub async fn send_message_explicit(
        &self,
        platform: &str,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
        thread_id: Option<&str>,
    ) -> Result<(), GatewayError> {
        self.send_message_explicit_with_audit_label(
            platform, chat_id, text, parse_mode, thread_id, None,
        )
        .await
    }

    pub async fn send_message_explicit_with_audit_label(
        &self,
        platform: &str,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
        thread_id: Option<&str>,
        audit_label: Option<&str>,
    ) -> Result<(), GatewayError> {
        let mut options = SendMessageOptions::explicit_threaded(thread_id);
        if let Some(label) = audit_label {
            options = options.with_delivery_audit_label(label.to_string());
        }
        self.send_message_with_options(platform, chat_id, text, parse_mode, options)
            .await
    }

    async fn send_adapter_text_with_options(
        adapter: &Arc<dyn PlatformAdapter>,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
        options: SendMessageOptions,
    ) -> Result<(), GatewayError> {
        let prepared = prepare_platform_message_for_adapter(
            adapter.as_ref(),
            text,
            options.delivery_audit_label.as_deref(),
        )?;
        adapter
            .send_message_with_options(chat_id, prepared.as_ref(), parse_mode, options)
            .await
    }

    async fn send_message_with_options(
        &self,
        platform: &str,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
        options: SendMessageOptions,
    ) -> Result<(), GatewayError> {
        let adapter = self.get_adapter(platform).await.ok_or_else(|| {
            GatewayError::Platform(format!("No adapter registered for platform: {}", platform))
        })?;
        // Tool previews can quote attachment syntax. Keep them in the status path, since
        // native media sends bypass the adapter's non-conversational handling.
        if options.non_conversational {
            return Self::send_adapter_text_with_options(
                &adapter, chat_id, text, parse_mode, options,
            )
            .await;
        }
        let (without_media, media_files) = extract_media_markers(text);
        let (cleaned, images) = extract_inline_images(&without_media);
        if images.is_empty() && media_files.is_empty() {
            if without_media == text {
                return Self::send_adapter_text_with_options(
                    &adapter, chat_id, text, parse_mode, options,
                )
                .await;
            }
            return Self::send_adapter_text_with_options(
                &adapter, chat_id, &cleaned, parse_mode, options,
            )
            .await;
        }

        if !cleaned.is_empty() {
            Self::send_adapter_text_with_options(
                &adapter,
                chat_id,
                &cleaned,
                parse_mode.clone(),
                options.clone(),
            )
            .await?;
        }

        for image in images {
            if let Err(err) = adapter
                .send_image_url(chat_id, &image.url, image.alt_text.as_deref())
                .await
            {
                warn!(
                    platform = platform,
                    chat_id = chat_id,
                    image_url = %image.url,
                    error = %err,
                    "native image send failed; falling back to plain URL message"
                );

                let fallback = match image.alt_text.as_deref().map(str::trim) {
                    Some(caption) if !caption.is_empty() => format!("{caption}\n{}", image.url),
                    _ => image.url.clone(),
                };
                Self::send_adapter_text_with_options(
                    &adapter,
                    chat_id,
                    &fallback,
                    Some(ParseMode::Plain),
                    options.clone(),
                )
                .await?;
            }
        }

        for media in media_files {
            let Some(validated_path) = validate_media_delivery_path(&media.path) else {
                warn!(
                    platform = platform,
                    chat_id = chat_id,
                    media_path = %media.path,
                    as_voice = media.as_voice,
                    "refusing to deliver unsafe MEDIA marker path"
                );
                Self::send_adapter_text_with_options(
                    &adapter,
                    chat_id,
                    "[media attachment blocked: unsafe local file path]",
                    Some(ParseMode::Plain),
                    options.clone(),
                )
                .await?;
                continue;
            };
            let Some(validated_path) = validated_path.to_str() else {
                warn!(
                    platform = platform,
                    chat_id = chat_id,
                    media_path = %media.path,
                    as_voice = media.as_voice,
                    "refusing to deliver non-UTF-8 MEDIA marker path"
                );
                Self::send_adapter_text_with_options(
                    &adapter,
                    chat_id,
                    "[media attachment blocked: non-UTF-8 local file path]",
                    Some(ParseMode::Plain),
                    options.clone(),
                )
                .await?;
                continue;
            };

            if let Err(err) = adapter
                .send_file_with_options(chat_id, validated_path, None, options.clone())
                .await
            {
                warn!(
                    platform = platform,
                    chat_id = chat_id,
                    media_path = %validated_path,
                    as_voice = media.as_voice,
                    error = %err,
                    "native media file send failed; falling back to plain file marker"
                );
                Self::send_adapter_text_with_options(
                    &adapter,
                    chat_id,
                    &format!("[media attachment] {validated_path}"),
                    Some(ParseMode::Plain),
                    options.clone(),
                )
                .await?;
            }
        }

        Ok(())
    }

    /// Edit an existing message on a specific platform chat.
    pub async fn edit_message(
        &self,
        platform: &str,
        chat_id: &str,
        message_id: &str,
        text: &str,
    ) -> Result<(), GatewayError> {
        let adapter = self.get_adapter(platform).await.ok_or_else(|| {
            GatewayError::Platform(format!("No adapter registered for platform: {}", platform))
        })?;
        adapter.edit_message(chat_id, message_id, text).await
    }

    /// Send a status update, editing an existing status bubble when the
    /// platform supports keyed status messages.
    pub async fn send_or_update_status(
        &self,
        platform: &str,
        chat_id: &str,
        status_key: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        let adapter = self.get_adapter(platform).await.ok_or_else(|| {
            GatewayError::Platform(format!("No adapter registered for platform: {}", platform))
        })?;
        adapter
            .send_or_update_status(chat_id, status_key, text, parse_mode)
            .await
    }

    /// Send a file to a specific platform chat with an optional caption.
    pub async fn send_file(
        &self,
        platform: &str,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        let adapter = self.get_adapter(platform).await.ok_or_else(|| {
            GatewayError::Platform(format!("No adapter registered for platform: {}", platform))
        })?;
        let validated_path = validate_media_delivery_path(file_path).ok_or_else(|| {
            GatewayError::SendFailed("Refusing to deliver unsafe local file path".to_string())
        })?;
        let validated_path = validated_path.to_str().ok_or_else(|| {
            GatewayError::SendFailed("Refusing to deliver non-UTF-8 local file path".to_string())
        })?;
        adapter.send_file(chat_id, validated_path, caption).await
    }

    // -----------------------------------------------------------------------
    // Accessors
    // -----------------------------------------------------------------------

    /// Get a reference to the session manager.
    pub fn session_manager(&self) -> &Arc<SessionManager> {
        &self.session_manager
    }

    /// Get a reference to the stream manager.
    pub fn stream_manager(&self) -> &Arc<StreamManager> {
        &self.stream_manager
    }

    /// Get a reference to the gateway config.
    pub fn config(&self) -> &GatewayConfig {
        &self.config
    }

    /// List the names of all registered adapters.
    pub async fn adapter_names(&self) -> Vec<String> {
        self.adapters.read().await.keys().cloned().collect()
    }

    /// Periodically expires inactive sessions.
    pub async fn session_expiry_watcher(&self, interval_secs: u64) {
        let mut ticker =
            tokio::time::interval(std::time::Duration::from_secs(interval_secs.max(30)));
        loop {
            ticker.tick().await;
            let expired = self.expire_idle_sessions_once("idle_expiry").await;
            if expired > 0 {
                tracing::info!(expired, "Expired idle sessions");
            }
        }
    }

    async fn expire_idle_sessions_with_browsers(
        sessions: &SessionManager,
        browsers: &BrowserRetirer,
        candidates: Vec<(String, SessionGeneration)>,
    ) -> Vec<(String, Session)> {
        let mut expired = Vec::new();
        for (key, generation) in candidates {
            match sessions
                .expire_idle_session_with_browser(&key, &generation, browsers)
                .await
            {
                Ok(Some(session)) => expired.push((key, session)),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(error, "Could not retire idle gateway browsers");
                    break;
                }
            }
        }
        expired
    }

    fn collect_idle_expiry_join_result(
        result: Result<usize, tokio::task::JoinError>,
    ) -> usize {
        match result {
            Ok(count) => count,
            Err(error) => {
                tracing::warn!(%error, "Gateway idle session lifecycle task failed");
                0
            }
        }
    }

    /// Expire idle sessions once and emit lifecycle finalization hooks for
    /// each removed session using retained session snapshots.
    pub async fn expire_idle_sessions_once(&self, reason: &str) -> usize {
        let registry = self.hook_registry.read().await.clone();
        let sessions = self.session_manager.clone();
        let browsers = self.browser_retirer.clone();
        let reason = reason.to_owned();
        // Own committed snapshots through queue waits and notifications.
        // Callbacks never postpone retirement of the other selected sessions.
        let join_result = tokio::spawn(async move {
            let expired = if let Some(browsers) = browsers {
                let candidates = sessions.idle_session_generations().await;
                Self::expire_idle_sessions_with_browsers(&sessions, &browsers, candidates).await
            } else {
                sessions.expire_idle_session_snapshots().await
            };
            let count = expired.len();
            if let Some(registry) = registry {
                for (key, session) in expired {
                    Self::notify_finalized_session(&registry, &key, Arc::new(session), &reason)
                        .await;
                }
            }
            count
        })
        .await;
        Self::collect_idle_expiry_join_result(join_result)
    }

    /// Monitors adapter health and attempts reconnect through stop/start.
    pub async fn platform_reconnect_watcher(&self, interval_secs: u64) {
        let mut ticker =
            tokio::time::interval(std::time::Duration::from_secs(interval_secs.max(20)));
        loop {
            ticker.tick().await;
            let snapshot = self.adapters.read().await.clone();
            for (name, adapter) in snapshot {
                if !adapter.is_running() {
                    tracing::warn!(platform = %name, "Adapter appears offline, reconnecting");
                    let _ = adapter.start().await;
                }
            }
        }
    }

    /// Attach vision hint for image-bearing messages.
    pub fn enrich_message_with_vision(&self, text: &str) -> String {
        if text.contains("http://") || text.contains("https://") {
            format!("[vision_candidate]\n{}", text)
        } else {
            text.to_string()
        }
    }

    /// Attach transcription hint for audio-bearing messages.
    pub fn enrich_message_with_transcription(&self, text: &str) -> String {
        if text.contains(".mp3") || text.contains(".wav") || text.contains(".m4a") {
            format!("[transcription_candidate]\n{}", text)
        } else {
            text.to_string()
        }
    }

    /// Build deterministic signature for config-change detection.
    pub fn agent_config_signature(&self) -> String {
        let s = serde_json::to_string(&self.config).unwrap_or_default();
        format!("{:x}", md5::compute(s))
    }

    /// Load optional prefill messages.
    pub fn load_prefill_messages(&self, path: &std::path::Path) -> Vec<Message> {
        hermes_config::load_prefill_messages_file(path)
    }

    /// Load optional ephemeral system prompt.
    pub fn load_ephemeral_system_prompt(&self, path: &std::path::Path) -> Option<String> {
        std::fs::read_to_string(path)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Resolve model routing candidate for a message (static heuristics only; no adaptive policy store).
    pub fn load_smart_model_routing(&self, text: &str) -> Option<String> {
        Self::message_requests_smart_model_route(text)
            .then(|| self.config.model.clone())
            .flatten()
    }

    fn message_requests_smart_model_route(text: &str) -> bool {
        text.len() > 2000
            || text.contains("analyze")
            || text.contains("refactor")
            || text.contains("quick")
            || text.contains("summary")
    }

    /// Authorize user based on DM manager and platform context.
    pub async fn is_user_authorized(&self, user_id: &str, platform: &str) -> bool {
        let dm = self.dm_manager.read().await;
        dm.is_authorized(user_id) || dm.handle_dm(user_id, platform).await == DmDecision::Allow
    }

    /// Send update notification message to a chat.
    pub async fn send_update_notification(
        &self,
        platform: &str,
        chat_id: &str,
        latest_version: &str,
    ) -> Result<(), GatewayError> {
        let msg = format!("Update available: Hermes {}", latest_version);
        self.send_message(platform, chat_id, &msg, None).await
    }

    /// Watch external process output and forward to a callback.
    pub async fn run_process_watcher(
        &self,
        mut child: tokio::process::Child,
        on_output: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Result<(), GatewayError> {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| GatewayError::Platform("Process has no stdout".into()))?;
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines
            .next_line()
            .await
            .map_err(|e| GatewayError::Platform(format!("Watcher read error: {}", e)))?
        {
            on_output(line);
        }
        Ok(())
    }

    async fn maybe_apply_smart_model_routing(&self, session_key: &str, text: &str) {
        let has_model = self
            .runtime_state
            .read()
            .await
            .get(session_key)
            .and_then(|s| s.model.clone())
            .is_some();
        if has_model {
            return;
        }
        if Self::message_requests_smart_model_route(text) {
            let model = self.default_model.read().await.clone();
            let model = model.or_else(|| self.config.model.clone());
            let Some(model) = model else {
                return;
            };
            let mut states = self.runtime_state.write().await;
            states.entry(session_key.to_string()).or_default().model = Some(model);
        }
    }
}
