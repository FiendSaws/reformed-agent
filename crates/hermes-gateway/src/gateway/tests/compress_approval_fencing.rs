use super::compress_fencing::{
    chat_msg, latest_user_text, sent_for, setup_fencing_gateway, wait_for_fence, FencingPauseHook,
};
use super::*;
use hermes_tools::gateway_approval::{self, GatewayApprovalBinding, Resolution};
use tokio::sync::Notify;

#[derive(Default)]
struct SteerProbe {
    steers: Mutex<Vec<String>>,
}

impl ActiveSessionControl for SteerProbe {
    fn steer(&self, message: &str) -> bool {
        self.steers.lock().unwrap().push(message.to_string());
        true
    }
}

fn approval_binding(key: &str, user_id: &str) -> GatewayApprovalBinding {
    GatewayApprovalBinding {
        session_key: key.to_string(),
        user_id: user_id.to_string(),
        generation: Default::default(),
        notify: gateway_approval::notify_with(|_| async { true }),
    }
}

async fn seed_pending_approval(key: &str, user_id: &str, cmd: &str) {
    gateway_approval::clear(key);
    let binding = approval_binding(key, user_id);
    let err = gateway_approval::authorise(&binding, cmd, &serde_json::json!({"command": cmd}))
        .await
        .unwrap_err();
    assert!(err.contains("shown it"), "{err}");
}

async fn install_hold_handler(
    gw: &Gateway,
    calls: Arc<Mutex<Vec<String>>>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
) {
    gw.set_message_handler(Arc::new(move |msgs| {
        let (calls, entered, release) = (calls.clone(), entered.clone(), release.clone());
        Box::pin(async move {
            let text = latest_user_text(&msgs);
            calls.lock().unwrap().push(text.clone());
            if text.starts_with("hold-") {
                entered.notify_one();
                release.notified().await;
            }
            Ok(format!("ok:{text}"))
        })
    }))
    .await;
}

async fn setup_bot_policy_gateway() -> (Arc<Gateway>, PlatformAccessPolicy, Arc<Mutex<Vec<String>>>)
{
    let (gw, _, sent) = setup_fencing_gateway("queue").await;
    gw.register_adapter("discord", Arc::new(TestAdapter { messages: sent }))
        .await;
    let mut policy = PlatformAccessPolicy {
        group_mode: GroupAccessMode::Allowlist,
        bot_sender_bypasses_allowlist: true,
        ..Default::default()
    };
    policy.allowed_users.insert("human-1".into());
    policy.allowed_users.insert("human-2".into());
    gw.set_platform_access_policies(HashMap::from([("discord".into(), policy.clone())]))
        .await;
    (gw, policy, Arc::new(Mutex::new(Vec::new())))
}

fn discord_group_msg(chat_id: &str, user_id: &str, text: &str) -> IncomingMessage {
    let mut msg = chat_msg(chat_id, text, false);
    msg.platform = "discord".into();
    msg.user_id = user_id.into();
    msg
}

#[tokio::test]
async fn approve_waiting_on_compress_fence_preserves_pending_when_cancelled() {
    let (gw, sessions, _) = setup_fencing_gateway("queue").await;
    let key = sessions.compose_session_key("test", "app-cancel", "user1");
    let _ = sessions
        .admit_session("test", "app-cancel", "user1", None)
        .await;
    seed_pending_approval(&key, "user1", "echo fenced-approve").await;
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let c_ref = calls.clone();
    gw.set_message_handler(Arc::new(move |msgs| {
        let c_ref = c_ref.clone();
        Box::pin(async move {
            c_ref.lock().unwrap().push(latest_user_text(&msgs));
            Ok("retried".into())
        })
    }))
    .await;

    let permit = gw
        .busy_sessions
        .write()
        .await
        .try_claim_compress(&key)
        .unwrap();
    let gw_a = gw.clone();
    let blocked = tokio::spawn(async move {
        gw_a.route_message(&chat_msg("app-cancel", "/approve", true))
            .await
    });
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    blocked.abort();
    assert!(blocked.await.is_err());
    drop(permit);

    gw.route_message(&chat_msg("app-cancel", "/approve", true))
        .await
        .unwrap();
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        [gateway_approval::APPROVED_RETRY_MESSAGE]
    );
    gateway_approval::clear(&key);
}

