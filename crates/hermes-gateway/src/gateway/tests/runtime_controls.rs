use super::*;

#[tokio::test]
async fn gateway_undo_and_rollback_invoke_session_rewind_handler() {
    let replies = Arc::new(Mutex::new(Vec::new()));
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm = DmManager::with_pair_behavior();
    dm.authorize_user("rewind-user");
    let gateway = Gateway::new(sessions.clone(), dm, GatewayConfig::default());
    gateway
        .register_adapter(
            "test",
            Arc::new(TestAdapter {
                messages: replies.clone(),
            }),
        )
        .await;
    gateway
        .set_message_handler(Arc::new(|_| Box::pin(async { Ok("ok reply".into()) })))
        .await;
    let calls = Arc::new(Mutex::new(Vec::<SessionRewindRequest>::new()));
    let calls_cb = calls.clone();
    gateway
        .set_session_rewind_handler(Arc::new(move |req| {
            calls_cb.lock().unwrap().push(req);
            Ok(true)
        }))
        .await;

    let mut incoming = IncomingMessage {
        platform: "test".into(),
        chat_id: "rewind-chat".into(),
        user_id: "rewind-user".into(),
        text: "first turn".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    gateway.route_message(&incoming).await.unwrap();
    incoming.text = "second turn".into();
    gateway.route_message(&incoming).await.unwrap();
    incoming.text = "/undo".into();
    gateway.route_message(&incoming).await.unwrap();
    incoming.text = "/rollback 1".into();
    gateway.route_message(&incoming).await.unwrap();
    {
        let seen = calls.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].expected_active_user_turns, 2);
        assert_eq!(
            seen[0].expected_target_content.as_deref(),
            Some("second turn")
        );
        assert_eq!(seen[1].expected_active_user_turns, 1);
        assert_eq!(
            seen[1].expected_target_content.as_deref(),
            Some("first turn")
        );
    }

    // Stale generation on /rollback and /undo returns Ok(true) without invoking rewind.
    let key = sessions.compose_session_key("test", "rewind-chat", "rewind-user");
    let stale_gen = sessions
        .admit_session("test", "stale-gen-chat", "rewind-user", None)
        .await
        .unwrap()
        .generation;
    assert!(gateway
        .apply_command_result(
            &incoming,
            &key,
            GatewayCommandResult::Rollback { steps: 1 },
            None,
            Some(stale_gen.clone()),
        )
        .await
        .unwrap());
    assert!(gateway
        .apply_command_result(
            &incoming,
            &key,
            GatewayCommandResult::Undo,
            None,
            Some(stale_gen),
        )
        .await
        .unwrap());
}

#[tokio::test]
async fn gateway_retry_and_undo_preserve_earlier_turns() {
    let replies = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm = DmManager::with_pair_behavior();
    dm.authorize_user("fixture-user");
    let gateway = Gateway::new(sessions.clone(), dm, GatewayConfig::default());
    gateway
        .register_adapter(
            "test",
            Arc::new(TestAdapter {
                messages: replies.clone(),
            }),
        )
        .await;
    let captured = requests.clone();
    gateway
        .set_message_handler(Arc::new(move |messages| {
            let captured = captured.clone();
            Box::pin(async move {
                let visible = messages
                    .into_iter()
                    .filter(|message| {
                        matches!(message.role, MessageRole::User | MessageRole::Assistant)
                    })
                    .map(|message| message.content.unwrap_or_default())
                    .collect::<Vec<_>>();
                let mut requests = captured.lock().unwrap();
                requests.push(visible);
                Ok(format!("Fixture reply {}", requests.len()))
            })
        }))
        .await;
    let mut incoming = IncomingMessage {
        platform: "test".into(),
        chat_id: "fixture-chat".into(),
        user_id: "fixture-user".into(),
        text: String::new(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    let key = sessions.compose_session_key("test", "fixture-chat", "fixture-user");
    for (command, reply, expected_messages, last_reply) in [
        ("/retry", "No previous message to retry.", 0, None),
        (
            "First fixture question",
            "Fixture reply 1",
            2,
            Some("Fixture reply 1"),
        ),
        (
            "Second fixture question",
            "Fixture reply 2",
            4,
            Some("Fixture reply 2"),
        ),
        ("/retry", "Fixture reply 3", 4, Some("Fixture reply 3")),
        ("/undo", "Removed 2 message(s)", 2, Some("Fixture reply 1")),
        ("/undo", "Removed 2 message(s)", 0, None),
        ("/undo", "Nothing to undo.", 0, None),
    ] {
        let sent_before = replies.lock().unwrap().len();
        incoming.text = command.into();
        gateway.route_message(&incoming).await.unwrap();
        let messages = sessions.get_messages(&key).await;
        assert_eq!(messages.len(), expected_messages, "{command}");
        assert_eq!(
            messages
                .last()
                .and_then(|message| message.content.as_deref()),
            last_reply,
            "{command}"
        );
        if expected_messages > 0 {
            assert_eq!(messages[0].role, MessageRole::User);
            assert_eq!(
                messages[0].content.as_deref(),
                Some("First fixture question")
            );
            assert_eq!(messages[1].role, MessageRole::Assistant);
            assert_eq!(messages[1].content.as_deref(), Some("Fixture reply 1"));
        }
        let sent = replies.lock().unwrap();
        assert!(
            sent[sent_before..]
                .iter()
                .any(|(chat, text)| chat == "fixture-chat" && text.contains(reply)),
            "{command}: {sent:?}"
        );
    }
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0], ["First fixture question"]);
    let expected = [
        "First fixture question",
        "Fixture reply 1",
        "Second fixture question",
    ];
    assert_eq!(requests[1], expected);
    assert_eq!(requests[2], expected);
}

#[tokio::test]
async fn gateway_runtime_state_is_injected_into_agent_messages() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("test", adapter).await;
    gw.set_message_handler(Arc::new(|messages| {
        Box::pin(async move {
            let hint = messages
                .iter()
                .find(|m| {
                    m.role == MessageRole::System
                        && m.content
                            .as_deref()
                            .unwrap_or("")
                            .contains("[gateway_runtime]")
                })
                .and_then(|m| m.content.clone())
                .unwrap_or_else(|| "no-runtime-hints".to_string());
            Ok(hint)
        })
    }))
    .await;

    let configured_model = format!("dynamic-runtime-model-{}", std::process::id());
    let set_provider = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: "/provider openai".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&set_provider).await.is_ok());

    let set_model = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: format!("/model {configured_model}"),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&set_model).await.is_ok());

    let set_profile = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: "/profile prod".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&set_profile).await.is_ok());

    let set_branch = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: "/branch feature/parity".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&set_branch).await.is_ok());

    let set_fast = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: "/fast".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&set_fast).await.is_ok());

    let normal = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: "hello".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&normal).await.is_ok());

    let msgs = sent.lock().unwrap();
    let echoed = msgs
        .iter()
        .rev()
        .find_map(|(_, text)| {
            if text.contains("[gateway_runtime]") {
                Some(text.clone())
            } else {
                None
            }
        })
        .expect("runtime hint response should exist");

    assert!(echoed.contains(&format!("model={configured_model}")));
    assert!(!echoed.contains("gpt-4o"));
    assert!(echoed.contains("provider=openai"));
    assert!(echoed.contains("profile=prod"));
    assert!(echoed.contains("branch=feature/parity"));
    assert!(echoed.contains("service_tier=priority"));
}

