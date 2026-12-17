#[test]
fn picker_confirmation_updates_personality_and_keeps_question_answers_as_drafts() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::picker_confirmation_updates_personality_and_keeps_question_answers_as_drafts",
    ) {
        return;
    }
    use crossterm::event::{KeyCode, KeyModifiers};

    let mut app = build_test_app(&hermes_config::hermes_home());
    let mut state = TuiState::default();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    runtime.block_on(async {
        process_modal_confirm(&mut state, &mut app).await.unwrap();
        let descriptions = hermes_agent::builtin_personality_descriptions();
        let (previous, _) = descriptions[1];
        app.switch_personality(previous);
        open_personality_modal(&mut state, &app);
        let modal = state.modal.as_ref().unwrap();
        assert!(matches!(modal.kind, PickerKind::Personality));
        assert_eq!(modal.selected_item().unwrap().value, previous);

        let modal = state.modal.as_mut().unwrap();
        modal.query = "zz-fixture-no-matching-personality".into();
        modal.refresh_filter();
        process_modal_confirm(&mut state, &mut app).await.unwrap();
        assert_eq!(state.status_message, "Nothing selected");
        assert_eq!(app.current_personality.as_deref(), Some(previous));
        let modal = state.modal.as_mut().unwrap();
        modal.query.clear();
        modal.refresh_filter();
        let (selected, _) = descriptions[0];
        state.handle_modal_key(key(KeyCode::Home));
        assert!(matches!(
            state.handle_modal_key(key(KeyCode::Enter)),
            ModalAction::Confirm
        ));
        process_modal_confirm(&mut state, &mut app).await.unwrap();
        assert!(!state.modal_active());
        assert_eq!(app.current_personality.as_deref(), Some(selected));
        assert_eq!(state.status_message, format!("Personality: {selected}"));
        assert_eq!(
            app.ui_messages.last().unwrap().message.content.as_deref(),
            Some(format!("Switched personality to `{selected}`.").as_str())
        );

        let transcript = app.transcript_messages();
        let question =
            parse_interactive_question_request("/ask Pick a drink | Tea | Café :: warm").unwrap();
        open_interactive_question_modal(&mut state, question);
        for code in [KeyCode::Char('9'), KeyCode::Char(' '), KeyCode::F(2)] {
            assert!(matches!(
                state.handle_modal_key(key(code)),
                ModalAction::None
            ));
            let modal = state.modal.as_ref().unwrap();
            assert_eq!(modal.selected_item().unwrap().value, "Tea");
            assert!(modal.query.is_empty());
            assert!(modal.selected_values.is_empty());
        }
        assert!(matches!(
            state.handle_modal_key(key(KeyCode::Char('2'))),
            ModalAction::Confirm
        ));
        process_modal_confirm(&mut state, &mut app).await.unwrap();
        assert!(!state.modal_active());
        assert_eq!(state.input, "Pick a drink\nAnswer: Café");
        assert_eq!(state.cursor_position, state.input.len());
        assert_eq!(
            state.status_message,
            "Interactive answer inserted. Press Enter to send."
        );
        assert_eq!(app.transcript_messages(), transcript);
    });
}