#[tokio::test]
async fn approve_does_not_steer_into_active_turn_and_runs_exclusively() {
    let (gw, sessions, _) = setup_fencing_gateway("steer").await;
    let key = sessions.compose_session_key("test", "app-steer", "user1");
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let probe = Arc::new(SteerProbe::default());
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    install_hold_handler(&gw, calls.clone(), entered.clone(), release.clone()).await;

    let gw_t1 = gw.clone();
    let t1 = tokio::spawn(async move {
        gw_t1
            .route_message(&chat_msg("app-steer", "hold-turn", true))
            .await
    });
    entered.notified().await;
    gw.busy_sessions
        .write()
        .await
        .attach_control(&key, probe.clone());
    seed_pending_approval(&key, "user1", "echo steer-isolated").await;

    gw.route_message(&chat_msg("app-steer", "normal-steer", true))
        .await
        .unwrap();
    assert_eq!(probe.steers.lock().unwrap().as_slice(), ["normal-steer"]);

    let gw_a = gw.clone();
    let approve = tokio::spawn(async move {
        gw_a.route_message(&chat_msg("app-steer", "/approve", true))
            .await
    });
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(probe.steers.lock().unwrap().as_slice(), ["normal-steer"]);
    release.notify_one();
    t1.await.unwrap().unwrap();
    approve.await.unwrap().unwrap();
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        ["hold-turn", gateway_approval::APPROVED_RETRY_MESSAGE]
    );
    gateway_approval::clear(&key);
}

