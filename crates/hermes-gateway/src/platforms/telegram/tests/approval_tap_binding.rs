use super::*;

/// A button tap from user `from`, carrying its card's message in `chat`, or none as in DM Topics.
pub(super) fn approval_tap(id: &str, data: &str, chat: Option<i64>, from: i64) -> CallbackQuery {
    let mut tap = serde_json::json!({
        "id": id,
        "from": {"id": from, "is_bot": false, "first_name": "Fixture"},
        "data": data,
    });
    if let Some(chat) = chat {
        tap["message"] = serde_json::json!({
            "message_id": 77, "date": 0, "chat": {"id": chat, "type": "private"}
        });
    }
    serde_json::from_value(tap).expect("callback query fixture")
}

/// An adapter whose cards send, and whose taps must each get the given answer once.
async fn approval_binding_adapter(answers: &[(&str, &str)]) -> (MockServer, TelegramAdapter) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/sendMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true, "result": {"message_id": 77}
        })))
        .mount(&server)
        .await;
    for (id, text) in answers {
        Mock::given(method("POST"))
            .and(path("/answerCallbackQuery"))
            .and(body_partial_json(
                serde_json::json!({"callback_query_id": id, "text": text}),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"ok": true, "result": true})),
            )
            .expect(1)
            .mount(&server)
            .await;
    }
    let mut adapter = test_adapter(test_config());
    adapter.api_base = server.uri();
    (server, adapter)
}

#[tokio::test]
async fn approval_tap_answers_only_from_the_chat_the_card_was_sent_to() {
    // Upstream hermes-agent 0cfeaea84a..6792ae9eb6: a tap without its message (DM Topics) answers
    // a card only in the tapper's own direct chat; a tap from any other chat or user is refused
    // and the approval stays pending.
    let refused = "Approval already resolved";
    let (_server, adapter) = approval_binding_adapter(&[
        ("cb-other-chat", refused),
        ("cb-other-user", refused),
        ("cb-own-dm", "Approved"),
    ])
    .await;

    let session = "telegram-tap-binding";
    approval::clear_session(session);
    let (tx, rx) = std::sync::mpsc::channel();
    approval::register_gateway_notify(session, move |request| {
        tx.send(request).expect("approval request should send");
    });
    let guard = std::thread::spawn(move || {
        approval::check_all_command_guards_with_context(
            "rm -rf /tmp/telegram-tap-binding",
            "local",
            approval::CommandGuardContext {
                gateway: true,
                ask: true,
                session_key: Some(session.to_string()),
                gateway_approval_timeout: std::time::Duration::from_secs(10),
                tirith_result: Ok(Some(approval::TirithResult::allow())),
                ..approval::CommandGuardContext::default()
            },
            None,
        )
        .expect("approval guard should return")
    });
    let pending = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("gateway approval notify should fire");

    let card = adapter
        .approval_counter
        .load(std::sync::atomic::Ordering::SeqCst);
    adapter
        .send_approval_request("123:77", &pending, None, None)
        .await
        .expect("card sent to a DM topic");
    let data = format!("approval:once:{card}");
    for tap in [
        approval_tap("cb-other-chat", &data, Some(999), 123),
        approval_tap("cb-other-user", &data, None, 555),
    ] {
        assert!(adapter
            .handle_approval_callback(&tap)
            .await
            .expect("foreign tap handled"));
    }
    assert!(
        approval::has_blocking_approval(session),
        "a tap from another chat or user must not answer the approval"
    );
    assert!(adapter.approval_state.lock().unwrap().contains_key(&card));

    assert!(adapter
        .handle_approval_callback(&approval_tap("cb-own-dm", &data, None, 123))
        .await
        .expect("own message-less tap handled"));
    let result = guard.join().expect("approval guard thread should join");
    assert!(result.approved && result.user_approved);
    approval::unregister_gateway_notify(session);
    approval::clear_session(session);
}

#[tokio::test]
async fn approval_tap_fails_closed_for_group_and_username_cards() {
    let refused = "Approval already resolved";
    let (server, adapter) = approval_binding_adapter(&[
        ("cb-group-dm", refused),
        (
            "cb-group",
            "Approval expired: this command is no longer waiting",
        ),
    ])
    .await;
    let request = GatewayApprovalRequest {
        request_id: "tap-binding-fixture".to_string(),
        session_key: "telegram-tap-binding-fixture".to_string(),
        command: "rm -rf /tmp/telegram-tap-binding-fixture".to_string(),
        description: "fixture".to_string(),
        pattern_key: "fixture".to_string(),
        pattern_keys: Vec::new(),
        allow_permanent: false,
    };

    // A message-less tap stands for the tapper's direct chat, never a group card.
    let group_card = adapter
        .approval_counter
        .load(std::sync::atomic::Ordering::SeqCst);
    adapter
        .send_approval_request("-100500", &request, None, None)
        .await
        .expect("group card sent");
    let data = format!("approval:deny:{group_card}");
    assert!(adapter
        .handle_approval_callback(&approval_tap("cb-group-dm", &data, None, 42))
        .await
        .expect("message-less tap handled"));
    assert!(adapter
        .approval_state
        .lock()
        .unwrap()
        .contains_key(&group_card));
    assert!(adapter
        .handle_approval_callback(&approval_tap("cb-group", &data, Some(-100500), 42))
        .await
        .expect("group tap handled"));
    assert!(!adapter
        .approval_state
        .lock()
        .unwrap()
        .contains_key(&group_card));

    // An @username target has no numeric chat to compare, so send_approval_request sends a
    // non-interactive notice without allocating an approval_state entry.
    let username_card = adapter
        .approval_counter
        .load(std::sync::atomic::Ordering::SeqCst);
    adapter
        .send_approval_request("@fixture_channel", &request, None, None)
        .await
        .expect("username notice sent");
    assert_eq!(
        adapter
            .approval_counter
            .load(std::sync::atomic::Ordering::SeqCst),
        username_card
    );
    assert!(!adapter
        .approval_state
        .lock()
        .unwrap()
        .contains_key(&username_card));
    let sent = server
        .received_requests()
        .await
        .expect("received requests")
        .into_iter()
        .filter(|req| req.url.path().ends_with("/sendMessage"))
        .map(|req| req.body_json::<serde_json::Value>().expect("json body"))
        .find(|body| body["chat_id"] == "@fixture_channel")
        .expect("username notice sendMessage payload");
    let notice_text = sent["text"].as_str().unwrap_or_default();
    assert!(notice_text.contains("/approve") && notice_text.contains("/deny"));
    assert!(sent.get("reply_markup").is_none());
}