#[tokio::test]
async fn gateway_metadata_commands_are_scoped_to_the_addressed_session() {
    let missing_home = format!("fixture-missing-home-{}", uuid::Uuid::new_v4());
    assert!(!std::path::Path::new(&missing_home).exists());
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm = DmManager::with_pair_behavior();
    dm.authorize_user("user1");
    let gateway = Gateway::new(sessions.clone(), dm, GatewayConfig::default());
    let replies = Arc::new(Mutex::new(Vec::new()));
    gateway
        .register_adapter(
            "test",
            Arc::new(TestAdapter {
                messages: replies.clone(),
            }),
        )
        .await;

    let invalid_home = format!("/sethome {missing_home}");
    let cases = [
        (
            "chat2",
            "/title Coast notes",
            "Session title set to: Coast notes",
        ),
        (
            "chat2",
            "/persona analyst",
            "Personality switched to: analyst",
        ),
        ("chat2", "/sethome ..", "Home directory set to:"),
        ("chat1", "/title", "No explicit title set"),
        (
            "chat1",
            "/title Field notes",
            "Session title set to: Field notes",
        ),
        ("chat1", "/title", "Current session title: Field notes"),
        ("chat2", "/title", "Current session title: Coast notes"),
        (
            "chat1",
            "/persona writer",
            "Personality switched to: writer",
        ),
        ("chat1", "/sethome .", "Home directory set to:"),
        (
            "chat1",
            invalid_home.as_str(),
            "Path not found or not a directory",
        ),
    ];
    for (chat_id, text, _) in cases {
        gateway
            .route_message(&IncomingMessage {
                chat_id: chat_id.into(),
                ..test_incoming(text)
            })
            .await
            .unwrap();
    }
    let primary = sessions.compose_session_key("test", "chat1", "user1");
    let other = sessions.compose_session_key("test", "chat2", "user1");
    assert_eq!(
        sessions.get_title(&primary).await.as_deref(),
        Some("Field notes")
    );
    assert_eq!(
        sessions.get_title(&other).await.as_deref(),
        Some("Coast notes")
    );
    let runtime = gateway.runtime_state.read().await;
    let selected = runtime.get(&primary).unwrap();
    assert_eq!(selected.personality.as_deref(), Some("writer"));
    assert_eq!(selected.home.as_deref(), Some("."));
    let unaffected = runtime.get(&other).unwrap();
    assert_eq!(unaffected.personality.as_deref(), Some("analyst"));
    assert_eq!(unaffected.home.as_deref(), Some(".."));

    let replies = replies.lock().unwrap();
    assert_eq!(replies.len(), cases.len());
    for ((chat_id, reply), (expected_chat, _, expected_reply)) in replies.iter().zip(cases) {
        assert_eq!(chat_id, expected_chat);
        assert!(reply.contains(expected_reply), "{reply}");
    }
}

#[tokio::test]
async fn gateway_routes_version_and_keeps_budgets_in_the_addressed_session() {
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm = DmManager::with_pair_behavior();
    dm.authorize_user("user1");
    let gateway = Gateway::new(sessions, dm, GatewayConfig::default());
    let replies = Arc::new(Mutex::new(Vec::new()));
    gateway
        .register_adapter(
            "test",
            Arc::new(TestAdapter {
                messages: replies.clone(),
            }),
        )
        .await;

    let version = hermes_core::version::version_label();
    let cases = [
        ("chat1", "/version", version.as_str()),
        ("chat1", "/budget", "No usage budget set"),
        ("chat1", "/budget 2.5", "Usage budget set to 2.5000"),
        (
            "chat1",
            "/budget -1",
            "amount must be a non-negative number",
        ),
        ("chat2", "/budget", "No usage budget set"),
        ("chat1", "/budget", "Current usage budget: 2.5000"),
    ];
    for (chat_id, command, _) in cases {
        gateway
            .route_message(&IncomingMessage {
                chat_id: chat_id.into(),
                ..test_incoming(command)
            })
            .await
            .unwrap();
    }

    let replies = replies.lock().unwrap();
    assert_eq!(replies.len(), cases.len());
    for ((chat_id, message), (expected_chat, command, expected_text)) in replies.iter().zip(cases) {
        assert_eq!(chat_id, expected_chat, "{command}");
        assert!(message.contains(expected_text), "{command}: {message}");
    }
}

#[tokio::test]
async fn gateway_model_switch_persists_default_and_applies_to_new_sessions() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = tmp.path().join("config.yaml");
    std::fs::write(
        &config_path,
        "model: {provider: nous, default: first, api_key_env: OLD_ROUTE}\n\
         model_switch: {persist_switch_by_default: true}\n\
         future_option: {keep: true}\n",
    )
    .unwrap();

    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });
    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    dm_manager.authorize_user("user2");
    let cfg = GatewayConfig {
        model: Some("nous:nousresearch/hermes-4-70b".to_string()),
        model_switch_config_path: Some(config_path.to_string_lossy().to_string()),
        ..GatewayConfig::default()
    };
    let gw = Gateway::new(session_mgr, dm_manager, cfg);
    gw.register_adapter("test", adapter).await;
    gw.set_message_handler_with_context(Arc::new(|_messages, ctx| {
        Box::pin(async move { Ok(format!("ctx model={:?}", ctx.model)) })
    }))
    .await;

    let switch = test_incoming("/model openrouter:zai/glm-5.2");
    assert!(gw.route_message(&switch).await.is_ok());
    let disk = hermes_config::load_user_config_file(&config_path).unwrap();
    assert_eq!(disk.model.as_deref(), Some("openrouter:zai/glm-5.2"));
    let text = std::fs::read_to_string(&config_path).unwrap();
    let yaml: serde_yaml::Value = serde_yaml::from_str(&text).unwrap();
    assert_eq!(yaml["future_option"]["keep"], true);
    assert_eq!(yaml["model"]["provider"], "openrouter");
    assert!(yaml["model"].get("api_key_env").is_none());

    let new_session_message = IncomingMessage {
        chat_id: "chat2".into(),
        user_id: "user2".into(),
        ..test_incoming("hello from a fresh gateway session")
    };
    assert!(gw.route_message(&new_session_message).await.is_ok());

    let msgs = sent.lock().unwrap();
    assert!(msgs.iter().any(|(_, text)| text.contains("Saved to")));
    assert!(msgs
        .iter()
        .any(|(_, text)| text.contains("ctx model=Some(\"openrouter:zai/glm-5.2\")")));
}

async fn gateway_with_recorded_replies(config: GatewayConfig) -> (Gateway, Arc<TestAdapter>) {
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gateway = Gateway::new(
        Arc::new(SessionManager::new(SessionConfig::default())),
        dm_manager,
        config,
    );
    let adapter = Arc::new(TestAdapter {
        messages: Default::default(),
    });
    gateway.register_adapter("test", adapter.clone()).await;
    (gateway, adapter)
}

/// A message in a chat of its own: a mute in another test's home must not
/// drop the `test_incoming` messages of tests that run alongside it.
fn in_muted_chat(text: &str) -> IncomingMessage {
    IncomingMessage {
        chat_id: "mute-chat".into(),
        ..test_incoming(text)
    }
}

#[tokio::test]
async fn gateway_mute_drops_chat_messages_until_unmuted() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HermesHomeEnvGuard::set(tmp.path());
    let (gateway, adapter) = gateway_with_recorded_replies(GatewayConfig::default()).await;

    // Telegram joins one user's quick texts into one message: one that starts
    // as ordinary text is dropped whole, `/mute` inside it included.
    for text in [
        "/mute 2h",
        "hello while muted",
        "hello\n/mute",
        "/mute nonsense",
        "/mute",
    ] {
        gateway.route_message(&in_muted_chat(text)).await.unwrap();
    }

    let replies: Vec<String> = adapter
        .messages
        .lock()
        .unwrap()
        .iter()
        .map(|(_, text)| text.clone())
        .collect();
    assert_eq!(
        replies.len(),
        3,
        "the muted message gets no reply: {replies:?}"
    );
    assert!(replies[0].starts_with("🔇 Muted for 2h 0m."), "{replies:?}");
    assert!(
        replies[1].starts_with("Usage: `/mute [duration]`"),
        "{replies:?}"
    );
    assert!(replies[2].starts_with("🔊 Unmuted"), "{replies:?}");
    let key = gateway
        .session_manager
        .compose_session_key("test", "mute-chat", "user1");
    assert!(gateway.session_manager.get_messages(&key).await.is_empty());
}