#[cfg(unix)]
#[test]
fn provider_picker_hides_values_and_disconnects_only_the_selected_provider() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::provider_picker_hides_values_and_disconnects_only_the_selected_provider",
    ) {
        return;
    }

    let home = hermes_config::hermes_home();
    assert_eq!(dirs::home_dir().as_deref(), Some(home.as_path()));
    std::env::set_var(
        "AWS_SHARED_CREDENTIALS_FILE",
        home.join("unused-credentials"),
    );
    std::env::set_var("AWS_CONFIG_FILE", home.join("unused-aws-config"));
    std::env::set_var("HERMES_HF_CATALOG_DISABLE_LIVE", "1");
    hermes_intelligence::models_dev::default_client()
        .seed_cache(serde_json::json!({"fixture": {"models": {}}}));
    let mut app = build_test_app(&home);
    app.current_model = "openai:fixture-chat".to_owned();
    let sample = format!("fixture-value-{}", uuid::Uuid::new_v4());
    std::env::set_var("OPENAI_API_KEY", &sample);

    let mut state = TuiState::default();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(open_model_provider_modal(&mut state, &app));
    let modal = state.modal.as_ref().unwrap();
    assert!(matches!(modal.kind, PickerKind::ModelProvider));
    assert_eq!(modal.title, "Select Provider");
    let openai = modal.selected_item().unwrap();
    assert_eq!(openai.value, "openai");
    assert!(openai.detail.contains("models"), "{}", openai.detail);
    assert!(openai.detail.contains("auth:env:OPENAI_API_KEY"));
    let other = modal
        .items
        .iter()
        .find(|item| item.value == "anthropic")
        .unwrap();
    assert!(other.detail.contains("auth:missing"));
    assert!(modal
        .items
        .iter()
        .all(|item| !item.detail.contains(&sample)));

    runtime.block_on(async {
        let token_path = home.join("auth").join("tokens.json");
        let auth_path = hermes_config::paths::auth_json_path();
        assert!(auth_path.starts_with(&home));
        let store = FileTokenStore::new(&token_path).await.unwrap();
        for provider in ["openai", "anthropic"] {
            let fixture = serde_json::from_value(serde_json::json!({
                "provider": provider,
                "access_token": sample.as_str(),
                "token_type": "bearer",
            }))
            .unwrap();
            store.upsert(fixture).await.unwrap();
            assert_eq!(
                crate::auth::save_provider_auth_state(
                    provider,
                    serde_json::json!({
                        "access_token": sample.as_str(),
                    })
                )
                .unwrap(),
                auth_path
            );
        }

        process_modal_disconnect(&mut state, &mut app)
            .await
            .unwrap();
        assert_eq!(
            state.status_message,
            "Disconnected `openai` (vault=true, oauth=true)"
        );
        let reopened = FileTokenStore::new(&token_path).await.unwrap();
        assert_eq!(reopened.list_providers().await, ["anthropic"]);
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(auth_path).unwrap()).unwrap();
        assert!(persisted["providers"].get("openai").is_none());
        assert!(persisted["providers"].get("anthropic").is_some());

        process_modal_disconnect(&mut state, &mut app)
            .await
            .unwrap();
        assert_eq!(
            state.status_message,
            "No stored credential found for `openai` to disconnect"
        );

        let modal = state.modal.as_mut().unwrap();
        modal.query = "fixture-no-provider-matches".into();
        modal.refresh_filter();
        process_modal_disconnect(&mut state, &mut app)
            .await
            .unwrap();
        assert_eq!(state.status_message, "No provider selected");

        open_personality_modal(&mut state, &app);
        process_modal_disconnect(&mut state, &mut app)
            .await
            .unwrap();
        assert_eq!(
            state.status_message,
            "Disconnect is only supported in provider picker"
        );

        state.close_modal();
        state.status_message = "Picker closed".to_owned();
        process_modal_disconnect(&mut state, &mut app)
            .await
            .unwrap();
        assert_eq!(state.status_message, "Picker closed");
    });
}

