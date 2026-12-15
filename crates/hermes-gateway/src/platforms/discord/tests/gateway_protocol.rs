use super::*;
use tokio::time::{sleep, Duration, Instant};

mod events;

#[tokio::test]
async fn discord_liveness_probe_uses_rest_users_me_and_bot_auth() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/@me"))
        .and(header("Authorization", "Bot test-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "bot-self",
            "username": "Hermes"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = reqwest::Client::new();
    probe_discord_rest_liveness(&client, "test-token", &server.uri())
        .await
        .expect("liveness probe should succeed");
}

#[tokio::test]
async fn discord_liveness_failure_marks_adapter_offline_for_reconnect_watcher() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/@me"))
        .respond_with(ResponseTemplate::new(500).set_body_string("proxy wedged"))
        .mount(&server)
        .await;

    let mut cfg = test_config();
    cfg.api_base_url = Some(server.uri());
    cfg.liveness_interval_seconds = 0.01;
    cfg.liveness_failure_threshold = 2;
    let adapter = DiscordAdapter::new(cfg).expect("adapter");
    adapter.start().await.expect("start");
    assert!(adapter.is_running());

    let deadline = Instant::now() + Duration::from_secs(2);
    while adapter.is_running() && Instant::now() < deadline {
        sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !adapter.is_running(),
        "liveness failures should mark adapter offline for platform_reconnect_watcher"
    );
    let result = adapter.send_text("channel", "Workshop outline").await;
    assert!(
        matches!(result, Err(GatewayError::ConnectionFailed(message)) if message.contains("liveness probe marked adapter unhealthy"))
    );
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|request| request.url.path() == "/users/@me"));
    adapter.stop().await.expect("stop");
}

#[tokio::test]
async fn discord_liveness_counts_consecutive_failures_after_a_healthy_probe() {
    let server = MockServer::start().await;
    let token = test_config().token;
    let probe = std::sync::atomic::AtomicUsize::new(0);
    Mock::given(method("GET"))
        .and(path("/users/@me"))
        .and(header("Authorization", format!("Bot {token}")))
        .respond_with(move |_: &wiremock::Request| {
            let status = if probe.fetch_add(1, Ordering::Relaxed) == 1 {
                200
            } else {
                503
            };
            ResponseTemplate::new(status)
        })
        .expect(4)
        .mount(&server)
        .await;

    let client = Client::builder().no_proxy().build().unwrap();
    let failed = Arc::new(AtomicBool::new(false));
    tokio::time::timeout(
        Duration::from_secs(5),
        run_discord_liveness_probe_loop(
            client,
            token,
            server.uri(),
            Duration::from_millis(1),
            2,
            Arc::clone(&failed),
        ),
    )
    .await
    .expect("liveness loop should stop after two consecutive failures");
    assert!(failed.load(Ordering::SeqCst));
    server.verify().await;
}

#[tokio::test]
async fn discord_liveness_probe_disabled_by_zero_interval_or_threshold() {
    let server = MockServer::start().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (interval, threshold) in [(0.0, 1), (1.0, 0)] {
        let mut cfg = test_config();
        cfg.api_base_url = Some(server.uri());
        cfg.liveness_interval_seconds = interval;
        cfg.liveness_failure_threshold = threshold;
        let mut adapter = DiscordAdapter::new(cfg).expect("adapter");
        adapter.client = client.clone();
        adapter.start().await.expect("start");
        assert!(adapter.is_running());
        assert!(adapter
            .liveness_task
            .lock()
            .expect("liveness lock")
            .is_none());
        adapter.stop().await.expect("stop");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn discord_error_response_text_is_bounded() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/too-large-error"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_string("x".repeat(DISCORD_REST_ERROR_BODY_LIMIT_BYTES + 64)),
        )
        .mount(&server)
        .await;

    let resp = reqwest::Client::new()
        .get(format!("{}/too-large-error", server.uri()))
        .send()
        .await
        .expect("response");

    let text = discord_response_text_limited(resp).await;

    assert!(text.ends_with("... [truncated]"));
    assert!(text.len() <= DISCORD_REST_ERROR_BODY_LIMIT_BYTES + "... [truncated]".len());
}

#[tokio::test]
async fn discord_json_response_rejects_oversized_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/too-large-json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            "{{\"id\":\"{}\"}}",
            "x".repeat(DISCORD_REST_JSON_BODY_LIMIT_BYTES + 64)
        )))
        .mount(&server)
        .await;

    let resp = reqwest::Client::new()
        .get(format!("{}/too-large-json", server.uri()))
        .send()
        .await
        .expect("response");

    let err = discord_response_json_limited::<DiscordMessage>(resp)
        .await
        .expect_err("oversized JSON should fail closed");

    assert!(err
        .to_string()
        .contains("Discord API JSON response exceeds"));
}