#[tokio::test]
async fn gateway_mute_keeps_follow_ups_queued_before_it() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HermesHomeEnvGuard::set(tmp.path());
    let (gateway, adapter) = gateway_with_recorded_replies(GatewayConfig::default()).await;
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
    let release_rx = Arc::new(tokio::sync::Mutex::new(Some(release_rx)));
    let recorded = calls.clone();
    gateway
        .set_message_handler(Arc::new(move |messages| {
            let calls = recorded.clone();
            let entered = entered_tx.clone();
            let release = release_rx.clone();
            Box::pin(async move {
                let latest = messages
                    .iter()
                    .rev()
                    .find_map(|m| (m.role == MessageRole::User).then(|| m.content.clone()))
                    .flatten()
                    .unwrap_or_default();
                calls.lock().unwrap().push(latest.clone());
                let first_turn = entered.lock().unwrap().take();
                if let Some(tx) = first_turn {
                    let _ = tx.send(());
                    if let Some(rx) = release.lock().await.take() {
                        let _ = rx.await;
                    }
                }
                Ok(format!("reply:{latest}"))
            })
        }))
        .await;

    // Both follow-ups are acknowledged whilst the first turn runs, then the
    // chat is muted before they drain.
    let follow_ups = async {
        entered_rx.await.unwrap();
        for text in ["/queue second", "third", "/mute"] {
            gateway.route_message(&in_muted_chat(text)).await.unwrap();
        }
        release_tx.send(()).unwrap();
    };
    let first = in_muted_chat("first");
    let (routed, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(gateway.route_message(&first), follow_ups)
    })
    .await
    .unwrap();
    routed.unwrap();

    let calls = calls.lock().unwrap().join(" | ");
    let replies = format!("{:?}", adapter.messages.lock().unwrap());
    assert!(
        calls.contains("second") && calls.contains("third"),
        "{calls}"
    );
    assert!(replies.contains("🔇 Muted."), "{replies}");
}

#[tokio::test]
async fn gateway_mute_silences_the_pairing_challenge_in_a_muted_dm() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HermesHomeEnvGuard::set(tmp.path());
    let (gateway, adapter) = gateway_with_recorded_replies(GatewayConfig::default()).await;
    let muted = crate::chat_mute::chat_key("test", "muted-dm");
    crate::chat_mute::set_mute(tmp.path(), &muted, None, 0.0).unwrap();

    // An unpaired sender: the open DM gets the pairing challenge, the muted
    // DM gets nothing.
    for chat_id in ["muted-dm", "open-dm"] {
        let incoming = IncomingMessage {
            chat_id: chat_id.into(),
            user_id: "stranger".into(),
            ..test_incoming("hello")
        };
        gateway.route_message(&incoming).await.unwrap();
    }

    let chats: Vec<String> = adapter
        .messages
        .lock()
        .unwrap()
        .iter()
        .map(|(chat, _)| chat.clone())
        .collect();
    assert_eq!(chats, ["open-dm"]);
}

#[tokio::test]
async fn gateway_mute_keeps_a_dropped_message_suppressed_after_unmute() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HermesHomeEnvGuard::set(tmp.path());
    let (gateway, adapter) = gateway_with_recorded_replies(GatewayConfig::default()).await;
    let dropped = IncomingMessage {
        message_id: Some("m1".into()),
        ..in_muted_chat("hello")
    };

    // The redelivery after the unmute would reach the absent message handler
    // and fail the route.
    for incoming in [
        &in_muted_chat("/mute"),
        &dropped,
        &in_muted_chat("/mute"),
        &dropped,
    ] {
        gateway.route_message(incoming).await.unwrap();
    }
    assert_eq!(adapter.messages.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn gateway_quick_alias_routes_to_builtin_command() {
    let mut config = GatewayConfig::default();
    config.quick_commands.insert(
        "stat".into(),
        QuickCommandConfig {
            kind: "alias".into(),
            target: Some("/status".into()),
            ..Default::default()
        },
    );
    let (gateway, adapter) = gateway_with_recorded_replies(config).await;

    gateway
        .route_message(&test_incoming("/stat"))
        .await
        .unwrap();

    let replies = adapter.messages.lock().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].0, "chat1");
    assert!(replies[0].1.contains("Status information"));
}

#[tokio::test]
async fn cancelled_global_request_cannot_overtake_the_next_default() {
    use futures::FutureExt;

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.yaml");
    std::fs::write(&path, "model: local:first\n").unwrap();
    let lock = std::fs::File::create(tmp.path().join("config.yaml.lock")).unwrap();
    lock.try_lock().unwrap();
    let (gw, _) = gateway_with_recorded_replies(GatewayConfig {
        model: Some("local:first".into()),
        model_switch_config_path: Some(path.to_string_lossy().into_owned()),
        ..GatewayConfig::default()
    })
    .await;
    // With the writer free and the file locked, one poll hands the permit to
    // the blocking writer. Dropping the pending request cancels only the caller.
    assert!(gw
        .persist_gateway_default_model_to_config("local:second")
        .now_or_never()
        .is_none());
    assert!(gw.model_writer.try_lock().is_err());
    assert_eq!(
        gw.default_model.try_read().unwrap().as_deref(),
        Some("local:first")
    );
    drop(lock);
    let reply = gw
        .persist_gateway_default_model_to_config("local:third")
        .await;
    assert!(reply.contains("Saved to"), "{reply}");
    let disk = hermes_config::load_user_config_file(&path).unwrap();
    assert_eq!(disk.model.as_deref(), Some("local:third"));
    assert_eq!(
        gw.default_model.read().await.as_deref(),
        Some("local:third")
    );
}

#[tokio::test]
async fn rejected_model_edit_keeps_the_default_and_does_not_echo_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.yaml");
    let input = "model: [private-sentinel]\n";
    std::fs::write(&path, input).unwrap();
    let (gw, adapter) = gateway_with_recorded_replies(GatewayConfig {
        model: Some("local:first".into()),
        model_switch_config_path: Some(path.to_string_lossy().into_owned()),
        ..GatewayConfig::default()
    })
    .await;
    gw.route_message(&test_incoming("/model local:second --global"))
        .await
        .unwrap();
    let current = gw.default_model.read().await.clone();
    assert_eq!(current.as_deref(), Some("local:first"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), input);
    let replies = adapter.messages.lock().unwrap();
    assert!(replies[0].1.contains("Session only"));
    assert!(!replies[0].1.contains("private-sentinel"));
}

#[tokio::test]
async fn gateway_model_switch_remains_active_without_a_config_save() {
    let tmp = tempfile::tempdir().unwrap();
    let invalid_config = tmp.path().join("config.yaml");
    let invalid_yaml = b"model: [\n";
    std::fs::write(&invalid_config, invalid_yaml).unwrap();

    for (config_path, notice) in [
        (None, "no config path was configured"),
        (
            Some(invalid_config.to_string_lossy().into_owned()),
            "Config save failed",
        ),
    ] {
        let cfg = GatewayConfig {
            model_switch_config_path: config_path,
            model_switch_preflight_warning: false,
            ..GatewayConfig::default()
        };
        let (gw, adapter) = gateway_with_recorded_replies(cfg).await;

        gw.route_message(&test_incoming("/model fixture-model --refresh"))
            .await
            .unwrap();

        assert_eq!(
            gw.default_model.read().await.as_deref(),
            Some("fixture-model")
        );
        let sent = adapter.messages.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].1.contains(notice), "{:?}", sent[0].1);
        assert!(sent[0].1.contains("Refresh flag accepted"));
    }
    assert_eq!(
        std::fs::read(invalid_config).unwrap().as_slice(),
        invalid_yaml
    );
}