#[test]
fn model_picker_applies_an_offline_preset_and_preserves_it_on_failure() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::model_picker_applies_an_offline_preset_and_preserves_it_on_failure",
    ) {
        return;
    }

    let mut app = build_test_app(&hermes_config::hermes_home());
    let mut state = TuiState::default();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let preset = |id: &str| PickerItem {
        label: id.to_owned(),
        detail: String::new(),
        value: id.to_owned(),
    };
    runtime.block_on(async {
        open_provider_model_modal(&mut state, &app, "fixture-unknown").await;
        assert_eq!(
            state.status_message,
            "No models available for provider `fixture-unknown`"
        );
        assert!(!state.modal_active());

        state.open_modal(PickerModal::new(
            PickerKind::ModelProvider,
            "Select Provider",
            vec![preset("moa")],
        ));
        process_modal_confirm(&mut state, &mut app).await.unwrap();
        assert_eq!(state.status_message, "Provider selected: moa");
        let modal = state.modal.as_ref().unwrap();
        assert!(
            matches!(&modal.kind, PickerKind::ModelForProvider { provider } if provider == "moa")
        );
        assert_eq!(modal.selected_item().unwrap().value, "default");

        process_modal_confirm(&mut state, &mut app).await.unwrap();
        assert_eq!(app.current_model, "moa:default");
        assert_eq!(state.status_message, "Switched model to moa:default");
        assert!(!state.modal_active());

        state.open_modal(PickerModal::new(
            PickerKind::ModelForProvider {
                provider: "moa".into(),
            },
            "Select moa model",
            vec![preset("fixture-unknown")],
        ));
        process_modal_confirm(&mut state, &mut app).await.unwrap();
        assert_eq!(app.current_model, "moa:default");
        assert!(!state.modal_active());
        assert!(state
            .status_message
            .contains("unsupported MoA preset 'fixture-unknown'"));
        assert!(state.status_message.ends_with("staying on moa:default."));
        assert_eq!(
            app.ui_messages.last().unwrap().message.content.as_deref(),
            Some(state.status_message.as_str())
        );

        // A context warning belongs in the UI, never in the next model prompt.
        app.messages = vec![Message::user("abcd".repeat(140_000))];
        let history = app.messages.clone();
        open_provider_model_modal(&mut state, &app, "moa").await;
        process_modal_confirm(&mut state, &mut app).await.unwrap();
        assert!(state.status_message.contains("Context warning"));
        let notice = format!("Model switched to: moa:default\n{}", state.status_message);
        assert_eq!(
            app.ui_messages.last().unwrap().message.content.as_deref(),
            Some(notice.as_str())
        );
        assert_eq!(app.messages, history);
    });
}

fn pending_test_turn() -> TuiState {
    TuiState {
        processing: true,
        awaiting_run_complete: true,
        stream_buffer: "partial fixture response".into(),
        stream_muted: true,
        stream_needs_break: true,
        active_tools: vec!["fixture tool".into()],
        ..TuiState::default()
    }
}