#[tokio::test]
async fn discord_rename_thread_uses_bounded_utf16_title() {
    let server = MockServer::start().await;
    let title = "😀".repeat(90);
    let expected = truncate_discord_utf16_with_suffix(&title, 100, "...");
    assert!(discord_utf16_len(&expected) <= 100);

    Mock::given(method("PATCH"))
        .and(path("/channels/thread-1"))
        .and(header("Authorization", "Bot test-token"))
        .and(body_json(serde_json::json!({ "name": expected })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "thread-1",
            "name": "renamed"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let mut cfg = test_config();
    cfg.api_base_url = Some(server.uri());
    let adapter = DiscordAdapter::new(cfg).expect("adapter");

    adapter
        .rename_thread_channel("thread-1", &title)
        .await
        .expect("thread rename should succeed");
}

#[test]
fn split_message_short() {
    let chunks = split_message("hello", 2000);
    assert_eq!(chunks, vec!["hello"]);
}

#[test]
fn split_message_long() {
    let text = "a".repeat(3000);
    let chunks = split_message(&text, 2000);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].len(), 2000);
    assert_eq!(chunks[1].len(), 1000);
}

#[test]
fn split_message_long_unicode_is_char_boundary_safe() {
    let text = "é".repeat(2001);
    let chunks = split_message(&text, 2000);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].chars().count(), 2000);
    assert_eq!(chunks[1], "é");
}

#[test]
fn gateway_payload_identify() {
    let adapter = DiscordAdapter::new(test_config()).unwrap();
    let payload = adapter.build_identify_payload();
    assert_eq!(payload.op, opcodes::IDENTIFY);
    assert!(payload.d.is_some());
}

#[test]
fn gateway_payload_heartbeat() {
    let payload = DiscordAdapter::build_heartbeat_payload(Some(42));
    assert_eq!(payload.op, opcodes::HEARTBEAT);
    assert_eq!(payload.d, Some(serde_json::Value::Number(42.into())));
}

#[test]
fn parse_message_create_event() {
    let data = serde_json::json!({
        "id": "msg123",
        "channel_id": "ch456",
        "content": "hello world",
        "type": 19,
        "mentions": [
            { "id": "bot-self", "username": "Hermes" }
        ],
        "attachments": [
            {
                "filename": "current.txt",
                "url": "https://cdn.discordapp.com/current.txt",
                "content_type": "text/plain",
                "size": 11
            }
        ],
        "message_reference": { "message_id": "origin-1" },
        "referenced_message": {
            "content": "original message",
            "attachments": [
                {
                    "filename": "image.png",
                    "url": "https://cdn.discordapp.com/attachments/image.png",
                    "content_type": "image/png",
                    "size": 1234
                }
            ]
        },
        "author": {
            "id": "user789",
            "username": "testuser",
            "bot": false
        }
    });

    let msg = DiscordAdapter::parse_message_create(&data).unwrap();
    assert_eq!(msg.channel_id, "ch456");
    assert_eq!(msg.message_id, "msg123");
    assert_eq!(msg.content, "hello world");
    assert_eq!(msg.user_id, Some("user789".into()));
    assert_eq!(msg.username, Some("testuser".into()));
    assert!(!msg.is_bot);
    assert_eq!(msg.message_type, 19);
    assert!(msg.mentions_user("bot-self"));
    assert_eq!(msg.reply_to_message_id.as_deref(), Some("origin-1"));
    assert_eq!(msg.reply_to_text.as_deref(), Some("original message"));
    assert_eq!(msg.attachments.len(), 2);
    assert_eq!(msg.attachments[0].filename, "current.txt");
    assert_eq!(msg.attachments[1].filename, "image.png");
    assert_eq!(
        msg.attachments[1].content_type.as_deref(),
        Some("image/png")
    );
}

#[test]
fn parse_message_create_bot() {
    let data = serde_json::json!({
        "id": "msg1",
        "channel_id": "ch1",
        "content": "bot msg",
        "author": { "id": "bot1", "username": "mybot", "bot": true }
    });

    let msg = DiscordAdapter::parse_message_create(&data).unwrap();
    assert!(msg.is_bot);
}

// -- GatewaySession tests -----------------------------------------------

#[test]
fn session_handles_hello() {
    let mut session = GatewaySession::new();
    let payload = GatewayPayload {
        op: opcodes::HELLO,
        d: Some(serde_json::json!({ "heartbeat_interval": 41250 })),
        s: None,
        t: None,
    };

    let actions = session.handle_gateway_event(&payload);
    assert_eq!(session.heartbeat_interval_ms, Some(41250));
    assert!(actions.contains(&GatewayAction::SendHeartbeat));
    assert!(actions.contains(&GatewayAction::SendIdentify));
}