#[tokio::test]
async fn approve_cancelled_before_agent_turn_revokes_unused_grant_both_paths() {
    for (chat, hold_busy) in [("app-revoke-sync", false), ("app-revoke-async", true)] {
        let (gw, sessions, _) = setup_fencing_gateway("queue").await;
        let key = sessions.compose_session_key("test", chat, "user1");
        let _ = sessions.admit_session("test", chat, "user1", None).await;
        seed_pending_approval(&key, "user1", "echo revoke-grant").await;
        let rt_hold = gw.runtime_state.write().await;

        let gw_a = gw.clone();
        let chat_owned = chat.to_string();
        let approve = tokio::spawn(async move {
            gw_a.route_message(&chat_msg(&chat_owned, "/approve", true))
                .await
        });
        wait_for_fence("/approve did not claim the turn", async {
            while !gw.busy_sessions.read().await.is_active(&key) {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let busy_hold = if hold_busy {
            Some(gw.busy_sessions.read().await)
        } else {
            None
        };
        approve.abort();
        assert!(approve.await.is_err());
        drop(busy_hold);
        drop(rt_hold);
        wait_for_fence("aborted /approve did not release the turn", async {
            while gw.busy_sessions.read().await.is_active(&key) {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let cmd = "echo revoke-grant";
        assert!(gateway_approval::authorise(
            &approval_binding(&key, "user1"),
            cmd,
            &serde_json::json!({"command": cmd})
        )
        .await
        .is_err());
        gateway_approval::clear(&key);
    }
}

#[tokio::test]
async fn approve_rejections_cover_missing_and_non_requester() {
    let (gw, sessions, sent) = setup_fencing_gateway("queue").await;
    let key = sessions.compose_session_key("test", "app-rej", "user1");
    let _ = sessions
        .admit_session("test", "app-rej", "user1", None)
        .await;
    gateway_approval::clear(&key);
    gw.route_message(&chat_msg("app-rej", "/approve", true))
        .await
        .unwrap();
    assert!(sent_for(&sent, "app-rej")[0].contains("No command is waiting"));

    seed_pending_approval(&key, "other-user", "echo other").await;
    gw.route_message(&chat_msg("app-rej", "/approve", true))
        .await
        .unwrap();
    assert!(sent_for(&sent, "app-rej")[1].contains("Only the user who asked"));
    assert_eq!(
        gateway_approval::deny(&key, "other-user"),
        Resolution::Resolved
    );
}

#[tokio::test]
async fn reset_invalidation_stops_reserved_replay_at_claim_boundary() {
    let (gw, sessions, _) = setup_fencing_gateway("queue").await;
    let pause = Arc::new(FencingPauseHook::default());
    let mut hooks = HookRegistry::new();
    hooks.register_in_process("command:learn", pause.clone());
    gw.set_hook_registry(Arc::new(hooks)).await;
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    install_hold_handler(&gw, calls.clone(), entered, release).await;

    let inv_key = sessions.compose_session_key("test", "inv-claim", "user1");
    gw.busy_sessions.write().await.queue_message(
        &inv_key,
        Gateway::incoming_to_busy_event(
            &chat_msg("inv-claim", "/learn stale", true),
            "/learn stale",
        ),
    );
    let gw_d = gw.clone();
    let drain = tokio::spawn(async move {
        gw_d.route_message(&chat_msg("inv-claim", "fresh", true))
            .await
    });
    wait_for_fence(
        "queued /learn did not reach the hook",
        pause.entered.notified(),
    )
    .await;
    gw.route_message(&chat_msg("inv-claim", "/reset", true))
        .await
        .unwrap();
    pause.resume.notify_one();
    drain.await.unwrap().unwrap();
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn busy_queue_preserves_bot_sender_after_human_turn() {
    let (gw, _, calls) = setup_bot_policy_gateway().await;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    install_hold_handler(&gw, calls.clone(), entered.clone(), release.clone()).await;

    let h1 = discord_group_msg("grp1", "human-1", "hold-h1");
    let bot = discord_group_msg("grp1", "bot-user", "from-bot");
    let gw_1 = gw.clone();
    let t1 = tokio::spawn(async move {
        gw_1.route_message_from_sender(&h1, IncomingSender::human())
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    gw.route_message_from_sender(&bot, IncomingSender::bot())
        .await
        .unwrap();
    release.notify_one();
    t1.await.unwrap().unwrap();
    assert_eq!(*calls.lock().unwrap(), ["hold-h1", "from-bot"]);
}

#[tokio::test]
async fn busy_queue_does_not_escalate_human_sender_after_bot_turn() {
    let (gw, mut policy, calls) = setup_bot_policy_gateway().await;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    install_hold_handler(&gw, calls.clone(), entered.clone(), release.clone()).await;

    let b_hold = discord_group_msg("grp2", "bot-user", "hold-bot");
    let h2 = discord_group_msg("grp2", "human-2", "human-revoked");
    let gw_2 = gw.clone();
    let t2 = tokio::spawn(async move {
        gw_2.route_message_from_sender(&b_hold, IncomingSender::bot())
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    gw.route_message_from_sender(&h2, IncomingSender::human())
        .await
        .unwrap();
    policy.allowed_users.remove("human-2");
    gw.set_platform_access_policies(HashMap::from([("discord".into(), policy)]))
        .await;
    release.notify_one();
    t2.await.unwrap().unwrap();
    assert_eq!(*calls.lock().unwrap(), ["hold-bot"]);
}

#[tokio::test]
async fn approve_rejects_replacement_command_arriving_while_waiting_on_fence() {
    let (gw, sessions, sent) = setup_fencing_gateway("queue").await;
    let key = sessions.compose_session_key("test", "app-swap", "user1");
    let _ = sessions
        .admit_session("test", "app-swap", "user1", None)
        .await;
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    install_hold_handler(&gw, calls.clone(), entered, release).await;

    seed_pending_approval(&key, "user1", "echo first-cmd").await;
    let permit = gw
        .busy_sessions
        .write()
        .await
        .try_claim_compress(&key)
        .unwrap();
    let gw_a = gw.clone();
    let blocked = tokio::spawn(async move {
        gw_a.route_message(&chat_msg("app-swap", "/approve", true))
            .await
    });
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(gateway_approval::deny(&key, "user1"), Resolution::Resolved);
    seed_pending_approval(&key, "user1", "echo second-cmd").await;
    let second_id = gateway_approval::pending_request_id(&key, "user1").unwrap();
    drop(permit);

    blocked.await.unwrap().unwrap();
    assert!(calls.lock().unwrap().is_empty());
    assert!(sent_for(&sent, "app-swap")[0].contains("No command is waiting"));
    assert_eq!(
        gateway_approval::pending_request_id(&key, "user1"),
        Ok(second_id)
    );
    gateway_approval::clear(&key);
}

#[tokio::test]
async fn stale_origin_generation_replay_drops_silently() {
    let (gw, sessions, _) = setup_fencing_gateway("queue").await;
    let key = sessions.compose_session_key("test", "gen-drop", "user1");
    let first_gen = sessions
        .admit_session("test", "gen-drop", "user1", None)
        .await
        .unwrap()
        .generation;
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    install_hold_handler(&gw, calls.clone(), entered, release).await;

    gw.busy_sessions.write().await.queue_message_for_generation(
        &key,
        Gateway::incoming_to_busy_event(&chat_msg("gen-drop", "stale-gen", true), "stale-gen"),
        first_gen,
    );
    sessions.reset_session(&key).await;
    gw.route_message(&chat_msg("gen-drop", "fresh-gen", true))
        .await
        .unwrap();
    assert_eq!(*calls.lock().unwrap(), ["fresh-gen"]);
}

async fn wait_for_reset(sessions: &SessionManager, key: &str, old: SessionGeneration) {
    wait_for_fence("/reset did not invalidate the old generation", async {
        while sessions
            .with_current_generation(key, Some(old.clone()), || ())
            .await
            .is_some()
        {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

#[tokio::test]
async fn aborted_reset_still_invalidates_queued_busy_state() {
    let (gw, sessions, _) = setup_fencing_gateway("queue").await;
    let key = sessions.compose_session_key("test", "reset-abort", "user1");
    let pre_reset_gen = sessions
        .admit_session("test", "reset-abort", "user1", None)
        .await
        .unwrap()
        .generation;
    gw.busy_sessions.write().await.queue_message(
        &key,
        Gateway::incoming_to_busy_event(&chat_msg("reset-abort", "pre-reset", true), "pre-reset"),
    );
    let busy_read = gw.busy_sessions.read().await;
    let gw_r = gw.clone();
    let reset = tokio::spawn(async move {
        gw_r.route_message(&chat_msg("reset-abort", "/reset", true))
            .await
    });
    wait_for_reset(&sessions, &key, pre_reset_gen).await;
    reset.abort();
    assert!(reset.await.is_err());
    drop(busy_read);
    wait_for_fence("aborted /reset did not clear the queue", async {
        while gw.busy_sessions.read().await.pending_len(&key) > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

#[tokio::test]
async fn reset_invalidation_preserves_replacement_generation_queued_before_cleanup() {
    let (gw, sessions, _) = setup_fencing_gateway("queue").await;
    let chat = "reset-gen-keep";
    let key = sessions.compose_session_key("test", chat, "user1");
    let admit = || sessions.admit_session("test", chat, "user1", None);
    let pre_gen = admit().await.unwrap().generation;
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    install_hold_handler(&gw, calls.clone(), entered, release).await;
    let q_ev = |txt: &str| Gateway::incoming_to_busy_event(&chat_msg(chat, txt, true), txt);

    let mut busy_hold = gw.busy_sessions.write().await;
    busy_hold.queue_message_for_generation(&key, q_ev("stale"), pre_gen.clone());
    let gw_r = gw.clone();
    let reset =
        tokio::spawn(async move { gw_r.route_message(&chat_msg(chat, "/reset", true)).await });
    wait_for_reset(&sessions, &key, pre_gen).await;
    let post_gen = admit().await.unwrap().generation;
    busy_hold.queue_message_for_generation(&key, q_ev("post-reset"), post_gen);
    drop(busy_hold);
    reset.await.unwrap().unwrap();
    gw.route_message(&chat_msg(chat, "after", true))
        .await
        .unwrap();
    assert_eq!(*calls.lock().unwrap(), ["post-reset", "after"]);
}
