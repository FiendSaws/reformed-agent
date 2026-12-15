//! Discord Bot API adapter.
//!
//! Implements the `PlatformAdapter` trait for Discord using the REST API
//! for message operations and the Gateway WebSocket for receiving events.
//! Supports message splitting at 2000 characters, file uploads via
//! multipart form data, embeds, threads, reactions, slash commands, and
//! Gateway event handling (IDENTIFY, HEARTBEAT, RESUME, READY,
//! MESSAGE_CREATE, MESSAGE_UPDATE, INTERACTION_CREATE, VOICE_STATE_UPDATE,
//! MESSAGE_REACTION_ADD, MESSAGE_REACTION_REMOVE).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tracing::{debug, error, info, warn};

use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter, SendMessageOptions};

use crate::adapter::{describe_secret, AdapterProxyConfig, BasePlatformAdapter};
use crate::pairing::{PairingManager, PairingState};

/// Maximum message length for Discord (2000 characters).
const MAX_MESSAGE_LENGTH: usize = 2000;

/// Discord API base URL.
const DISCORD_API_BASE: &str = "https://discord.com/api/v10";
const DISCORD_APPLICATION_COMMAND_LIMIT: usize = 100;
const DISCORD_NONCONVERSATIONAL_STATE_FILENAME: &str = "discord_nonconversational_messages.json";

// ---------------------------------------------------------------------------
// DiscordConfig
// ---------------------------------------------------------------------------

mod core_config;
pub use core_config::*;
mod history_context;
pub use history_context::*;
mod channel_auth;
pub use channel_auth::*;
include!("discord/command_media.rs");
mod trackers;
pub use trackers::*;
// ---------------------------------------------------------------------------
// Discord Gateway opcodes & payload
// ---------------------------------------------------------------------------

include!("discord/gateway_state.rs");

// ---------------------------------------------------------------------------
// Typed dispatch events
// ---------------------------------------------------------------------------

/// A strongly-typed dispatch event produced by [`DiscordAdapter::parse_dispatch`].
#[derive(Debug, Clone)]
pub enum DispatchEvent {
    MessageCreate(IncomingDiscordMessage),
    MessageUpdate(MessageUpdateEvent),
    InteractionCreate(InteractionData),
    ReactionAdd(ReactionEvent),
    ReactionRemove(ReactionEvent),
    VoiceStateUpdate(VoiceState),
}

// ---------------------------------------------------------------------------
// PlatformAdapter trait impl
// ---------------------------------------------------------------------------

#[async_trait]
impl PlatformAdapter for DiscordAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        info!(
            "Discord adapter starting (token: {})",
            describe_secret(&self.config.token)
        );
        self.base.mark_running();
        self.start_liveness_probe();
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        info!("Discord adapter stopping");
        self.stop_liveness_probe();
        self.base.mark_stopped();
        self.stop_signal.notify_one();
        Ok(())
    }

    async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        _parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        self.send_text(chat_id, text).await?;
        Ok(())
    }

    async fn send_message_with_options(
        &self,
        chat_id: &str,
        text: &str,
        _parse_mode: Option<ParseMode>,
        options: SendMessageOptions,
    ) -> Result<(), GatewayError> {
        let metadata = discord_metadata_from_send_options(&options);
        self.send_text_with_metadata(chat_id, text, metadata.as_ref())
            .await?;
        Ok(())
    }

    async fn send_or_update_status(
        &self,
        chat_id: &str,
        _status_key: &str,
        text: &str,
        _parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        let metadata = DiscordSendMetadata::non_conversational();
        self.send_text_with_metadata(chat_id, text, Some(&metadata))
            .await?;
        Ok(())
    }

    async fn edit_message(
        &self,
        chat_id: &str,
        message_id: &str,
        text: &str,
    ) -> Result<(), GatewayError> {
        self.edit_text(chat_id, message_id, text).await
    }

    async fn send_file(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        self.upload_file(chat_id, file_path, caption).await?;
        Ok(())
    }

    async fn send_file_with_options(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
        options: SendMessageOptions,
    ) -> Result<(), GatewayError> {
        let metadata = discord_metadata_from_send_options(&options);
        self.upload_file_with_metadata(chat_id, file_path, caption, metadata.as_ref())
            .await?;
        Ok(())
    }

    async fn rename_thread(&self, thread_id: &str, title: &str) -> Result<bool, GatewayError> {
        self.rename_thread_channel(thread_id, title).await?;
        Ok(true)
    }

    async fn send_image_url(
        &self,
        chat_id: &str,
        image_url: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        self.send_image_url_with_metadata(chat_id, image_url, caption, None)
            .await?;
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.base.is_running() && !self.liveness_failed.load(Ordering::SeqCst)
    }

    fn splits_long_messages(&self) -> bool {
        true
    }

    fn platform_name(&self) -> &str {
        "discord"
    }
}

