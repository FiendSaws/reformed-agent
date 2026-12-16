// ---------------------------------------------------------------------------
// Main TUI run loop
// ---------------------------------------------------------------------------

/// The TUI event for a terminal event, if it needs one. Windows also reports
/// each key's release, which must not act as a second press.
fn tui_event(event: CrosstermEvent) -> Option<TerminalEvent> {
    match event {
        CrosstermEvent::Key(key) if key.kind != KeyEventKind::Release => {
            Some(TerminalEvent::Key(key))
        }
        CrosstermEvent::Resize(..) => Some(TerminalEvent::Resize),
        CrosstermEvent::Mouse(mouse) => Some(TerminalEvent::Mouse(mouse)),
        CrosstermEvent::Paste(text) => Some(TerminalEvent::Paste(text)),
        _ => None,
    }
}

enum TerminalEvent {
    Key(KeyEvent),
    Resize,
    Mouse(MouseEvent),
    Paste(String),
    Shutdown,
}

pub(crate) fn draw_slash_command_frame(
    app: &mut App,
    state: &mut TuiState,
    input: &str,
    draw: impl FnOnce(&App, &mut TuiState) -> Result<(), AgentError>,
) -> Result<Option<String>, AgentError> {
    let key = crate::billing::prepare_tui_charge_key(input);
    if let Some(key) = &key {
        app.push_ui_assistant(format!("Billing charge idempotency key: {key}"));
        state.jump_to_latest();
    }
    draw(app, state)?;
    Ok(key)
}

#[cfg(unix)]
async fn wait_for_unix_signal(
    sigint: std::io::Result<tokio::signal::unix::Signal>,
    sigterm: std::io::Result<tokio::signal::unix::Signal>,
    sighup: std::io::Result<tokio::signal::unix::Signal>,
) {
    if let (Ok(mut sigint), Ok(mut sigterm), Ok(mut sighup)) = (sigint, sigterm, sighup) {
        tokio::select! {
            _ = sigint.recv() => {}
            _ = sigterm.recv() => {}
            _ = sighup.recv() => {}
        }
    }
}

async fn shutdown_event() -> TerminalEvent {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        wait_for_unix_signal(
            signal(SignalKind::interrupt()),
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        )
        .await;
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
    TerminalEvent::Shutdown
}