#[tokio::test]
async fn gateway_model_switch_session_scope_does_not_persist_and_warns_on_large_context() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = tmp.path().join("config.yaml");
    std::fs::write(
        &config_path,
        "model: nous:nousresearch/hermes-4-70b\nmodel_switch:\n  persist_switch_by_default: true\n",
    )
    .unwrap();

    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });
    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let session_key = session_mgr.compose_session_key("test", "chat1", "user1");
    session_mgr
        .get_or_create_session("test", "chat1", "user1")
        .await;
    session_mgr
        .add_message(&session_key, Message::user("large-context ".repeat(40_000)))
        .await;
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let cfg = GatewayConfig {
        model: Some("nous:nousresearch/hermes-4-70b".to_string()),
        model_switch_config_path: Some(config_path.to_string_lossy().to_string()),
        ..GatewayConfig::default()
    };
    let gw = Gateway::new(session_mgr, dm_manager, cfg);
    gw.register_adapter("test", adapter).await;

    let switch = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: "/model compact-runtime-model --global --session".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&switch).await.is_ok());

    let disk = hermes_config::load_user_config_file(&config_path).unwrap();
    assert_eq!(
        disk.model.as_deref(),
        Some("nous:nousresearch/hermes-4-70b")
    );
    let msgs = sent.lock().unwrap();
    let reply = msgs
        .iter()
        .find_map(|(_, text)| {
            text.contains("compact-runtime-model")
                .then_some(text.clone())
        })
        .expect("model switch reply should exist");
    assert!(reply.contains("Session only"));
    assert!(reply.contains("Context warning"));
    assert!(reply.contains("preflight compression"));
}

#[tokio::test]
async fn gateway_model_switch_does_not_inject_mid_history_system_marker() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });
    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let session_key = session_mgr.compose_session_key("test", "chat-model-role", "user1");
    session_mgr
        .get_or_create_session("test", "chat-model-role", "user1")
        .await;
    session_mgr
        .add_message(&session_key, Message::user("hello before switch"))
        .await;
    session_mgr
        .add_message(&session_key, Message::assistant("assistant before switch"))
        .await;
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(
        session_mgr.clone(),
        dm_manager,
        GatewayConfig {
            model: Some("dynamic".to_string()),
            ..GatewayConfig::default()
        },
    );
    gw.register_adapter("test", adapter).await;

    let switch = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat-model-role".into(),
        user_id: "user1".into(),
        text: "/model qwen3.6-35b --provider vllm --session".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&switch).await.is_ok());

    let messages = session_mgr.get_messages(&session_key).await;
    assert_eq!(messages.len(), 2);
    assert!(
        messages.iter().all(|message| message.role != MessageRole::System),
        "Rust gateway must not inject a mid-conversation system marker after /model; strict providers reject that shape"
    );
}

#[tokio::test]
async fn gateway_verbose_command_is_config_gated_and_cycles_tool_progress() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("telegram", adapter.clone()).await;

    let verbose = IncomingMessage {
        platform: "telegram".into(),
        chat_id: "chat-verbose".into(),
        user_id: "user1".into(),
        text: "/verbose".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&verbose).await.is_ok());
    assert!(sent
        .lock()
        .unwrap()
        .last()
        .expect("disabled reply")
        .1
        .contains("tool_progress_command"));

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let mut cfg = GatewayConfig::default();
    cfg.display.tool_progress_command = true;
    cfg.display.tool_progress = Some("all".to_string());
    let gw = Gateway::new(session_mgr, dm_manager, cfg);
    gw.register_adapter("telegram", adapter.clone()).await;

    assert!(gw.route_message(&verbose).await.is_ok());
    let first = sent
        .lock()
        .unwrap()
        .last()
        .expect("verbose reply")
        .1
        .clone();
    assert!(first.contains("telegram"));
    assert!(first.contains("VERBOSE"));

    let session_key = gw
        .session_manager
        .compose_session_key("telegram", "chat-verbose", "user1");
    let states = gw.runtime_state.read().await;
    let state = states.get(&session_key).expect("runtime state");
    assert_eq!(state.tool_progress.as_deref(), Some("verbose"));
    assert!(state.verbose);
    drop(states);

    assert!(gw.route_message(&verbose).await.is_ok());
    let second = sent.lock().unwrap().last().expect("off reply").1.clone();
    assert!(second.contains("OFF"));
}

#[tokio::test]
async fn gateway_new_clears_yolo_only_for_target_session() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.add_admin("user1");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("test", adapter).await;

    let session_key_1 = gw
        .session_manager
        .compose_session_key("test", "chat-yolo-new-1", "user1");
    let session_key_2 = gw
        .session_manager
        .compose_session_key("test", "chat-yolo-new-2", "user1");
    hermes_tools::approval::clear_session(&session_key_1);
    hermes_tools::approval::clear_session(&session_key_2);
    hermes_tools::approval::approve_session(&session_key_1, "recursive delete");
    hermes_tools::approval::approve_session(&session_key_2, "recursive delete");

    let yolo_chat1 = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat-yolo-new-1".into(),
        user_id: "user1".into(),
        text: "/yolo".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&yolo_chat1).await.is_ok());

    let yolo_chat2 = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat-yolo-new-2".into(),
        user_id: "user1".into(),
        text: "/yolo".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&yolo_chat2).await.is_ok());

    assert!(hermes_tools::approval::is_session_yolo_enabled(
        &session_key_1
    ));
    assert!(hermes_tools::approval::is_session_yolo_enabled(
        &session_key_2
    ));
    assert!(hermes_tools::approval::is_approved(
        &session_key_1,
        "recursive delete"
    ));
    assert!(hermes_tools::approval::is_approved(
        &session_key_2,
        "recursive delete"
    ));

    let reset_chat1 = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat-yolo-new-1".into(),
        user_id: "user1".into(),
        text: "/new".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&reset_chat1).await.is_ok());

    assert!(!hermes_tools::approval::is_session_yolo_enabled(
        &session_key_1
    ));
    assert!(hermes_tools::approval::is_session_yolo_enabled(
        &session_key_2
    ));
    assert!(!hermes_tools::approval::is_approved(
        &session_key_1,
        "recursive delete"
    ));
    assert!(hermes_tools::approval::is_approved(
        &session_key_2,
        "recursive delete"
    ));
    hermes_tools::approval::clear_session(&session_key_2);
}

#[tokio::test]
async fn telegram_topic_chat_ids_are_independent_session_lanes() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr.clone(), dm_manager, GatewayConfig::default());
    gw.register_adapter("telegram", adapter).await;
    gw.set_message_handler(Arc::new(|messages| {
        Box::pin(async move {
            let user_turns = messages
                .iter()
                .filter(|message| message.role == MessageRole::User)
                .count();
            Ok(format!("topic-turns={user_turns}"))
        })
    }))
    .await;

    for (chat_id, text) in [
        ("208214988:111", "topic a first"),
        ("208214988:222", "topic b first"),
        ("208214988:111", "topic a second"),
    ] {
        gw.route_message(&IncomingMessage {
            platform: "telegram".into(),
            chat_id: chat_id.into(),
            user_id: "user1".into(),
            text: text.into(),
            message_id: None,
            thread_id: None,
            is_dm: true,
        })
        .await
        .expect("route telegram topic message");
    }

    let topic_a_key = session_mgr.compose_session_key("telegram", "208214988:111", "user1");
    let topic_b_key = session_mgr.compose_session_key("telegram", "208214988:222", "user1");
    let topic_a = session_mgr.get_messages(&topic_a_key).await;
    let topic_b = session_mgr.get_messages(&topic_b_key).await;

    assert_eq!(topic_a.len(), 4);
    assert_eq!(topic_b.len(), 2);
    assert_eq!(
        topic_a
            .iter()
            .filter(|message| message.role == MessageRole::User)
            .filter_map(|message| message.content.as_deref())
            .collect::<Vec<_>>(),
        vec!["topic a first", "topic a second"]
    );
    assert_eq!(
        topic_b
            .iter()
            .filter(|message| message.role == MessageRole::User)
            .filter_map(|message| message.content.as_deref())
            .collect::<Vec<_>>(),
        vec!["topic b first"]
    );

    let sent = sent.lock().expect("sent lock");
    assert_eq!(
        sent.iter()
            .map(|(chat_id, text)| (chat_id.as_str(), text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("208214988:111", "topic-turns=1"),
            ("208214988:222", "topic-turns=1"),
            ("208214988:111", "topic-turns=2"),
        ]
    );
}