// ---------------------------------------------------------------------------
// Utility functions
// ---------------------------------------------------------------------------

/// Split a message into chunks that fit within the given max length.
fn split_message(text: &str, max_len: usize) -> Vec<String> {
    if text.chars().count() <= max_len {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for segment in text.split_inclusive('\n') {
        let segment_len = segment.chars().count();
        if current_len + segment_len <= max_len {
            current.push_str(segment);
            current_len += segment_len;
            continue;
        }

        if !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
            current_len = 0;
        }

        if segment_len <= max_len {
            current.push_str(segment);
            current_len = segment_len;
            continue;
        }

        for ch in segment.chars() {
            if current_len == max_len {
                chunks.push(std::mem::take(&mut current));
                current_len = 0;
            }
            current.push(ch);
            current_len += 1;
        }
    }

    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// URL-encode a unicode emoji for use in reaction endpoints.
pub fn encode_emoji(emoji: &str) -> String {
    percent_encode_emoji(emoji)
}

fn percent_encode_emoji(s: &str) -> String {
    let mut out = String::new();
    for byte in s.as_bytes() {
        if byte.is_ascii_alphanumeric() || *byte == b'-' || *byte == b'_' || *byte == b':' {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cov_tests {
    use super::*;

    fn test_config(api_base_url: Option<String>) -> DiscordConfig {
        DiscordConfig {
            token: concat!("fixture", "-bot-token").into(),
            application_id: Some("app1".into()),
            proxy: AdapterProxyConfig::default(),
            api_base_url,
            liveness_interval_seconds: 60.0,
            liveness_failure_threshold: 2,
            require_mention: false,
            intents: default_intents(),
            reply_to_mode: default_reply_to_mode(),
            channel_controls: DiscordChannelControls::default(),
            channel_skill_bindings: Vec::new(),
        }
    }

    #[test]
    fn discord_pure_helpers_and_trackers_edge_cases() {
        // channel_auth
        assert!(scalar_json_to_discord_id(&serde_json::json!(true)).is_none());
        assert!(bool_from_json(Some(&serde_json::json!(true)), false));
        assert!(bool_from_json(Some(&serde_json::json!(1)), false));
        let controls: DiscordChannelControls = serde_json::from_str("{}").unwrap();
        assert!(controls.auto_thread);
        assert!(controls.allows_free_response(&DiscordChannelContext::dm("dm1")));
        assert!(!id_matches_any(" ", &BTreeSet::from(["1".to_string()])));
        assert!(!id_matches_any("1", &BTreeSet::from([" ".to_string()])));

        let mut policy = DiscordInteractionAuthPolicy::default();
        policy.allowed_role_ids.insert("r1".into());
        let subject_no_guild = DiscordInteractionSubject {
            user_id: Some("u1".into()),
            role_ids: BTreeSet::from(["r1".to_string()]),
            role_guild_id: None,
        };
        assert_eq!(
            policy.authorize_slash(&subject_no_guild, None, Some("g1"), None),
            DiscordAuthDecision::Deny(DiscordAuthDenyReason::AllowedUsersOrRoles)
        );
        let mut ignored_policy = DiscordInteractionAuthPolicy::default();
        ignored_policy.ignored_channels.insert("c1".into());
        assert_eq!(
            ignored_policy.authorize_slash(&subject_no_guild, None, Some("g1"), None),
            DiscordAuthDecision::Deny(DiscordAuthDenyReason::IgnoredChannels)
        );
        let open_policy = DiscordInteractionAuthPolicy::default();
        assert_eq!(
            open_policy.authorize_slash(&subject_no_guild, None, None, None),
            DiscordAuthDecision::Allow
        );
        assert!(discord_component_allows_with_pairing(
            &open_policy,
            &subject_no_guild,
            None
        ));
        let empty_subject = DiscordInteractionSubject::default();
        assert!(!discord_component_allows_with_pairing(
            &policy,
            &empty_subject,
            None
        ));
        let entries = [DiscordSkillCommandEntry {
            name: "s1".into(),
            description: "desc".into(),
            command_key: "/s1".into(),
        }];
        assert_eq!(
            discord_skill_command_decision(
                &open_policy,
                &subject_no_guild,
                None,
                None,
                None,
                &entries,
                DiscordSkillCommandRequest {
                    requested_name: "s1",
                    args: "  ",
                },
            ),
            DiscordSkillCommandDecision::Dispatch { text: "/s1".into() }
        );
        assert!(!discord_user_identifier_requires_member_lookup("   "));

        // command_media
        let prompts = BTreeMap::from([("p1".to_string(), "parent prompt".to_string())]);
        assert_eq!(
            discord_resolve_channel_prompt(&prompts, "c1", Some("p1")),
            Some("parent prompt")
        );
        assert_eq!(strip_discord_mentions("<@123"), "<");
        let other = discord_attachment_handling("", None, 10);
        assert_eq!(other.kind, DiscordAttachmentKind::Other);
        assert!(!other.prefer_bot_session_read);
        assert_eq!(
            discord_inject_document_text("  ", "doc.txt", "body"),
            "[Content of doc.txt]:\nbody"
        );
        assert!(discord_opus_library_candidates("linux", None).is_empty());
        let dup_binding = DiscordChannelSkillBinding::from_json(
            &serde_json::json!({"id": "c1", "skills": ["a", "a"]}),
        )
        .unwrap();
        assert_eq!(dup_binding.skills, vec!["a"]);
        assert_eq!(
            DiscordChannelSkillBinding::list_from_json(Some(
                &serde_json::json!({"id": "c1", "skills": "a"})
            ))
            .len(),
            1
        );

        // core_config
        assert_eq!(
            serde_json::to_string(&DiscordSendMetadata::default()).unwrap(),
            "{}"
        );
        assert!(DiscordSendMetadata::non_conversational().non_conversational);
        assert!(!looks_like_markdown_table_separator("no-pipes"));
        assert_eq!(
            render_markdown_table_as_discord_bullets(&["a", "b"]),
            "a\nb"
        );
        assert_eq!(
            render_markdown_table_as_discord_bullets(&["| only |", "| --- |", "| v |"]),
            "| only |\n| --- |\n| v |"
        );
        assert_eq!(truncate_discord_utf16_with_suffix("abcdef", 2, "..."), "..");
        assert_eq!(
            truncate_discord_utf16_with_suffix("hello   world", 9, "..."),
            "hello..."
        );

        // gateway_state/parsing & session
        let msg = IncomingDiscordMessage {
            channel_id: "c1".into(),
            message_id: "m1".into(),
            user_id: Some("u1".into()),
            username: Some("alice".into()),
            content: "hi".into(),
            is_bot: false,
            message_type: 0,
            mention_user_ids: vec![],
            reply_to_message_id: None,
            reply_to_text: None,
            attachments: vec![],
        };
        assert!(DiscordAdapter::should_accept_message(
            &msg,
            Some("bot-1"),
            DiscordBotMessagePolicy::None
        ));
        let mut sess = GatewaySession::new();
        assert!(sess
            .handle_gateway_event(&GatewayPayload {
                op: 99,
                d: None,
                s: None,
                t: None,
            })
            .is_empty());
        assert!(!sess
            .handle_gateway_event(&GatewayPayload {
                op: opcodes::HELLO,
                d: Some(serde_json::json!({})),
                s: None,
                t: None,
            })
            .is_empty());
        assert!(!sess
            .handle_gateway_event(&GatewayPayload {
                op: opcodes::HELLO,
                d: None,
                s: None,
                t: None,
            })
            .is_empty());
        assert!(sess
            .handle_gateway_event(&GatewayPayload {
                op: opcodes::DISPATCH,
                d: None,
                s: None,
                t: None,
            })
            .is_empty());

        // history_context
        assert_eq!(discord_clarify_button_label(0, "short"), "1. short");
        let padded = format!("{}   tail", "a".repeat(75));
        assert!(discord_clarify_button_label(0, &padded).ends_with('…'));
        let cut_space = format!("{}  word  more", "a".repeat(70));
        assert!(discord_clarify_button_label(0, &cut_space).ends_with('…'));
        let empty_set = BTreeSet::new();
        let mut sys_msg = DiscordHistoryMessage::new("1", "sys", "joined");
        sys_msg.message_type = 7;
        assert!(discord_history_line(&sys_msg, true, &empty_set).is_none());
        let bot_msg = DiscordHistoryMessage::bot_message("2", "other", "hi");
        assert!(discord_history_line(&bot_msg, false, &empty_set).is_none());
        let empty_msg = DiscordHistoryMessage::new("3", "u", "   ");
        assert!(discord_history_line(&empty_msg, true, &empty_set).is_none());
        let primary = vec![
            DiscordHistoryMessage::new("m1", "u", "hello"),
            empty_msg.clone(),
        ];
        let reply = vec![
            DiscordHistoryMessage::new("m1", "u", "hello"),
            empty_msg,
            DiscordHistoryMessage::new("m2", "u", "older"),
        ];
        assert!(
            discord_format_channel_context(&primary, &reply, false, Some("m2"), &empty_set)
                .contains("older")
        );
        assert!(discord_format_channel_context(&[], &[], false, None, &empty_set).is_empty());

        // trackers
        let dir = tempfile::tempdir().unwrap();
        let t_path = dir.path().join("nested").join("threads.json");
        let mut t_tracker = DiscordThreadParticipationTracker::from_path(&t_path, 2);
        assert_eq!(t_tracker.path(), t_path.as_path());
        t_tracker.mark("t1").unwrap();
        t_tracker.mark("t2").unwrap();
        assert_eq!(t_tracker.len(), 2);
        t_tracker.set_max_tracked(1);
        assert_eq!(t_tracker.len(), 1);

        let custom_nc = DiscordNonConversationalMessageTracker::new("custom");
        assert!(custom_nc.path().to_string_lossy().contains("custom_"));
        let bad_json = dir.path().join("bad.json");
        std::fs::write(&bad_json, "not json").unwrap();
        let _ = DiscordNonConversationalMessageTracker::from_path(&bad_json, 5);
        let nc_path = dir.path().join("sub").join("nc.json");
        let mut nc = DiscordNonConversationalMessageTracker::from_path(&nc_path, 5);
        assert_eq!(nc.path(), nc_path.as_path());
        nc.mark_many(["m1"]).unwrap();
    }

    #[tokio::test]
    async fn discord_adapter_trait_and_io_edge_cases() {
        use tokio::io::AsyncWriteExt;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let ok_msg = ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({"id": "m1", "channel_id": "c1", "content": "ok"}));
        Mock::given(method("POST"))
            .and(path("/channels/c1/messages"))
            .respond_with(ok_msg.clone())
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/channels/c1/messages/m1"))
            .respond_with(ok_msg.clone())
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/channels/t1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "t1"})))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/applications/app1/guilds/g1/commands"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/interactions/i1/tok/callback"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let mut adapter = DiscordAdapter::new(test_config(Some(server.uri()))).unwrap();
        adapter.client = Client::builder().no_proxy().build().unwrap();
        adapter.thread_participation = Mutex::new(DiscordThreadParticipationTracker::from_path(
            dir.path().join("tp.json"),
            4,
        ));
        let blocker_file = dir.path().join("blocker");
        std::fs::write(&blocker_file, "x").unwrap();
        adapter.non_conversational_messages = Mutex::new(
            DiscordNonConversationalMessageTracker::from_path(blocker_file.join("nc.json"), 4),
        );

        assert_eq!(adapter.config().token, concat!("fixture", "-bot-token"));
        assert!(adapter.splits_long_messages());
        assert_eq!(adapter.platform_name(), "discord");
        assert!(!adapter.thread_participation_contains("t1"));
        assert!(adapter.mark_thread_participation("t1").unwrap());
        assert!(adapter.thread_participation_contains("t1"));
        adapter.mark_non_conversational_messages(["m1"]);

        // PlatformAdapter trait methods
        adapter.send_message("c1", "hi", None).await.unwrap();
        adapter
            .send_message_with_options("c1", "hi", None, SendMessageOptions::default())
            .await
            .unwrap();
        adapter
            .send_or_update_status("c1", "k", "working", None)
            .await
            .unwrap();
        adapter.edit_message("c1", "m1", "edited").await.unwrap();
        let sample = dir.path().join("a.txt");
        tokio::fs::write(&sample, "hello").await.unwrap();
        adapter
            .send_file("c1", sample.to_str().unwrap(), Some("cap"))
            .await
            .unwrap();
        adapter
            .send_file_with_options(
                "c1",
                sample.to_str().unwrap(),
                None,
                SendMessageOptions::default(),
            )
            .await
            .unwrap();
        assert!(adapter.rename_thread("t1", "new title").await.unwrap());
        adapter
            .send_image_url("c1", "https://example.invalid/a.png", Some("cap"))
            .await
            .unwrap();

        // register_guild_slash_commands + defer_interaction
        adapter
            .register_guild_slash_commands("g1", &[])
            .await
            .unwrap();
        adapter.defer_interaction("i1", "tok").await.unwrap();

        // start_liveness_probe twice (hits already-running branch) then stop
        adapter.start_liveness_probe();
        adapter.start_liveness_probe();
        adapter.stop_liveness_probe();

        // Poisoned mutex branches
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = adapter.non_conversational_messages.lock().unwrap();
            panic!("poison");
        }));
        adapter.mark_non_conversational_messages(["m2"]);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = adapter.liveness_task.lock().unwrap();
            panic!("poison");
        }));
        adapter.start_liveness_probe();
        adapter.stop_liveness_probe();

        // probe_discord_rest_liveness transport error
        assert!(
            probe_discord_rest_liveness(&adapter.client, "tok", "http://127.0.0.1:1")
                .await
                .is_err()
        );

        // discord_response_text_limited error path (truncated TCP response)
        let trunc_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let trunc_addr = trunc_listener.local_addr().unwrap();
        let trunc_srv = tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let (mut s, _) = trunc_listener.accept().await.unwrap();
            let mut req_buf = [0u8; 512];
            let _ = s.read(&mut req_buf).await;
            let _ = s
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 100\r\n\r\nhi")
                .await;
            let _ = s.shutdown().await;
        });
        let resp = adapter
            .client
            .get(format!("http://{trunc_addr}/err"))
            .send()
            .await
            .unwrap();
        assert_eq!(discord_response_text_limited(resp).await, "");
        trunc_srv.await.unwrap();

        // send_text_with_metadata retry transport failure (listener drops after 1st response)
        let retry_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let retry_addr = retry_listener.local_addr().unwrap();
        let retry_srv = tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let (mut s, _) = retry_listener.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = s.read(&mut req_buf).await;
            let _ = s
                .write_all(
                    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 15\r\nConnection: close\r\n\r\nunknown message",
                )
                .await;
            drop(s);
            drop(retry_listener);
        });
        let mut retry_adapter =
            DiscordAdapter::new(test_config(Some(format!("http://{retry_addr}")))).unwrap();
        retry_adapter.client = Client::builder().no_proxy().build().unwrap();
        let meta = DiscordSendMetadata::with_reply_to_message_id("m0");
        assert!(retry_adapter
            .send_text_with_metadata("c1", "hi", Some(&meta))
            .await
            .is_err());
        retry_srv.await.unwrap();
    }
}
