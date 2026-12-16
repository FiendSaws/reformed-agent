use super::*;
use tokio::sync::Notify;

pub(super) async fn wait_for_fence<T>(
    step: &str,
    future: impl std::future::Future<Output = T>,
) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .expect(step)
}

pub(super) async fn setup_fencing_gateway(
    mode: &str,
) -> (
    Arc<Gateway>,
    Arc<SessionManager>,
    Arc<Mutex<Vec<(String, String)>>>,
) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("user1");
    let mut cfg = GatewayConfig::default();
    cfg.display.busy_input_mode = Some(mode.to_string());
    let gw = Arc::new(Gateway::new(sessions.clone(), dm_manager, cfg));
    gw.register_adapter(
        "test",
        Arc::new(TestAdapter {
            messages: sent.clone(),
        }),
    )
    .await;
    (gw, sessions, sent)
}

pub(super) fn chat_msg(chat_id: &str, text: &str, is_dm: bool) -> IncomingMessage {
    IncomingMessage {
        platform: "test".into(),
        chat_id: chat_id.into(),
        user_id: "user1".into(),
        text: text.into(),
        message_id: None,
        thread_id: None,
        is_dm,
    }
}

pub(super) fn latest_user_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find_map(|m| {
            (m.role == MessageRole::User)
                .then(|| m.content.clone())
                .flatten()
        })
        .unwrap_or_default()
}

pub(super) async fn seed_long_history(sessions: &SessionManager, chat_id: &str) -> String {
    let key = sessions.compose_session_key("test", chat_id, "user1");
    let _ = sessions.admit_session("test", chat_id, "user1", None).await;
    for i in 0..28 {
        sessions
            .add_message(&key, Message::user(format!("history line {i}")))
            .await;
    }
    key
}

pub(super) fn sent_for(sent: &Mutex<Vec<(String, String)>>, chat_id: &str) -> Vec<String> {
    sent.lock()
        .unwrap()
        .iter()
        .filter(|(c, _)| c == chat_id)
        .map(|(_, t)| t.clone())
        .collect()
}

#[derive(Default)]
pub(super) struct FencingPauseHook {
    pub(super) entered: Notify,
    pub(super) resume: Notify,
}

#[async_trait]
impl HookHandler for FencingPauseHook {
    fn name(&self) -> &str {
        "fencing-pause"
    }

    async fn handle(&self, _event: &HookEvent) -> Result<(), String> {
        self.entered.notify_one();
        self.resume.notified().await;
        Ok(())
    }
}

async fn install_pause_handler(
    gw: &Gateway,
    trigger: &'static str,
    entered: Arc<Notify>,
    release: Arc<Notify>,
) {
    gw.set_message_handler(Arc::new(move |msgs| {
        let (entered, release) = (entered.clone(), release.clone());
        Box::pin(async move {
            let text = latest_user_text(&msgs);
            if text == trigger {
                entered.notify_one();
                release.notified().await;
            }
            Ok(format!("ok:{text}"))
        })
    }))
    .await;
}

#[tokio::test]
async fn compress_refuses_active_allows_independent_key_and_succeeds_idle() {
    let (gw, sessions, sent) = setup_fencing_gateway("queue").await;
    let key1 = seed_long_history(&sessions, "chat1").await;
    let key2 = seed_long_history(&sessions, "chat2").await;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    install_pause_handler(&gw, "hold-1", entered.clone(), release.clone()).await;

    let gw_t1 = gw.clone();
    let t1 = tokio::spawn(async move {
        gw_t1
            .route_message(&chat_msg("chat1", "hold-1", true))
            .await
    });
    entered.notified().await;

    let before = sessions.get_messages(&key1).await.len();
    gw.route_message(&chat_msg("chat1", "/compress", true))
        .await
        .unwrap();
    assert_eq!(sessions.get_messages(&key1).await.len(), before);
    assert_eq!(
        sent_for(&sent, "chat1"),
        [COMPRESS_BUSY_OR_RECOVERY_REFUSAL]
    );
    gw.route_message(&chat_msg("chat1", "/status", true))
        .await
        .unwrap();
    assert_eq!(sent_for(&sent, "chat1").len(), 2);

    gw.route_message(&chat_msg("chat2", "/compress", true))
        .await
        .unwrap();
    assert!(sessions.get_messages(&key2).await.len() < 28);
    assert!(sent_for(&sent, "chat2")[0].contains("Context compressed"));

    release.notify_one();
    t1.await.unwrap().unwrap();
    gw.route_message(&chat_msg("chat1", "/compress", true))
        .await
        .unwrap();
    assert!(sessions.get_messages(&key1).await.len() < before);
    assert!(sent_for(&sent, "chat1")
        .last()
        .unwrap()
        .contains("Context compressed"));
}