#[test]
fn completion_events_persist_final_messages_and_clear_processing_state() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::completion_events_persist_final_messages_and_clear_processing_state",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    let path = app
        .state_root
        .join("sessions")
        .join(format!("{}.json", app.session_id));
    for (interrupted, answer, activity) in [
        (
            false,
            "fixture early stop",
            "run stopped before natural finish",
        ),
        (
            true,
            "fixture interrupted",
            "run finished in 1.25s (total_turns=2)",
        ),
    ] {
        app.ui_messages.clear();
        let mut state = pending_test_turn();
        let messages = vec![
            Message::user("fixture question"),
            Message::assistant(answer),
        ];
        assert!(process_stream_lane_event(
            &mut app,
            &mut state,
            Event::AgentRunComplete {
                result: Ok(AgentResult {
                    messages: messages.clone(),
                    total_turns: 2,
                    interrupted,
                    ..AgentResult::default()
                }),
                elapsed_secs: 1.25,
            },
        ));
        assert_eq!(app.messages, messages);
        assert_eq!(app.ui_messages.len(), usize::from(interrupted));
        if interrupted {
            assert_eq!(
                app.ui_messages[0].message.content.as_deref(),
                Some("[Agent execution interrupted]")
            );
        }
        assert!(state
            .recent_activity
            .iter()
            .any(|line| line.ends_with(activity)));
        assert_turn_cleared(&state);
        let snapshot: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let persisted = snapshot["messages"].as_array().unwrap();
        assert_eq!(persisted.len(), 2);
        assert_eq!(persisted[0]["role"], "User");
        assert_eq!(persisted[0]["content"], "fixture question");
        assert_eq!(persisted[1]["role"], "Assistant");
        assert_eq!(persisted[1]["content"], answer);
    }

    let mut completed = Box::new(app.clone());
    completed.push_ui_assistant("confirmed managed turn");
    let mut state = pending_test_turn();
    assert!(process_stream_lane_event(
        &mut app,
        &mut state,
        Event::ManagedAppRunComplete {
            result: Ok(completed),
            elapsed_secs: 0.5
        },
    ));
    assert_turn_cleared(&state);
    assert_eq!(
        app.ui_messages.last().unwrap().message.content.as_deref(),
        Some("confirmed managed turn")
    );
    assert!(state
        .recent_activity
        .iter()
        .any(|line| line.ends_with("managed run finished in 0.50s")));

    let messages = app.messages.clone();
    for (event, expected) in [
        (
            Event::AgentRunComplete {
                result: Err("fixture agent failure".into()),
                elapsed_secs: 0.25,
            },
            "Error: fixture agent failure",
        ),
        (
            Event::ManagedAppRunComplete {
                result: Err("fixture managed failure".into()),
                elapsed_secs: 0.25,
            },
            "Error: fixture managed failure",
        ),
    ] {
        let mut state = pending_test_turn();
        let previous_ui_count = app.ui_messages.len();
        assert!(process_stream_lane_event(&mut app, &mut state, event));
        assert_turn_cleared(&state);
        assert_eq!(state.status_message, expected);
        assert_eq!(app.ui_messages.len(), previous_ui_count + 1);
        assert_eq!(
            app.ui_messages.last().unwrap().message.content.as_deref(),
            Some(expected)
        );
        assert_eq!(app.messages, messages);
    }
}

fn assert_turn_cleared(state: &TuiState) {
    assert!(!state.processing);
    assert!(!state.awaiting_run_complete);
    assert!(state.stream_buffer.is_empty());
    assert!(!state.stream_muted);
    assert!(!state.stream_needs_break);
    assert!(state.active_tools.is_empty());
}

#[test]
fn completed_turn_keeps_the_answer_and_cost_notice_when_autosave_fails() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::completed_turn_keeps_the_answer_and_cost_notice_when_autosave_fails",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    let blocked = app.state_root.join("blocked");
    std::fs::write(&blocked, "keep").unwrap();
    app.state_root = blocked.clone();
    let mut state = pending_test_turn();
    let messages = vec![
        Message::user("fixture question"),
        Message::assistant("completed answer"),
        Message::system("Cost guard tripped at the fixture limit"),
    ];
    assert!(process_stream_lane_event(
        &mut app,
        &mut state,
        Event::AgentRunComplete {
            result: Ok(AgentResult {
                messages: messages.clone(),
                finished_naturally: false,
                ..AgentResult::default()
            }),
            elapsed_secs: 0.25,
        },
    ));
    assert_turn_cleared(&state);
    assert_eq!(app.messages, messages);
    assert_eq!(std::fs::read_to_string(blocked).unwrap(), "keep");
    assert!(state
        .recent_activity
        .iter()
        .any(|line| line.contains("autosave skipped")));
    assert_eq!(
        app.ui_messages.last().unwrap().message.content.as_deref(),
        Some("[Cost guard tripped at the fixture limit]")
    );
}