#[tokio::test]
async fn telegram_topic_new_resets_only_current_topic_lane() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr.clone(), dm_manager, GatewayConfig::default());
    gw.register_adapter("telegram", adapter).await;
    gw.set_message_handler(Arc::new(|messages| {
        Box::pin(async move {
            let user_turns = messages
                .iter()
                .filter(|message| message.role == MessageRole::User)
                .count();
            Ok(format!("topic-turns={user_turns}"))
        })
    }))
    .await;

    let topic_a = IncomingMessage {
        platform: "telegram".into(),
        chat_id: "208214988:111".into(),
        user_id: "user1".into(),
        text: "topic a before reset".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    let topic_b = IncomingMessage {
        platform: "telegram".into(),
        chat_id: "208214988:222".into(),
        user_id: "user1".into(),
        text: "topic b remains".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    gw.route_message(&topic_a).await.expect("route topic a");
    gw.route_message(&topic_b).await.expect("route topic b");

    gw.route_message(&IncomingMessage {
        text: "/new".into(),
        ..topic_a.clone()
    })
    .await
    .expect("reset topic a");

    let topic_a_key = session_mgr.compose_session_key("telegram", "208214988:111", "user1");
    let topic_b_key = session_mgr.compose_session_key("telegram", "208214988:222", "user1");
    assert!(session_mgr.get_messages(&topic_a_key).await.is_empty());
    assert_eq!(session_mgr.get_messages(&topic_b_key).await.len(), 2);

    gw.route_message(&IncomingMessage {
        text: "topic a after reset".into(),
        ..topic_a
    })
    .await
    .expect("route topic a after reset");

    let topic_a_messages = session_mgr.get_messages(&topic_a_key).await;
    let topic_b_messages = session_mgr.get_messages(&topic_b_key).await;
    assert_eq!(topic_a_messages.len(), 2);
    assert_eq!(topic_b_messages.len(), 2);
    assert_eq!(
        topic_a_messages
            .iter()
            .find(|message| message.role == MessageRole::User)
            .and_then(|message| message.content.as_deref()),
        Some("topic a after reset")
    );
    assert_eq!(
        topic_b_messages
            .iter()
            .find(|message| message.role == MessageRole::User)
            .and_then(|message| message.content.as_deref()),
        Some("topic b remains")
    );
}

#[tokio::test]
async fn telegram_topic_restore_reuses_session_switch_path() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr.clone(), dm_manager, GatewayConfig::default());
    gw.register_adapter("telegram", adapter).await;

    let target_key = session_mgr.compose_session_key("telegram", "208214988:111", "user1");
    let current_key = session_mgr.compose_session_key("telegram", "208214988:222", "user1");
    let sibling_key = session_mgr.compose_session_key("telegram", "208214988:333", "user1");

    let _ = session_mgr
        .get_or_create_session("telegram", "208214988:111", "user1")
        .await;
    session_mgr
        .add_message(&target_key, Message::user("restored topic history"))
        .await;
    let _ = session_mgr
        .get_or_create_session("telegram", "208214988:333", "user1")
        .await;
    session_mgr
        .add_message(&sibling_key, Message::user("sibling history"))
        .await;

    gw.route_message(&IncomingMessage {
        platform: "telegram".into(),
        chat_id: "208214988:222".into(),
        user_id: "user1".into(),
        text: format!("/topic {}", target_key),
        message_id: None,
        thread_id: None,
        is_dm: true,
    })
    .await
    .expect("restore topic session");

    let current_messages = session_mgr.get_messages(&current_key).await;
    let sibling_messages = session_mgr.get_messages(&sibling_key).await;
    assert_eq!(
        current_messages
            .iter()
            .find(|message| message.role == MessageRole::User)
            .and_then(|message| message.content.as_deref()),
        Some("restored topic history")
    );
    assert_eq!(
        sibling_messages
            .iter()
            .find(|message| message.role == MessageRole::User)
            .and_then(|message| message.content.as_deref()),
        Some("sibling history")
    );
    assert!(sent
        .lock()
        .unwrap()
        .iter()
        .any(|(_, text)| text.contains("Switched to session")));
}

#[tokio::test]
async fn gateway_switch_session_clears_yolo_for_current_chat_context() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.add_admin("user1");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("test", adapter).await;

    let current_key =
        gw.session_manager
            .compose_session_key("test", "chat-yolo-switch-current", "user1");
    let target_key =
        gw.session_manager
            .compose_session_key("test", "chat-yolo-switch-target", "user1");
    hermes_tools::approval::clear_session(&current_key);
    hermes_tools::approval::approve_session(&current_key, "recursive delete");

    let _ = gw
        .session_manager
        .get_or_create_session("test", "chat-yolo-switch-target", "user1")
        .await;
    gw.session_manager
        .add_message(&target_key, Message::user("history from another session"))
        .await;

    let yolo_chat1 = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat-yolo-switch-current".into(),
        user_id: "user1".into(),
        text: "/yolo".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&yolo_chat1).await.is_ok());
    assert!(hermes_tools::approval::is_session_yolo_enabled(
        &current_key
    ));
    assert!(hermes_tools::approval::is_approved(
        &current_key,
        "recursive delete"
    ));

    let switch = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat-yolo-switch-current".into(),
        user_id: "user1".into(),
        text: format!("/sessions {}", target_key),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&switch).await.is_ok());

    assert!(!hermes_tools::approval::is_session_yolo_enabled(
        &current_key
    ));
    assert!(!hermes_tools::approval::is_approved(
        &current_key,
        "recursive delete"
    ));
}

#[tokio::test]
async fn gateway_new_denies_blocked_approval_for_target_session() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("test", adapter).await;

    let session_key =
        gw.session_manager
            .compose_session_key("test", "chat-boundary-approval", "user1");
    hermes_tools::approval::clear_session(&session_key);
    let (tx, rx) = std::sync::mpsc::channel();
    hermes_tools::approval::register_gateway_notify(&session_key, move |request| {
        tx.send(request).expect("approval request should send");
    });

    let session_for_thread = session_key.clone();
    let handle = std::thread::spawn(move || {
        hermes_tools::approval::check_all_command_guards_with_context(
            "rm -rf /tmp/gateway-boundary-approval",
            "local",
            hermes_tools::approval::CommandGuardContext {
                gateway: true,
                ask: true,
                session_key: Some(session_for_thread),
                gateway_approval_timeout: std::time::Duration::from_secs(5),
                tirith_result: Ok(Some(hermes_tools::approval::TirithResult::allow())),
                ..hermes_tools::approval::CommandGuardContext::default()
            },
            None,
        )
        .expect("approval guard should return")
    });

    rx.recv_timeout(std::time::Duration::from_secs(2))
        .expect("gateway approval notify should fire");
    assert!(hermes_tools::approval::has_blocking_approval(&session_key));

    let reset = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat-boundary-approval".into(),
        user_id: "user1".into(),
        text: "/new".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&reset).await.is_ok());

    let result = handle.join().expect("approval guard thread should join");
    assert!(!result.approved);
    assert!(result
        .message
        .as_deref()
        .unwrap_or_default()
        .contains("User denied"));
    assert!(!hermes_tools::approval::has_blocking_approval(&session_key));
    hermes_tools::approval::unregister_gateway_notify(&session_key);
    hermes_tools::approval::clear_session(&session_key);
}