#[tokio::test]
async fn compress_refuses_pending_only_without_mutating_history() {
    let (gw, sessions, sent) = setup_fencing_gateway("queue").await;
    let key = seed_long_history(&sessions, "chat1").await;
    gw.busy_sessions.write().await.queue_message(
        &key,
        Gateway::incoming_to_busy_event(&chat_msg("chat1", "q", false), "q"),
    );
    gw.route_message(&chat_msg("chat1", "/compress", false))
        .await
        .unwrap();
    assert_eq!(
        sent_for(&sent, "chat1"),
        [COMPRESS_BUSY_OR_RECOVERY_REFUSAL]
    );
    assert_eq!(sessions.get_messages(&key).await.len(), 28);
}

#[tokio::test]
async fn compress_refuses_during_last_pop_handoff_window() {
    let (gw, sessions, sent) = setup_fencing_gateway("queue").await;
    let key = seed_long_history(&sessions, "chat1").await;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    install_pause_handler(&gw, "first", entered.clone(), release.clone()).await;

    let gw_t1 = gw.clone();
    let t1 = tokio::spawn(async move {
        gw_t1
            .route_message(&chat_msg("chat1", "first", false))
            .await
    });
    entered.notified().await;
    gw.route_message(&chat_msg("chat1", "second", true))
        .await
        .unwrap();

    let dm_hold = gw.dm_manager.write().await;
    release.notify_one();
    while {
        let busy = gw.busy_sessions.read().await;
        busy.is_active(&key) || !busy.is_head_reserved(&key)
    } {
        tokio::task::yield_now().await;
    }
    assert_eq!(gw.busy_sessions.read().await.pending_len(&key), 1);

    gw.route_message(&chat_msg("chat1", "/compress", false))
        .await
        .unwrap();
    assert_eq!(
        sent_for(&sent, "chat1").last().map(String::as_str),
        Some(COMPRESS_BUSY_OR_RECOVERY_REFUSAL)
    );
    drop(dm_hold);
    t1.await.unwrap().unwrap();
    assert!(sent_for(&sent, "chat1").iter().any(|m| m == "ok:second"));
}

#[tokio::test]
async fn competing_compress_waits_turn_never_queues_and_revalidates_after_reset() {
    let (gw, sessions, sent) = setup_fencing_gateway("queue").await;
    let key = seed_long_history(&sessions, "chat1").await;
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let c_ref = calls.clone();
    gw.set_message_handler(Arc::new(move |msgs| {
        let c_ref = c_ref.clone();
        Box::pin(async move {
            let text = latest_user_text(&msgs);
            c_ref.lock().unwrap().push(text.clone());
            Ok(format!("ran:{text}"))
        })
    }))
    .await;

    let permit = gw
        .busy_sessions
        .write()
        .await
        .try_claim_compress(&key)
        .unwrap();
    wait_for_fence(
        "a second /compress should return without waiting for the first",
        gw.route_message(&chat_msg("chat1", "/compress", true)),
    )
    .await
    .unwrap();
    assert_eq!(
        sent_for(&sent, "chat1"),
        [COMPRESS_BUSY_OR_RECOVERY_REFUSAL]
    );

    let gw_wait = gw.clone();
    let waiting = tokio::spawn(async move {
        gw_wait
            .route_message(&chat_msg("chat1", "/learn fence check", true))
            .await
    });
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(gw.busy_sessions.read().await.pending_len(&key), 0);
    assert!(calls.lock().unwrap().is_empty());

    sessions.reset_session(&key).await;
    drop(permit);
    waiting.await.unwrap().unwrap();
    assert!(calls.lock().unwrap()[0].contains("fence check"));
    assert_eq!(sessions.get_messages(&key).await.len(), 2);
}