/// Run the interactive TUI with the given App.
///
/// This is the main entry point for the interactive TUI mode.
/// It sets up the terminal, renders frames, and handles events.
pub async fn run(mut app: App) -> Result<(), AgentError> {
    let mut tui = Tui::new().map_err(|e| AgentError::Config(e.to_string()))?;
    let mut state = TuiState::default();
    restore_tui_composer_draft(&app, &mut state);
    let mut last_jobs_refresh = Instant::now()
        .checked_sub(Duration::from_secs(2))
        .unwrap_or_else(Instant::now);
    let mut last_pet_tick = Instant::now();
    app.set_stream_handle(Some(StreamHandle::from(tui.stream_sender())));

    // Spawn crossterm event reader on a dedicated thread. Crossterm polling and
    // reads are synchronous; running them on the Tokio runtime can make abort
    // + await hang during TUI shutdown if the task is inside a terminal read.
    let (event_sender, mut terminal_events) = mpsc::unbounded_channel();
    let signal_sender = event_sender.clone();
    let event_shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let event_shutdown_for_thread = std::sync::Arc::clone(&event_shutdown);
    let event_thread = std::thread::spawn(move || {
        while !event_shutdown_for_thread.load(std::sync::atomic::Ordering::Relaxed) {
            let Some(_reader) = crate::checklist::tui_event_reader() else {
                std::thread::sleep(Duration::from_millis(16));
                continue;
            };
            if crossterm::event::poll(Duration::from_millis(16)).unwrap_or(false) {
                if let Some(msg) = crossterm::event::read().ok().and_then(tui_event) {
                    if event_sender.send(msg).is_err() {
                        break;
                    }
                }
            }
        }
    });
    // Spawn OS signal bridge so terminal close / signal-driven shutdowns
    // unwind the TUI and return control cleanly.
    let signal_task = tokio::spawn(async move {
        let _ = signal_sender.send(shutdown_event().await);
    });

    let mut frame_tick = tokio::time::interval(Duration::from_millis(60));
    frame_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut needs_redraw = true;
    let mut active_agent_task: Option<JoinHandle<()>> = None;

    // Main event loop
    'main_loop: while app.running {
        tui.set_mouse_capture(app.mouse_enabled())
            .map_err(|e| AgentError::Config(e.to_string()))?;

        if let Some(theme_name) = app.take_pending_theme_change() {
            let applied = crate::skin_engine::resolve_theme(&theme_name);
            tui.set_theme(applied);
            state.transcript_cache = TranscriptCache::default();
            needs_redraw = true;
        }

        if needs_redraw {
            state.refresh_sticky_prompt(&app);
            let active_theme = tui.theme().clone();
            tui.terminal
                .draw(|f| {
                    render(f, &app, &mut state, &active_theme);
                })
                .map_err(|e| AgentError::Config(e.to_string()))?;
            needs_redraw = false;
        }

        tokio::select! {
            biased;
            Some(event) = terminal_events.recv() => {
                match event {
                    TerminalEvent::Paste(text) => {
                        if state.modal_active() {
                            state.status_message = "Paste ignored while picker is open".to_string();
                        } else {
                            let line_count = text.lines().count().max(1);
                            state.insert_paste_at_cursor(&text);
                            persist_tui_composer_draft(&app, &state);
                            state.status_message = format!("Pasted {} line(s)", line_count);
                        }
                        needs_redraw = true;
                        continue;
                    }
                    TerminalEvent::Key(key) => {
                        let ctrl_c = is_ctrl_c(&key);
                        if !ctrl_c && state.modal_active() {
                            let action = state.handle_modal_key(key);
                            dispatch_modal_action(action, &mut app, &mut state).await?;
                            needs_redraw = true;
                            continue;
                        }
                        let input_before_key = state.input.clone();
                        let quit_reason = if ctrl_c {
                            Some("ctrl_c")
                        } else {
                            state.handle_key(key, &mut app).then_some("tui_quit")
                        };
                        if maybe_finish_tui_quit(quit_reason, &mut app, &mut state, &mut active_agent_task).await {
                            break 'main_loop;
                        }
                        let input_changed_by_key = state.input != input_before_key;

                        let is_submit = is_submit_shortcut(&key, &state.input);

                        if is_submit {
                            if state.processing {
                                state.status_message =
                                    "Still processing previous request… wait for completion."
                                        .to_string();
                                needs_redraw = true;
                                continue;
                            }
                            let input = state.input.clone();
                            state.input.clear();
                            state.cursor_position = 0;
                            state.completions.clear();
                            state.completion_index = None;
                            state.jump_to_latest();
                            clear_tui_composer_draft(&app);

                            if !input.is_empty() {
                                let handled_by_tui =
                                    try_handle_tui_slash_command(&mut app, &mut state, &input).await;

                                if !handled_by_tui {
                                    let trimmed = input.trim().to_string();
                                    if trimmed.starts_with('/') {
                                        let command_name =
                                            trimmed.split_whitespace().next().unwrap_or("/");
                                        if command_name.eq_ignore_ascii_case("/quit")
                                            || command_name.eq_ignore_ascii_case("/exit")
                                        {
                                            app.push_ui_user(trimmed.clone());
                                            app.push_ui_assistant("Goodbye!");
                                            app.running = false;
                                            state.status_message.clear();
                                            state.completions.clear();
                                            state.completion_index = None;
                                            break 'main_loop;
                                        }
                                        state.begin_processing_cycle(&app.current_model);
                                        state.mark_blocking_action(format!(
                                            "running {command_name} command"
                                        ));
                                        state.status_message =
                                            format!("Running {command_name}…");
                                        let draw_fn = |a: &App, s: &mut TuiState| draw_frame_now(&mut tui, a, s);
                                        let prepared_charge_key = draw_slash_command_frame(&mut app, &mut state, &input, draw_fn)?;
                                        let session_before_command = app.session_id.clone();
                                        match app.handle_input_with_charge_key(&input, prepared_charge_key.as_deref()).await {
                                            Ok(_) => {
                                                state.finish_processing_cycle("✔ completed in");
                                                if let Some(prefill) =
                                                    app.take_pending_input_prefill()
                                                {
                                                    state.input = prefill;
                                                    state.cursor_position = state.input.len();
                                                    persist_tui_composer_draft(&app, &state);
                                                    state.status_message =
                                                        "Prompt restored for editing. Press Enter to send.".to_string();
                                                } else {
                                                    let restored_after_session_switch =
                                                        app.session_id != session_before_command
                                                            && restore_tui_composer_draft(
                                                                &app, &mut state,
                                                            );
                                                    if !restored_after_session_switch {
                                                        state.status_message.clear();
                                                    }
                                                }
                                            }
                                            Err(e) => {
                                                state.finish_processing_cycle("✖ failed after");
                                                state.status_message = format!("Error: {}", e);
                                                state.push_activity(format!("✖ {}", e));
                                                app.push_ui_assistant(format!("Error: {}", e));
                                            }
                                        }
                                    } else if !trimmed.is_empty() {
                                        let managed_turn_required =
                                            should_route_prompt_via_managed_agent(
                                                app.quorum_armed_once,
                                                &app.messages,
                                            );
                                        if managed_turn_required {
                                            // Quorum/system-hint turns must run through App::run_agent
                                            // so fanout orchestration, artifact persistence, and arm/disarm
                                            // behavior remain correct. Run it on a cloned App so the
                                            // render loop can keep drawing live activity while the
                                            // worker mutates/persists the final session state.
                                            let mut worker_app = app.clone();
                                            app.push_ui_user(trimmed.clone());
                                            state.begin_processing_cycle(&app.current_model);
                                            state.mark_blocking_action(
                                                "running managed quorum/system turn",
                                            );
                                            state.status_message =
                                                "Running managed agent turn…".to_string();
                                            draw_frame_now(&mut tui, &app, &mut state)?;
                                            let stream_tx = tui.stream_sender();
                                            let input_for_task = input.clone();
                                            let task = tokio::spawn(async move {
                                                let started = Instant::now();
                                                let result = worker_app
                                                    .handle_input(&input_for_task)
                                                    .await
                                                    .map(|_| Box::new(worker_app))
                                                    .map_err(|e| e.to_string());
                                                let _ = stream_tx.send(Event::ManagedAppRunComplete {
                                                    result,
                                                    elapsed_secs: started.elapsed().as_secs_f64(),
                                                });
                                            });
                                            active_agent_task = Some(task);
                                        } else {
                                            if let Some(task) = spawn_tui_direct_agent_turn(
                                                &mut app,
                                                &mut state,
                                                &trimmed,
                                                tui.stream_sender(),
                                            ) {
                                                active_agent_task = Some(task);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        else if input_changed_by_key {
                            persist_tui_composer_draft(&app, &state);
                        }
                        needs_redraw = true;
                    }
                    TerminalEvent::Resize => {
                        let _ = tui.terminal.autoresize();
                        state.transcript_cache = TranscriptCache::default();
                        if state.auto_follow_transcript {
                            state.scroll_offset = 0;
                        }
                        needs_redraw = true;
                    }
                    TerminalEvent::Mouse(mouse) => {
                        if !app.mouse_enabled() {
                            continue;
                        }
                        use crossterm::event::MouseEventKind;
                        match mouse.kind {
                            MouseEventKind::ScrollUp => {
                                state.scroll_history_up(1);
                            }
                            MouseEventKind::ScrollDown => {
                                state.scroll_history_down(1);
                            }
                            _ => {}
                        }
                        needs_redraw = true;
                    }
                    TerminalEvent::Shutdown => {
                        app.interrupt_controller.interrupt(None);
                        abort_and_join_task(&mut active_agent_task).await;
                        finalize_interrupted_tui_session(&mut app, &mut state, "shutdown_signal");
                        state.finish_processing_cycle("⏹ interrupted after");
                        state.stream_buffer.clear();
                        state.stream_muted = false;
                        state.stream_needs_break = false;
                        state.active_tools.clear();
                        app.running = false;
                        break 'main_loop;
                    }
                }
            }
            Some(first) = tui.stream_events.recv() => {
                let (drain_cap, drain_budget) =
                    stream_lane_budget(state.processing, state.stream_chunk_count);
                let (task_completed, redraw) = drain_stream_lane_events(
                    &mut app,
                    &mut state,
                    &mut tui.stream_events,
                    first,
                    drain_cap,
                    drain_budget,
                );
                if task_completed {
                    active_agent_task = None;
                }
                if redraw {
                    needs_redraw = true;
                }
            }
            _ = frame_tick.tick() => {
                let previous_jobs = state.background_jobs_running;
                let previous_subagents = state.active_subagents_running;
                if last_jobs_refresh.elapsed() >= Duration::from_secs(1) {
                    state.background_jobs_running = app.running_background_job_count();
                    state.active_subagents_running = app.active_subagent_count();
                    last_jobs_refresh = Instant::now();
                }
                if state.processing {
                    state.tick_spinner();
                    state.maybe_emit_progress_pulse();
                    needs_redraw = true;
                }
                if app.pet_settings().enabled
                    && last_pet_tick.elapsed()
                        >= Duration::from_millis(app.pet_settings().tick_ms.clamp(120, 2000))
                {
                    state.tick_pet();
                    last_pet_tick = Instant::now();
                    needs_redraw = true;
                }
                if previous_jobs != state.background_jobs_running
                    || previous_subagents != state.active_subagents_running
                {
                    needs_redraw = true;
                }
            }
        }
    }

    app.interrupt_controller.interrupt(None);
    abort_and_join_task(&mut active_agent_task).await;
    app.discard_current_session_if_empty();
    log_disk_cleanup_session_end(app.tool_registry.disk_cleanup_session_end());
    event_shutdown.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = event_thread.is_finished().then(|| event_thread.join());
    signal_task.abort();
    let _ = signal_task.await;

    // Restore terminal
    tui.restore()
        .map_err(|e| AgentError::Config(e.to_string()))?;

    Ok(())
}

fn log_disk_cleanup_session_end(
    summary: Option<hermes_tools::tools::disk_cleanup::CleanupSummary>,
) {
    if let Some(summary) = summary {
        let errors = summary.errors.len();
        tracing::debug!(
            deleted = summary.deleted,
            empty_dirs = summary.empty_dirs,
            freed = summary.freed,
            errors,
            "Rust disk-cleanup session-end quick pass completed"
        );
    }
}

async fn finish_tui_quit(
    app: &mut App,
    state: &mut TuiState,
    active_agent_task: &mut Option<JoinHandle<()>>,
    reason: &str,
) {
    app.interrupt_controller.interrupt(None);
    abort_and_join_task(active_agent_task).await;
    if state.processing {
        finalize_interrupted_tui_session(app, state, reason);
    }
    app.running = false;
}

async fn maybe_finish_tui_quit(
    reason: Option<&str>,
    app: &mut App,
    state: &mut TuiState,
    active_agent_task: &mut Option<JoinHandle<()>>,
) -> bool {
    if let Some(reason) = reason {
        finish_tui_quit(app, state, active_agent_task, reason).await;
    }
    reason.is_some()
}

async fn dispatch_modal_action(
    action: ModalAction,
    app: &mut App,
    state: &mut TuiState,
) -> Result<(), AgentError> {
    match action {
        ModalAction::Close => {
            state.close_modal();
            state.status_message = "Picker closed".to_string();
        }
        ModalAction::Confirm => {
            let input_before_confirm = state.input.clone();
            process_modal_confirm(state, app).await?;
            if state.input != input_before_confirm {
                persist_tui_composer_draft(app, state);
            }
        }
        ModalAction::DisconnectProvider => {
            process_modal_disconnect(state, app).await?;
        }
        ModalAction::None => {}
    }
    Ok(())
}

/// The picker provider `/model <arg>` names: the argument itself when the
/// curated table lists it, else its canonical id (so `togetherai` opens
/// `together`).
fn model_command_provider(arg: &str) -> Option<String> {
    let providers = crate::model_switch::curated_provider_slugs();
    let raw = arg.to_ascii_lowercase();
    let canonical = hermes_core::providers::canonical_provider_id(&raw);
    [raw, canonical]
        .into_iter()
        .find(|candidate| providers.iter().any(|p| p.eq_ignore_ascii_case(candidate)))
}

async fn try_handle_tui_slash_command(app: &mut App, state: &mut TuiState, input: &str) -> bool {
    let Some((cmd, args)) = parse_slash_parts(input) else {
        return false;
    };
    if cmd.eq_ignore_ascii_case("/ask") || cmd.eq_ignore_ascii_case("/question") {
        match parse_interactive_question_request(input) {
            Ok(request) => {
                open_interactive_question_modal(state, request);
                state.status_message = "Interactive question ready. Choose an answer.".to_string();
            }
            Err(message) => {
                state.status_message = message.clone();
                app.push_ui_assistant(message);
            }
        }
        return true;
    }
    if cmd.eq_ignore_ascii_case("/timestamps") || cmd.eq_ignore_ascii_case("/ts") {
        let (mut message, persist) = state.apply_timestamps_command(&args);
        if let Some(show_timestamps) = persist {
            let value = if show_timestamps { "true" } else { "false" };
            if let Err(err) =
                hermes_config::set_user_config_value(&app.state_root, "display.timestamps", value)
            {
                message.push_str(&format!("\nFailed to save display.timestamps: {err}"));
            }
        }
        app.push_ui_assistant(message);
        return true;
    }
    if cmd.eq_ignore_ascii_case("/model") {
        if args.is_empty() || (args.len() == 1 && args[0].eq_ignore_ascii_case("list")) {
            open_model_provider_modal(state, app).await;
            state.status_message = "Choose provider, then model".to_string();
            return true;
        }
        if let [arg] = args.as_slice() {
            if let Some(provider) = model_command_provider(arg) {
                open_provider_model_modal(state, app, &provider).await;
                state.status_message = format!("Choose {provider} model");
                return true;
            }
        }
        return false;
    }
    if cmd.eq_ignore_ascii_case("/personality")
        && (args.is_empty() || (args.len() == 1 && args[0].eq_ignore_ascii_case("list")))
    {
        open_personality_modal(state, app);
        state.status_message = "Choose personality".to_string();
        return true;
    }
    if (cmd.eq_ignore_ascii_case("/skin") || cmd.eq_ignore_ascii_case("/skins"))
        && (args.is_empty()
            || (args.len() == 1
                && (args[0].eq_ignore_ascii_case("list")
                    || args[0].eq_ignore_ascii_case("status")
                    || args[0].eq_ignore_ascii_case("show"))))
    {
        open_skin_modal(state);
        state.status_message = "Choose skin".to_string();
        return true;
    }
    if cmd.eq_ignore_ascii_case("/toolcards")
        && args
            .first()
            .is_some_and(|a| a.eq_ignore_ascii_case("export"))
    {
        let export_path = hermes_config::hermes_home().join("logs/toolcards-export.txt");
        let mut out = String::new();
        for msg in app
            .transcript_messages()
            .iter()
            .filter(|m| m.role == hermes_core::MessageRole::Tool)
        {
            if let Some(content) = msg.content.as_deref() {
                out.push_str(content);
                out.push_str("\n\n---\n\n");
            }
        }
        if let Err(err) = tokio::fs::write(&export_path, out).await {
            state.status_message = format!("Export failed: {}", err);
        } else {
            state.status_message = format!("Exported tool cards to {}", export_path.display());
            app.push_ui_assistant(format!(
                "Exported tool cards to `{}`.",
                export_path.display()
            ));
        }
        return true;
    }
    false
}

fn drain_stream_lane_events(
    app: &mut App,
    state: &mut TuiState,
    rx: &mut mpsc::UnboundedReceiver<Event>,
    first: Event,
    drain_cap: usize,
    drain_budget: Duration,
) -> (bool, bool) {
    let mut task_completed = stream_event_completes_background_task(&first);
    let mut redraw = process_stream_lane_event(app, state, first);
    let drain_started = Instant::now();
    for _ in 0..drain_cap {
        match rx.try_recv() {
            Ok(next) => {
                task_completed |= stream_event_completes_background_task(&next);
                redraw |= process_stream_lane_event(app, state, next);
                if drain_started.elapsed() >= drain_budget {
                    break;
                }
            }
            Err(
                tokio::sync::mpsc::error::TryRecvError::Empty
                | tokio::sync::mpsc::error::TryRecvError::Disconnected,
            ) => break,
        }
    }
    (task_completed, redraw)
}

/// Queue a non-managed interactive prompt on a background Tokio task so stream
/// chunks render live in the TUI event loop.
fn spawn_tui_direct_agent_turn(
    app: &mut App,
    state: &mut TuiState,
    trimmed: &str,
    stream_tx: mpsc::UnboundedSender<Event>,
) -> Option<JoinHandle<()>> {
    if let Err(err) = app.check_tool_snapshot_sync(true) {
        state.status_message = format!("Error: {err}");
        state.push_activity(format!("✖ {err}"));
        app.push_ui_assistant(format!("Error: {err}"));
        return None;
    }
    app.input_history.push(trimmed.to_string());
    app.history_index = app.input_history.len();
    let user_message = app.prepare_user_message(trimmed);
    app.messages.push(Message::user(user_message));

    state.begin_processing_cycle(&app.current_model);
    state.status_message = "Processing...".to_string();

    let agent = app.agent.clone();
    agent.set_session_spent_usd(app.session_cost_usd);
    let stream_enabled = app.config.streaming.enabled;
    let tool_schemas = app.tool_schemas.clone();
    let messages = app.messages.clone();
    let stream_handle = app.stream_handle.clone();

    Some(tokio::spawn(async move {
        let started = Instant::now();
        let result = if stream_enabled {
            let stream_cb: Option<Box<dyn Fn(hermes_core::StreamChunk) + Send + Sync>> =
                stream_handle.map(|h| {
                    Box::new(move |chunk: hermes_core::StreamChunk| {
                        h.send_chunk(chunk);
                    }) as Box<dyn Fn(hermes_core::StreamChunk) + Send + Sync>
                });
            agent
                .run_stream(messages, Some(tool_schemas), stream_cb)
                .await
        } else {
            agent.run(messages, Some(tool_schemas)).await
        };
        let _ = stream_tx.send(Event::AgentRunComplete {
            result: result.map_err(|e| e.to_string()),
            elapsed_secs: started.elapsed().as_secs_f64(),
        });
    }))
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "run_loop_coverage_gen.rs"]
mod coverage_gen_tui_run_loop;