#[tokio::test]
async fn gateway_slack_reaction_lifecycle_success() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let reactions = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(ReactionTestAdapter {
        messages: sent.clone(),
        reactions: reactions.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("slack", adapter).await;
    gw.set_message_handler(Arc::new(|_messages| {
        Box::pin(async { Ok("done".to_string()) })
    }))
    .await;

    let incoming = IncomingMessage {
        platform: "slack".into(),
        chat_id: "C123".into(),
        user_id: "user1".into(),
        text: "hello".into(),
        message_id: Some("1710000000.123".into()),
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&incoming).await.is_ok());

    let got = reactions.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![
            "add:C123:1710000000.123:eyes".to_string(),
            "remove:C123:1710000000.123:eyes".to_string(),
            "add:C123:1710000000.123:white_check_mark".to_string()
        ]
    );
}

#[tokio::test]
async fn gateway_discord_reaction_lifecycle_success_uses_discord_emojis() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let reactions = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(ReactionTestAdapter {
        messages: sent.clone(),
        reactions: reactions.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("discord", adapter).await;
    gw.set_message_handler(Arc::new(|_messages| {
        Box::pin(async { Ok("done".to_string()) })
    }))
    .await;

    let incoming = IncomingMessage {
        platform: "discord".into(),
        chat_id: "C123".into(),
        user_id: "user1".into(),
        text: "hello".into(),
        message_id: Some("123456789".into()),
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&incoming).await.is_ok());

    let got = reactions.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![
            "add:C123:123456789:👀".to_string(),
            "remove:C123:123456789:👀".to_string(),
            "add:C123:123456789:✅".to_string()
        ]
    );
}