#[tokio::test]
async fn forward_to_agent_queues_behind_active_turn_without_overwriting_active() {
    let (gw, _, _) = setup_fencing_gateway("queue").await;
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (c_ref, e_tx, r_rx) = (calls.clone(), entered.clone(), release.clone());
    gw.set_message_handler(Arc::new(move |msgs| {
        let (c_ref, e_tx, r_rx) = (c_ref.clone(), e_tx.clone(), r_rx.clone());
        Box::pin(async move {
            let text = latest_user_text(&msgs);
            c_ref.lock().unwrap().push(text.clone());
            if text == "base" {
                e_tx.notify_one();
                r_rx.notified().await;
            }
            Ok(format!("ok:{text}"))
        })
    }))
    .await;

    let gw_t1 = gw.clone();
    let t1 =
        tokio::spawn(async move { gw_t1.route_message(&chat_msg("chat1", "base", true)).await });
    entered.notified().await;
    gw.route_message(&chat_msg("chat1", "/learn queued skill", true))
        .await
        .unwrap();
    assert_eq!(calls.lock().unwrap().as_slice(), ["base"]);
    release.notify_one();
    t1.await.unwrap().unwrap();
    let recorded = calls.lock().unwrap().clone();
    assert_eq!(recorded.len(), 2);
    assert!(recorded[1].contains("queued skill"));
}

#[tokio::test]
async fn cancelled_turn_cleanup_revokes_approval_when_active_already_cleared() {
    use hermes_tools::gateway_approval::{self as ga, GatewayApprovalBinding, Resolution};

    let (gw, sessions, _) = setup_fencing_gateway("queue").await;
    let key = sessions.compose_session_key("test", "cleanup-cleared", "user1");
    let admitted = sessions
        .admit_session("test", "cleanup-cleared", "user1", None)
        .await
        .unwrap();
    ga::clear(&key);
    let binding = GatewayApprovalBinding {
        session_key: key.clone(),
        user_id: "user1".into(),
        generation: Default::default(),
        notify: ga::notify_with(|_| async { true }),
    };
    let (cmd, args) = (
        "echo deferred-revoke",
        serde_json::json!({"command": "echo deferred-revoke"}),
    );
    assert!(ga::authorise(&binding, cmd, &args).await.is_err());
    assert_eq!(ga::approve(&key, "user1"), Resolution::Resolved);
    let mut busy = gw.busy_sessions.write().await;
    let permit = busy.try_claim_exclusive_turn(&key).unwrap();
    busy.complete_active(&key, ProcessingOutcome::Cancelled);
    drop(busy);
    CancelledTurnCleanup {
        busy_sessions: Arc::clone(&gw.busy_sessions),
        session_key: key.clone(),
        active_cleared: true,
        approval: Some(ApprovalGrantCleanup {
            session_manager: Arc::clone(&sessions),
            generation: admitted.generation,
            grant_cutoff: std::time::Instant::now(),
        }),
        permit: Some(permit),
    }
    .run()
    .await;
    let compress = gw.busy_sessions.write().await.try_claim_compress(&key);
    assert!(compress.is_some());
    assert!(ga::authorise(&binding, cmd, &args).await.is_err());
    ga::clear(&key);
}
