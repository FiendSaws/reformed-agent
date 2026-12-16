//! Unit tests for gateway `/stop` subagent continuation cancellation hook.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use hermes_config::session::SessionConfig;

use super::{
    format_stop_continuation_outcome, Gateway, GatewayConfig, IncomingMessage,
    StopContinuationOutcome,
};
use crate::commands::GatewayCommandResult;
use crate::dm::DmManager;
use crate::session::SessionManager;
use crate::{GatewayError, ParseMode, PlatformAdapter};

struct CaptureAdapter(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl PlatformAdapter for CaptureAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        Ok(())
    }
    async fn stop(&self) -> Result<(), GatewayError> {
        Ok(())
    }
    async fn send_message(
        &self,
        _chat_id: &str,
        text: &str,
        _parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        self.0.lock().unwrap().push(text.to_string());
        Ok(())
    }
    async fn edit_message(
        &self,
        _chat_id: &str,
        _message_id: &str,
        _text: &str,
    ) -> Result<(), GatewayError> {
        Ok(())
    }
    async fn send_file(
        &self,
        _chat_id: &str,
        _path: &str,
        _caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        Ok(())
    }
    fn is_running(&self) -> bool {
        true
    }
    fn platform_name(&self) -> &str {
        "test"
    }
}

#[tokio::test]
async fn gateway_stop_command_invokes_continuation_handler_with_key_and_session_id() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let seen_ids = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
    let gw = Gateway::new(
        Arc::clone(&session_mgr),
        DmManager::with_pair_behavior(),
        GatewayConfig::default(),
    );
    gw.register_adapter("test", Arc::new(CaptureAdapter(Arc::clone(&sent))))
        .await;

    let seen_clone = Arc::clone(&seen_ids);
    gw.set_session_stop_continuation_handler(Arc::new(move |ids| {
        seen_clone.lock().unwrap().push(ids.to_vec());
        StopContinuationOutcome {
            pending_locked_ids: vec!["gw-live-2".to_string()],
            had_error: false,
        }
    }))
    .await;

    let session_key = session_mgr.compose_session_key("test", "chat-s3", "user-s3");
    let session = session_mgr
        .get_or_create_session("test", "chat-s3", "user-s3")
        .await;
    let incoming = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat-s3".into(),
        user_id: "user-s3".into(),
        text: "/stop".into(),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };

    let handled = gw
        .apply_command_result(
            &incoming,
            &session_key,
            GatewayCommandResult::StopAgent("Stopped.".into()),
            None,
            None,
        )
        .await
        .expect("apply StopAgent");
    assert!(handled);

    let recorded = seen_ids.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0], vec![session_key, session.id]);

    let replies = sent.lock().unwrap();
    assert!(
        replies[0].contains("Stopped.")
            && replies[0].contains(
                "1 background subagent(s) still finishing and pending cancellation: gw-live-2"
            ),
        "unexpected reply: {}",
        replies[0]
    );
}

#[test]
fn format_stop_continuation_outcome_covers_pending_error_and_clean_paths() {
    let pending = format_stop_continuation_outcome(&StopContinuationOutcome {
        pending_locked_ids: vec!["c1".into(), "c2".into()],
        had_error: true,
    });
    assert!(pending.contains("2 background subagent(s)"));
    assert!(pending.contains("c1, c2"));

    let err = format_stop_continuation_outcome(&StopContinuationOutcome {
        pending_locked_ids: Vec::new(),
        had_error: true,
    });
    assert!(err.contains("Could not update persisted background subagent records"));

    let clean = format_stop_continuation_outcome(&StopContinuationOutcome::default());
    assert!(clean.is_empty());
}