#[tokio::test]
async fn gateway_discord_reactions_can_be_disabled_by_policy() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let reactions = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(ReactionTestAdapter {
        messages: sent.clone(),
        reactions: reactions.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("discord", adapter).await;
    gw.set_message_handler(Arc::new(|_messages| {
        Box::pin(async { Ok("done".to_string()) })
    }))
    .await;

    let mut policies = HashMap::new();
    policies.insert(
        "discord".to_string(),
        PlatformAccessPolicy {
            reactions_enabled: Some(false),
            ..PlatformAccessPolicy::default()
        },
    );
    gw.set_platform_access_policies(policies).await;

    let incoming = IncomingMessage {
        platform: "discord".into(),
        chat_id: "C123".into(),
        user_id: "user1".into(),
        text: "hello".into(),
        message_id: Some("123456789".into()),
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&incoming).await.is_ok());
    assert!(reactions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn gateway_telegram_reactions_require_explicit_policy_enable() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let reactions = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(ReactionTestAdapter {
        messages: sent.clone(),
        reactions: reactions.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("telegram", adapter).await;
    gw.set_message_handler(Arc::new(|_messages| {
        Box::pin(async { Ok("done".to_string()) })
    }))
    .await;

    let incoming = IncomingMessage {
        platform: "telegram".into(),
        chat_id: "123".into(),
        user_id: "user1".into(),
        text: "hello".into(),
        message_id: Some("456".into()),
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&incoming).await.is_ok());
    assert!(reactions.lock().unwrap().is_empty());

    let mut policies = HashMap::new();
    policies.insert(
        "telegram".to_string(),
        PlatformAccessPolicy {
            reactions_enabled: Some(true),
            ..PlatformAccessPolicy::default()
        },
    );
    gw.set_platform_access_policies(policies).await;

    let second_incoming = IncomingMessage {
        message_id: Some("457".into()),
        ..incoming
    };
    assert!(gw.route_message(&second_incoming).await.is_ok());
    assert_eq!(
        reactions.lock().unwrap().clone(),
        vec![
            "add:123:457:👀".to_string(),
            "remove:123:457:👀".to_string(),
            "add:123:457:👍".to_string()
        ]
    );
}

#[tokio::test]
async fn gateway_slack_reaction_lifecycle_failure_sets_error_reaction() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let reactions = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(ReactionTestAdapter {
        messages: sent.clone(),
        reactions: reactions.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("slack", adapter).await;
    gw.set_message_handler(Arc::new(|_messages| {
        Box::pin(async { Err(GatewayError::Platform("boom".to_string())) })
    }))
    .await;

    let incoming = IncomingMessage {
        platform: "slack".into(),
        chat_id: "C123".into(),
        user_id: "user1".into(),
        text: "hello".into(),
        message_id: Some("1710000000.456".into()),
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&incoming).await.is_err());

    let got = reactions.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![
            "add:C123:1710000000.456:eyes".to_string(),
            "remove:C123:1710000000.456:eyes".to_string(),
            "add:C123:1710000000.456:x".to_string()
        ]
    );
}

#[tokio::test]
async fn gateway_slack_reactions_skip_non_dm_non_mentions() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let reactions = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(ReactionTestAdapter {
        messages: sent.clone(),
        reactions: reactions.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let dm_manager = DmManager::with_pair_behavior();
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("slack", adapter).await;
    gw.set_message_handler(Arc::new(|_messages| {
        Box::pin(async { Ok("done".to_string()) })
    }))
    .await;

    let incoming = IncomingMessage {
        platform: "slack".into(),
        chat_id: "C123".into(),
        user_id: "user1".into(),
        text: "general channel chatter".into(),
        message_id: Some("1710000000.789".into()),
        thread_id: None,
        is_dm: false,
    };
    assert!(gw.route_message(&incoming).await.is_ok());
    assert!(reactions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn gateway_context_handler_receives_structured_runtime_context() {
    let home = tempfile::tempdir().unwrap();
    let _home_guard = HermesHomeEnvGuard::set(home.path());
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("test", adapter).await;
    gw.set_message_handler_with_context(Arc::new(|messages, ctx| {
            Box::pin(async move {
                let payload = format!(
                    "ctx model={:?} provider={:?} profile={:?} branch={:?} platform={} user={} session={} has_legacy_hint={}",
                    ctx.model,
                    ctx.provider,
                    ctx.profile,
                    ctx.branch,
                    ctx.platform,
                    ctx.user_id,
                    ctx.session_key,
                    messages.iter().any(|m| m
                        .content
                        .as_deref()
                        .unwrap_or("")
                        .contains("[gateway_runtime]"))
                );
                Ok(payload)
            })
        }))
        .await;

    let setup_cmds = vec![
        "/provider openai",
        "/model dynamic-structured-context-model",
        "/profile prod",
        "/branch feat-123",
    ];
    for cmd in setup_cmds {
        let incoming = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: cmd.to_string(),
            message_id: None,
            thread_id: None,
            is_dm: true,
        };
        assert!(gw.route_message(&incoming).await.is_ok());
    }

    let normal = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: "run".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&normal).await.is_ok());

    let msgs = sent.lock().unwrap();
    let echoed = msgs
        .iter()
        .rev()
        .find_map(|(_, text)| {
            if text.starts_with("ctx model=") {
                Some(text.clone())
            } else {
                None
            }
        })
        .expect("context response should exist");
    assert!(echoed.contains("Some(\"dynamic-structured-context-model\")"));
    assert!(echoed.contains("Some(\"openai\")"));
    assert!(echoed.contains("Some(\"prod\")"));
    assert!(echoed.contains("Some(\"feat-123\")"));
    assert!(echoed.contains("platform=test"));
    assert!(echoed.contains("user=user1"));
    assert!(echoed.contains("has_legacy_hint=false"));
}

#[tokio::test]
async fn gateway_deferred_post_delivery_messages_flush_after_main_reply() {
    assert_gateway_review_notification_order(false).await;
}

async fn assert_gateway_review_notification_order(streaming: bool) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(ThreadOptionTestAdapter {
        sends: sent.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let config = GatewayConfig {
        streaming_enabled: streaming,
        ..Default::default()
    };
    let gateway = Arc::new(Gateway::new(session_mgr, dm_manager, config));
    gateway
        .register_adapter("thread-option-test", adapter)
        .await;
    let (sender, mut receiver) = tokio::sync::oneshot::channel();
    let sender = Mutex::new(Some(sender));
    let weak_gateway = Arc::downgrade(&gateway);
    let handler: MessageHandlerWithContext = Arc::new(move |_messages, context| {
        let gateway = weak_gateway.upgrade().unwrap();
        let sender = sender.lock().unwrap().take().expect("one fixture turn");
        Box::pin(async move {
            let released = context
                .deferred_post_delivery_released
                .as_ref()
                .expect("release flag should be present");
            assert!(
                !released.load(std::sync::atomic::Ordering::Acquire),
                "release must remain false before main reply delivery"
            );
            let notify = gateway.post_delivery_notify_callback(&context);
            notify("💾 deferred-memory-update");
            assert!(sender.send(notify).is_ok());
            Ok("main-response".to_string())
        })
    });
    if streaming {
        gateway
            .set_streaming_handler_with_context(Arc::new(move |messages, context, _on_chunk| {
                handler(messages, context)
            }))
            .await;
    } else {
        gateway.set_message_handler_with_context(handler).await;
    }

    let incoming = IncomingMessage {
        platform: "thread-option-test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: "hello".into(),
        message_id: None,
        thread_id: Some("topic".into()),
        is_dm: true,
    };
    gateway.route_message(&incoming).await.unwrap();

    let expected: &[&str] = if streaming {
        &["...", "main-response", "💾 deferred-memory-update"]
    } else {
        &["main-response", "💾 deferred-memory-update"]
    };
    {
        let messages = sent.lock().unwrap();
        let ordered: Vec<_> = messages
            .iter()
            .map(|(_, text, _, _)| text.as_str())
            .collect();
        assert_eq!(ordered.as_slice(), expected);
    }

    let notify = receiver
        .try_recv()
        .expect("the handler should share the callback");
    notify("💾 late-memory-update");
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while sent.lock().unwrap().len() <= expected.len() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("late notification should be delivered");
    assert_eq!(
        sent.lock().unwrap()[expected.len()],
        (
            "chat1".to_string(),
            "💾 late-memory-update".to_string(),
            Some("topic".to_string()),
            true
        )
    );
}

#[tokio::test]
async fn gateway_notifications_send_directly_when_the_queue_is_missing_or_poisoned() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let gateway = Arc::new(Gateway::new(
        Arc::new(SessionManager::new(SessionConfig::default())),
        DmManager::with_pair_behavior(),
        GatewayConfig::default(),
    ));
    gateway
        .register_adapter(
            "thread-option-test",
            Arc::new(ThreadOptionTestAdapter {
                sends: sent.clone(),
            }),
        )
        .await;

    let poisoned = Arc::new(Mutex::new(Vec::new()));
    let panic = std::panic::catch_unwind(|| {
        let _pending = poisoned.lock().unwrap();
        panic!("fixture poisons the notification queue");
    });
    assert!(panic.is_err());

    for (message, pending) in [("no queue", None), ("poisoned queue", Some(poisoned))] {
        let context = GatewayRuntimeContext {
            platform: "thread-option-test".into(),
            chat_id: "chat1".into(),
            thread_id: Some("topic".into()),
            deferred_post_delivery_released: pending
                .as_ref()
                .map(|_| Arc::new(std::sync::atomic::AtomicBool::new(false))),
            deferred_post_delivery_messages: pending,
            ..Default::default()
        };
        gateway.post_delivery_notify_callback(&context)(message);
    }

    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while sent.lock().unwrap().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("both fallback notifications should be delivered");
    let mut messages = sent.lock().unwrap().clone();
    messages.sort_unstable();
    assert_eq!(
        messages,
        ["no queue", "poisoned queue"].map(|text| (
            "chat1".to_string(),
            text.to_string(),
            Some("topic".to_string()),
            true
        ))
    );
}

#[tokio::test]
async fn gateway_replies_and_deferred_messages_preserve_source_thread() {
    let sends = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(ThreadOptionTestAdapter {
        sends: sends.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("thread-option-test", adapter).await;
    gw.set_message_handler_with_context(Arc::new(|_messages, ctx| {
        Box::pin(async move {
            let pending = ctx
                .deferred_post_delivery_messages
                .expect("deferred queue should be present");
            pending
                .lock()
                .unwrap()
                .push("deferred follow-up".to_string());
            Ok("final reply".to_string())
        })
    }))
    .await;

    let incoming = IncomingMessage {
        platform: "thread-option-test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: "run".into(),
        message_id: Some("post-2".into()),
        thread_id: Some("root-1".into()),
        is_dm: true,
    };
    gw.route_message(&incoming)
        .await
        .expect("threaded route should succeed");

    let sent = sends.lock().unwrap().clone();
    assert_eq!(
        sent,
        vec![
            (
                "chat1".to_string(),
                "final reply".to_string(),
                Some("root-1".to_string()),
                true,
            ),
            (
                "chat1".to_string(),
                "deferred follow-up".to_string(),
                Some("root-1".to_string()),
                false,
            ),
        ]
    );
}

#[tokio::test]
async fn gateway_status_then_main_then_deferred_order_matches_python_chain() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });

    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let gw = Arc::new(Gateway::new(
        session_mgr,
        dm_manager,
        GatewayConfig::default(),
    ));
    gw.register_adapter("test", adapter).await;

    let gw_for_handler = gw.clone();
    gw.set_message_handler_with_context(Arc::new(move |_messages, ctx| {
        let gw = gw_for_handler.clone();
        Box::pin(async move {
            let pending = ctx
                .deferred_post_delivery_messages
                .expect("deferred queue should be present");
            pending.lock().unwrap().push("💾 bg-review".to_string());

            // Mirrors Python's status_callback: status is forwarded immediately.
            gw.send_message(&ctx.platform, &ctx.chat_id, "⚠️ context pressure", None)
                .await
                .expect("status callback send should succeed");

            Ok("main-response".to_string())
        })
    }))
    .await;

    let incoming = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: "hello".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    assert!(gw.route_message(&incoming).await.is_ok());

    let msgs = sent.lock().unwrap();
    let ordered: Vec<String> = msgs.iter().map(|(_, t)| t.clone()).collect();
    assert_eq!(
        ordered,
        vec![
            "⚠️ context pressure".to_string(),
            "main-response".to_string(),
            "💾 bg-review".to_string()
        ]
    );
}

#[tokio::test]
async fn gateway_streaming_flushes_deferred_after_stream_finishes() {
    assert_gateway_review_notification_order(true).await;
}

#[tokio::test]
async fn gateway_streaming_releases_handle_on_handler_error() {
    let adapter = Arc::new(TestAdapter {
        messages: Arc::new(Mutex::new(Vec::new())),
    });
    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let cfg = GatewayConfig {
        streaming_enabled: true,
        ..Default::default()
    };
    let gateway = Gateway::new(session_mgr, dm_manager, cfg);
    gateway.register_adapter("test", adapter).await;
    gateway
        .set_streaming_handler_with_context(Arc::new(|_, _, _| {
            Box::pin(async { Err(GatewayError::Platform("stream timed out".into())) })
        }))
        .await;
    let incoming = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: "hello".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };

    assert!(matches!(
        gateway.route_message(&incoming).await,
        Err(GatewayError::Platform(message)) if message == "stream timed out"
    ));
    assert_eq!(gateway.stream_manager().active_stream_count().await, 0);
}

/// A terminal backend that records each command instead of running it.
#[derive(Default)]
struct RecordingTerminal(Mutex<Vec<String>>);