#[test]
fn session_handles_hello_with_resume() {
    let mut session = GatewaySession::new();
    session.session_id = Some("sess123".into());
    session.sequence = Some(42);

    let payload = GatewayPayload {
        op: opcodes::HELLO,
        d: Some(serde_json::json!({ "heartbeat_interval": 30000 })),
        s: None,
        t: None,
    };

    let actions = session.handle_gateway_event(&payload);
    assert!(actions.contains(&GatewayAction::SendResume));
    assert!(!actions.contains(&GatewayAction::SendIdentify));

    let config = test_config();
    let token = config.token.clone();
    let adapter = DiscordAdapter::new(config).unwrap();
    let resume = adapter.build_resume_payload(
        session.session_id.as_deref().unwrap(),
        session.sequence.unwrap(),
    );
    assert_eq!(resume.op, opcodes::RESUME);
    assert_eq!(
        resume.d,
        Some(serde_json::json!({"token": token, "session_id": "sess123", "seq": 42}))
    );
    assert_eq!((resume.s, resume.t), (None, None));
}

#[test]
fn session_handles_heartbeat_ack() {
    let mut session = GatewaySession::new();
    session.heartbeat_acknowledged = false;

    let payload = GatewayPayload {
        op: opcodes::HEARTBEAT_ACK,
        d: None,
        s: None,
        t: None,
    };

    session.handle_gateway_event(&payload);
    assert!(session.heartbeat_acknowledged);
}

#[test]
fn session_handles_reconnect() {
    let mut session = GatewaySession::new();
    let payload = GatewayPayload {
        op: opcodes::RECONNECT,
        d: None,
        s: None,
        t: None,
    };

    let actions = session.handle_gateway_event(&payload);
    assert_eq!(actions, vec![GatewayAction::Reconnect]);
}

#[test]
fn session_handles_invalid_session_resumable() {
    let mut session = GatewaySession::new();
    session.session_id = Some("sess".into());
    session.sequence = Some(10);

    let payload = GatewayPayload {
        op: opcodes::INVALID_SESSION,
        d: Some(serde_json::Value::Bool(true)),
        s: None,
        t: None,
    };

    let actions = session.handle_gateway_event(&payload);
    assert_eq!(actions, vec![GatewayAction::InvalidSession(true)]);
    assert!(session.session_id.is_some());
}

#[test]
fn session_handles_invalid_session_not_resumable() {
    let mut session = GatewaySession::new();
    session.session_id = Some("sess".into());
    session.sequence = Some(10);

    let payload = GatewayPayload {
        op: opcodes::INVALID_SESSION,
        d: Some(serde_json::Value::Bool(false)),
        s: None,
        t: None,
    };

    let actions = session.handle_gateway_event(&payload);
    assert_eq!(actions, vec![GatewayAction::InvalidSession(false)]);
    assert!(session.session_id.is_none());
    assert!(session.sequence.is_none());
}

#[test]
fn session_handles_ready_dispatch() {
    let mut session = GatewaySession::new();
    let payload = GatewayPayload {
        op: opcodes::DISPATCH,
        d: Some(serde_json::json!({
            "session_id": "abc123",
            "resume_gateway_url": "wss://resume.discord.gg",
            "user": { "id": "12345", "username": "testbot" }
        })),
        s: Some(1),
        t: Some("READY".into()),
    };

    let actions = session.handle_gateway_event(&payload);
    assert_eq!(session.session_id, Some("abc123".into()));
    assert_eq!(
        session.resume_gateway_url,
        Some("wss://resume.discord.gg".into())
    );
    assert_eq!(session.sequence, Some(1));
    assert!(session.identified);

    assert_eq!(actions.len(), 1);
    match &actions[0] {
        GatewayAction::Dispatch(name, _) => assert_eq!(name, "READY"),
        other => panic!("expected Dispatch, got {:?}", other),
    }
}

#[test]
fn session_tracks_sequence() {
    let mut session = GatewaySession::new();
    let payload = GatewayPayload {
        op: opcodes::DISPATCH,
        d: Some(serde_json::json!({})),
        s: Some(42),
        t: Some("GUILD_CREATE".into()),
    };

    session.handle_gateway_event(&payload);
    assert_eq!(session.sequence, Some(42));
}

#[test]
fn session_zombie_detection() {
    let mut session = GatewaySession::new();
    assert!(!session.is_zombie());

    session.heartbeat_sent();
    assert!(session.is_zombie());

    session.heartbeat_acknowledged = true;
    assert!(!session.is_zombie());
}

#[test]
fn session_reset() {
    let mut session = GatewaySession::new();
    session.session_id = Some("s".into());
    session.sequence = Some(99);
    session.heartbeat_interval_ms = Some(5000);
    session.identified = true;

    session.reset();
    assert!(session.session_id.is_none());
    assert!(session.sequence.is_none());
    assert!(session.heartbeat_interval_ms.is_none());
    assert!(!session.identified);
}

#[test]
fn session_heartbeat_request() {
    let mut session = GatewaySession::new();
    let payload = GatewayPayload {
        op: opcodes::HEARTBEAT,
        d: None,
        s: None,
        t: None,
    };

    let actions = session.handle_gateway_event(&payload);
    assert_eq!(actions, vec![GatewayAction::SendHeartbeat]);
}
