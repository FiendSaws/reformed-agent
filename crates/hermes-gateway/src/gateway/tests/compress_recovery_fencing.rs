use super::compress_fencing::{
    chat_msg, seed_long_history, setup_fencing_gateway, wait_for_fence, FencingPauseHook,
};
use super::*;
use crate::reply_recovery::{self, PendingReply};

fn pending_record(session_key: &str, process: &str) -> PendingReply {
    PendingReply {
        session_key: session_key.to_string(),
        platform: "test".to_string(),
        chat_id: "chat1".to_string(),
        thread_id: None,
        process: process.to_string(),
        reply: Some("unsent".to_string()),
        attempts: 0,
    }
}

#[tokio::test]
async fn compress_succeeds_when_recovery_disabled_empty_or_only_unrelated_sessions() {
    let (gw_off, sessions_off, sent_off) = setup_fencing_gateway("queue").await;
    let key_off = seed_long_history(&sessions_off, "chat1").await;
    gw_off
        .route_message(&chat_msg("chat1", "/compress", true))
        .await
        .unwrap();
    assert!(sessions_off.get_messages(&key_off).await.len() < 28);
    assert!(sent_off.lock().unwrap()[0].1.contains("Context compressed"));

    let tmp = tempfile::tempdir().unwrap();
    let (gw, sessions, sent) = setup_fencing_gateway("queue").await;
    gw.enable_reply_recovery(tmp.path(), |_| false);
    let dir = reply_recovery::records_dir(tmp.path());
    let key = seed_long_history(&sessions, "chat1").await;
    let other_key = sessions.compose_session_key("test", "other-chat", "user1");

    let _other_root = reply_recovery::write(
        &dir,
        &pending_record(&other_key, &reply_recovery::this_process()),
    )
    .unwrap();
    let _other_old = reply_recovery::write(&dir, &pending_record(&other_key, "1-1")).unwrap();
    assert_eq!(reply_recovery::take_over(&dir, |_| false), 1);

    gw.route_message(&chat_msg("chat1", "/compress", true))
        .await
        .unwrap();
    assert!(sessions.get_messages(&key).await.len() < 28);
    assert!(sent.lock().unwrap()[0].1.contains("Context compressed"));
}

#[tokio::test]
async fn compress_refuses_root_and_recovering_takeover_records_without_mutation() {
    let tmp = tempfile::tempdir().unwrap();
    let (gw, sessions, sent) = setup_fencing_gateway("queue").await;
    gw.enable_reply_recovery(tmp.path(), |_| false);
    let dir = reply_recovery::records_dir(tmp.path());
    let key = seed_long_history(&sessions, "chat1").await;

    let root_rec =
        reply_recovery::write(&dir, &pending_record(&key, &reply_recovery::this_process()))
            .unwrap();
    gw.route_message(&chat_msg("chat1", "/compress", true))
        .await
        .unwrap();
    assert_eq!(sessions.get_messages(&key).await.len(), 28);
    assert_eq!(
        sent.lock().unwrap().last().unwrap().1,
        COMPRESS_BUSY_OR_RECOVERY_REFUSAL
    );
    reply_recovery::finish(&dir, &root_rec);

    let _stopped = reply_recovery::write(&dir, &pending_record(&key, "1-1")).unwrap();
    assert_eq!(reply_recovery::take_over(&dir, |_| false), 1);
    gw.route_message(&chat_msg("chat1", "/compress", true))
        .await
        .unwrap();
    assert_eq!(sessions.get_messages(&key).await.len(), 28);
    assert_eq!(
        sent.lock().unwrap().last().unwrap().1,
        COMPRESS_BUSY_OR_RECOVERY_REFUSAL
    );
    for (p, _) in reply_recovery::recovering(&dir) {
        reply_recovery::mark_delivered(&dir, &p);
    }

    gw.route_message(&chat_msg("chat1", "/compress", true))
        .await
        .unwrap();
    assert!(sessions.get_messages(&key).await.len() < 28);
    assert!(sent
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .1
        .contains("Context compressed"));
}