#[test]
fn interruption_flushes_partial_text_and_surfaces_snapshot_failure() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::interruption_flushes_partial_text_and_surfaces_snapshot_failure",
    ) {
        return;
    }
    let home = hermes_config::hermes_home();
    let mut app = build_test_app(&home);
    let mut state = pending_test_turn();
    app.messages = vec![Message::user("fixture question")];
    finalize_interrupted_tui_session(&mut app, &mut state, "fixture");
    assert!(!state.awaiting_run_complete);
    assert!(state
        .recent_activity
        .iter()
        .any(|line| line.ends_with("interrupted session snapshot flushed")));
    let path = app
        .state_root
        .join("sessions")
        .join(format!("{}.json", app.session_id));
    let snapshot: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(snapshot["messages"][0]["content"], "fixture question");
    assert_eq!(
        snapshot["messages"][1]["content"],
        "partial fixture response"
    );

    let blocked = home.join("fixture-file");
    std::fs::write(&blocked, "not a directory").unwrap();
    app.state_root = blocked;
    state = pending_test_turn();
    state.stream_buffer = " ".into();
    finalize_interrupted_tui_session(&mut app, &mut state, "fixture");
    assert!(!state.awaiting_run_complete);
    assert_eq!(app.messages.len(), 2);
    assert!(state
        .recent_activity
        .iter()
        .any(|line| line.contains("interrupted autosave skipped")));
}

#[test]
fn tui_state_and_run_loop_helpers_cover_remaining_branches() {
    use crossterm::event::{KeyCode, KeyModifiers};
    let dir = tempfile::tempdir().unwrap();
    let mut app = build_test_app(dir.path());
    let mut state = TuiState {
        sticky_prompt: "stale".to_string(),
        ..Default::default()
    };

    // state.rs:446 — empty transcript clears sticky_prompt.
    state.refresh_sticky_prompt(&app);
    assert!(state.sticky_prompt.is_empty());

    // state.rs:879 — Tab in Command mode cycles completions (and no-ops when empty).
    state.mode = InputMode::Command;
    state.completions = vec!["/help".to_string(), "/model".to_string()];
    assert!(!state.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &mut app));
    assert_eq!(state.input, "/help");
    assert_eq!(state.cursor_position, 5);
    state.completions.clear();
    assert!(!state.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &mut app));

    // modal_runtime.rs:810 — activity event without message field.
    let no_msg = stream_chunk_event(None, serde_json::json!({"kind": "activity"}), None);
    let _ = process_stream_lane_event(&mut app, &mut state, no_msg);

    // run_loop.rs helpers: finish_tui_quit, dispatch_modal_action, try_handle_tui_slash_command,
    // and drain_stream_lane_events with zero budget.
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        state.processing = true;
        let mut task = Some(tokio::spawn(std::future::pending::<()>()));
        assert!(!maybe_finish_tui_quit(None, &mut app, &mut state, &mut task).await);
        assert!(app.running);
        assert!(maybe_finish_tui_quit(Some("tui_quit"), &mut app, &mut state, &mut task).await);
        assert!(!app.running);
        assert!(task.is_none());

        dispatch_modal_action(ModalAction::DisconnectProvider, &mut app, &mut state)
            .await
            .unwrap();
        assert!(try_handle_tui_slash_command(&mut app, &mut state, "/timestamps status").await);
        assert!(!try_handle_tui_slash_command(&mut app, &mut state, "/model unknown-xyz").await);
        assert!(!try_handle_tui_slash_command(&mut app, &mut state, "/model a b").await);
        // Aliases resolve before the curated table is consulted.
        for (arg, provider) in [
            ("together", Some("together")),
            ("TogetherAI", Some("together")),
            ("reka-ai", Some("reka")),
            ("bf16", Some("bf16")),
            ("bf16.ai", Some("bf16")),
            ("BF16-AI", Some("bf16")),
            ("unknown-xyz", None),
        ] {
            assert_eq!(model_command_provider(arg).as_deref(), provider, "{arg}");
        }
        assert!(!try_handle_tui_slash_command(&mut app, &mut state, "plain text").await);
    });

    let (tx, mut rx) = mpsc::unbounded_channel();
    let chunk = || stream_chunk_event(Some("hi"), serde_json::json!({}), None);
    tx.send(chunk()).unwrap();
    tx.send(chunk()).unwrap();
    let (completed, redraw) =
        drain_stream_lane_events(&mut app, &mut state, &mut rx, chunk(), 4, Duration::ZERO);
    assert!(!completed);
    assert!(redraw);
}