#[async_trait]
impl hermes_core::TerminalBackend for RecordingTerminal {
    async fn execute_command(
        &self,
        command: &str,
        _timeout: Option<u64>,
        _workdir: Option<&str>,
        _background: bool,
        _pty: bool,
    ) -> Result<hermes_core::CommandOutput, hermes_core::AgentError> {
        self.0.lock().unwrap().push(command.to_string());
        Ok(hermes_core::CommandOutput {
            exit_code: 0,
            stdout: format!("ran {command}"),
            stderr: String::new(),
        })
    }
    async fn read_file(
        &self,
        _path: &str,
        _offset: Option<u64>,
        _limit: Option<u64>,
    ) -> Result<String, hermes_core::AgentError> {
        Ok(String::new())
    }
    async fn write_file(&self, _path: &str, _content: &str) -> Result<(), hermes_core::AgentError> {
        Ok(())
    }
    async fn file_exists(&self, _path: &str) -> Result<bool, hermes_core::AgentError> {
        Ok(false)
    }
}

#[tokio::test]
async fn a_command_needing_confirmation_runs_once_after_its_requester_approves() {
    use hermes_core::ToolHandler;

    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });
    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("alice");
    dm_manager.authorize_user("bob");
    let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
    gw.register_adapter("test", adapter).await;

    // Each turn asks for the command in `next`, as the gateway's agent would,
    // through a terminal bound to that turn's user.
    let terminal = Arc::new(RecordingTerminal::default());
    let backend = terminal.clone();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let shown = prompts.clone();
    let next = Arc::new(Mutex::new("git reset --hard HEAD~1".to_string()));
    let command = next.clone();
    gw.set_message_handler_with_context(Arc::new(move |_messages, ctx| {
        let backend = backend.clone();
        let shown = shown.clone();
        let command = command.lock().unwrap().clone();
        Box::pin(async move {
            let handler = hermes_tools::tools::terminal::TerminalHandler::new(backend)
                .with_gateway_approval(hermes_tools::gateway_approval::GatewayApprovalBinding {
                    session_key: ctx.session_key.clone(),
                    user_id: ctx.user_id.clone(),
                    generation: ctx.session_generation.unwrap(),
                    notify: hermes_tools::gateway_approval::notify_with(move |text| {
                        shown.lock().unwrap().push(text);
                        async { true }
                    }),
                });
            let result = handler
                .execute(serde_json::json!({ "command": command }))
                .await;
            Ok(match result {
                Ok(output) => output,
                Err(err) => err.to_string(),
            })
        })
    }))
    .await;

    let message = |user: &str, text: &str| IncomingMessage {
        platform: "test".into(),
        chat_id: "chat-confirm".into(),
        user_id: user.into(),
        text: text.into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };
    let last_reply = |sent: &Arc<Mutex<Vec<(String, String)>>>| {
        sent.lock()
            .unwrap()
            .last()
            .map(|(_, text)| text.clone())
            .unwrap_or_default()
    };

    gw.route_message(&message("alice", "undo my last commit"))
        .await
        .unwrap();
    assert!(
        last_reply(&sent).contains("can reply /approve"),
        "{}",
        last_reply(&sent)
    );
    assert_eq!(prompts.lock().unwrap().len(), 1);
    assert!(prompts.lock().unwrap()[0].contains("git reset --hard HEAD~1"));

    gw.route_message(&message("bob", "/approve")).await.unwrap();
    assert!(
        last_reply(&sent).contains("Only the user who asked"),
        "{}",
        last_reply(&sent)
    );
    assert!(
        terminal.0.lock().unwrap().is_empty(),
        "ran on another user's approval"
    );

    gw.route_message(&message("alice", "/approve"))
        .await
        .unwrap();
    assert_eq!(
        *terminal.0.lock().unwrap(),
        vec!["git reset --hard HEAD~1".to_string()],
        "the approved command did not run once"
    );
    assert!(
        last_reply(&sent).contains("ran git reset"),
        "{}",
        last_reply(&sent)
    );

    gw.route_message(&message("alice", "/approve"))
        .await
        .unwrap();
    assert!(
        last_reply(&sent).contains("No command is waiting"),
        "{}",
        last_reply(&sent)
    );
    gw.route_message(&message("alice", "and again"))
        .await
        .unwrap();
    assert_eq!(
        terminal.0.lock().unwrap().len(),
        1,
        "one approval ran twice"
    );
    assert_eq!(prompts.lock().unwrap().len(), 2);

    gw.route_message(&message("alice", "/approve session"))
        .await
        .unwrap();
    assert!(
        last_reply(&sent).contains("Only one-time approval"),
        "{}",
        last_reply(&sent)
    );
    gw.route_message(&message("alice", "/deny")).await.unwrap();
    assert!(
        last_reply(&sent).contains("Denied"),
        "{}",
        last_reply(&sent)
    );
    assert_eq!(terminal.0.lock().unwrap().len(), 1, "a denied command ran");

    // The retry turn asks for something else, so the grant goes unused; it
    // lapses with that turn and cannot run the approved command later.
    *next.lock().unwrap() = "git clean -fdx".to_string();
    gw.route_message(&message("alice", "tidy up"))
        .await
        .unwrap();
    *next.lock().unwrap() = "git reset --hard HEAD~2".to_string();
    gw.route_message(&message("alice", "/approve"))
        .await
        .unwrap();
    *next.lock().unwrap() = "git clean -fdx".to_string();
    gw.route_message(&message("alice", "go on")).await.unwrap();
    assert_eq!(
        terminal.0.lock().unwrap().len(),
        1,
        "an unused grant outlived its retry turn"
    );
    assert!(
        last_reply(&sent).contains("can reply /approve"),
        "{}",
        last_reply(&sent)
    );

    // A reset drops the pending request.
    gw.route_message(&message("alice", "/new")).await.unwrap();
    gw.route_message(&message("alice", "/approve"))
        .await
        .unwrap();
    assert!(
        last_reply(&sent).contains("No command is waiting"),
        "{}",
        last_reply(&sent)
    );
    assert_eq!(terminal.0.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_status_note_reaches_the_chat_with_its_media_markers_intact() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });
    let gw = Gateway::new(
        Arc::new(SessionManager::new(SessionConfig::default())),
        DmManager::with_pair_behavior(),
        GatewayConfig::default(),
    );
    gw.register_adapter("test", adapter).await;
    let text = "```\necho hi MEDIA:/tmp/x; rm -rf ~/y\n\n\n\n![a](https://h/x.png)\n```";

    gw.send_non_conversational_threaded("test", "chat-note", text, None)
        .await
        .unwrap();
    assert_eq!(sent.lock().unwrap().last().unwrap().1, text);

    // A conversational reply would have cut the markers out.
    gw.send_message_threaded("test", "chat-note", text, None, None)
        .await
        .unwrap();
    assert_ne!(sent.lock().unwrap().last().unwrap().1, text);
}

#[tokio::test]
async fn a_conversations_turns_share_its_spend_until_new() {
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm = DmManager::with_pair_behavior();
    dm.authorize_user("user1");
    let gateway = Gateway::new(sessions, dm, GatewayConfig::default());
    gateway
        .register_adapter(
            "test",
            Arc::new(TestAdapter {
                messages: Arc::new(Mutex::new(Vec::new())),
            }),
        )
        .await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    gateway
        .set_message_handler_with_context(Arc::new(move |_, ctx| {
            record.lock().unwrap().push(ctx.session_spent_usd());
            ctx.add_session_spent_usd(Some(0.25));
            Box::pin(async { Ok("reply".to_string()) })
        }))
        .await;

    for text in ["one", "two", "/new", "three"] {
        gateway.route_message(&test_incoming(text)).await.unwrap();
    }

    assert_eq!(seen.lock().unwrap().as_slice(), [0.0, 0.25, 0.0]);
}