#[tokio::test]
async fn compress_refuses_corrupt_and_ambiguous_records_leaving_bytes_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let (gw, sessions, sent) = setup_fencing_gateway("queue").await;
    gw.enable_reply_recovery(tmp.path(), |_| false);
    let dir = reply_recovery::records_dir(tmp.path());
    let key = seed_long_history(&sessions, "chat1").await;
    let prefix = reply_recovery::session_key_prefix(&key);
    std::fs::create_dir_all(reply_recovery::recovering_dir(&dir)).unwrap();

    let raw = b"corrupt-payload-must-remain-intact";
    for path in [
        dir.join(format!("{prefix}-77-0.json")),
        reply_recovery::recovering_dir(&dir).join(format!("{prefix}-77-0-77.json")),
        dir.join("mystery.json"),
    ] {
        std::fs::write(&path, raw).unwrap();
        gw.route_message(&chat_msg("chat1", "/compress", true))
            .await
            .unwrap();
        assert_eq!(sessions.get_messages(&key).await.len(), 28);
        assert_eq!(
            sent.lock().unwrap().last().unwrap().1,
            COMPRESS_BUSY_OR_RECOVERY_REFUSAL
        );
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        std::fs::remove_file(&path).unwrap();
    }
}

#[tokio::test]
async fn compress_succeeds_without_creating_missing_recovery_dir_or_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let (gw, sessions, sent) = setup_fencing_gateway("queue").await;
    gw.enable_reply_recovery(tmp.path(), |_| false);
    let dir = reply_recovery::records_dir(tmp.path());
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!dir.exists());
    let key = seed_long_history(&sessions, "chat1").await;
    gw.route_message(&chat_msg("chat1", "/compress", true))
        .await
        .unwrap();
    assert!(sessions.get_messages(&key).await.len() < 28);
    assert!(sent.lock().unwrap()[0].1.contains("Context compressed"));
    assert!(!dir.exists());
    assert!(!dir.join(".lock").exists());
}

fn acquire_recovery_dir_lock(dir: &std::path::Path) -> std::fs::File {
    std::fs::create_dir_all(dir).unwrap();
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(".lock"))
        .unwrap();
    lock_file.lock().unwrap();
    lock_file
}

async fn wait_until_compress_claimable(gw: &Gateway, key: &str) {
    while gw
        .busy_sessions
        .write()
        .await
        .try_claim_compress(key)
        .is_none()
    {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn cancel_during_reply_begin_keeps_fence_until_blocking_write_finishes() {
    let tmp = tempfile::tempdir().unwrap();
    let (gw, sessions, sent) = setup_fencing_gateway("queue").await;
    gw.enable_reply_recovery(tmp.path(), |_| false);
    let lock_file = acquire_recovery_dir_lock(&reply_recovery::records_dir(tmp.path()));

    let key = seed_long_history(&sessions, "chat1").await;
    let gw_turn = gw.clone();
    let turn = tokio::spawn(async move {
        gw_turn
            .route_message(&chat_msg("chat1", "trigger", true))
            .await
    });
    while !gw.busy_sessions.read().await.is_active(&key) {
        tokio::task::yield_now().await;
    }
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    turn.abort();
    assert!(turn.await.is_err());
    assert!(!gw.busy_sessions.read().await.is_active(&key));
    assert!(gw
        .busy_sessions
        .write()
        .await
        .try_claim_compress(&key)
        .is_none());
    drop(lock_file);
    wait_until_compress_claimable(&gw, &key).await;
    gw.route_message(&chat_msg("chat1", "/compress", true))
        .await
        .unwrap();
    assert_eq!(
        sent.lock().unwrap().last().unwrap().1,
        COMPRESS_BUSY_OR_RECOVERY_REFUSAL
    );
    assert_eq!(sessions.get_messages(&key).await.len(), 29);
}

#[tokio::test]
async fn stale_generation_compress_refusals_stay_silent_after_reset() {
    for with_recovery in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let (gw, sessions, sent) = setup_fencing_gateway("queue").await;
        let key = seed_long_history(&sessions, "chat1").await;
        let pause = Arc::new(FencingPauseHook::default());
        assert_eq!(pause.name(), "fencing-pause");
        let mut hooks = HookRegistry::new();
        hooks.register_in_process("command:compress", pause.clone());
        gw.set_hook_registry(Arc::new(hooks)).await;

        let _held_permit = if with_recovery {
            gw.enable_reply_recovery(tmp.path(), |_| false);
            let dir = reply_recovery::records_dir(tmp.path());
            reply_recovery::write(&dir, &pending_record(&key, "1-1")).unwrap();
            None
        } else {
            Some(
                gw.busy_sessions
                    .write()
                    .await
                    .try_claim_compress(&key)
                    .unwrap(),
            )
        };
        let gw_c = gw.clone();
        let compress = tokio::spawn(async move {
            gw_c.route_message(&chat_msg("chat1", "/compress", true))
                .await
        });
        wait_for_fence("/compress did not reach the hook", pause.entered.notified()).await;
        sessions.reset_session(&key).await;
        pause.resume.notify_one();
        compress.await.unwrap().unwrap();
        assert!(sent.lock().unwrap().is_empty());
    }
}
