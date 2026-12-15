// ---------------------------------------------------------------------------
// SlackAdapter
// ---------------------------------------------------------------------------

use super::*;

/// Slack Bot API platform adapter.
pub struct SlackAdapter {
    pub(super) base: BasePlatformAdapter,
    pub(super) config: SlackConfig,
    pub(super) client: Client,
    pub(super) api_base: String,
    pub(super) file_upload_origin: reqwest::Url,
    pub(super) file_upload_client: Client,
    pub(super) stop_signal: Arc<Notify>,
    group_dm_scope_warned: Mutex<BTreeSet<String>>,
    user_token_warned: Mutex<BTreeSet<String>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SlackAuthHealthWarnings {
    pub missing_group_dm_scopes: bool,
    pub user_token: bool,
}

impl SlackAdapter {
    /// Create a new Slack adapter with the given configuration.
    pub fn new(config: SlackConfig) -> Result<Self, GatewayError> {
        let base = BasePlatformAdapter::new(&config.token).with_proxy(config.proxy.clone());

        base.validate_token()?;
        let client = base.build_client()?;
        let file_upload_client = Self::build_file_upload_client(base.proxied_client_builder()?)?;

        Ok(Self {
            base,
            config,
            client,
            api_base: SLACK_API_BASE.into(),
            file_upload_origin: reqwest::Url::parse(SLACK_FILE_UPLOAD_ORIGIN)
                .expect("built-in Slack file upload origin is a valid URL"),
            file_upload_client,
            stop_signal: Arc::new(Notify::new()),
            group_dm_scope_warned: Mutex::new(BTreeSet::new()),
            user_token_warned: Mutex::new(BTreeSet::new()),
        })
    }

    /// Get a reference to the configuration.
    pub fn config(&self) -> &SlackConfig {
        &self.config
    }

    pub(super) fn build_file_upload_client(
        builder: reqwest::ClientBuilder,
    ) -> Result<Client, GatewayError> {
        builder
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| {
                GatewayError::ConnectionFailed(format!(
                    "Failed to build Slack file upload client: {e}"
                ))
            })
    }

    pub(super) fn reactions_enabled(&self) -> bool {
        reactions_toggle_enabled(
            std::env::var("SLACK_REACTIONS").ok().as_deref(),
            self.config.reactions,
        )
    }

    // -----------------------------------------------------------------------
    // Web API: Sending messages
    // -----------------------------------------------------------------------

    /// Post a message to a Slack channel using `chat.postMessage`.
    /// Supports thread replies via `thread_ts` and Block Kit formatting.
    pub async fn post_message(
        &self,
        channel: &str,
        text: &str,
        thread_ts: Option<&str>,
    ) -> Result<String, GatewayError> {
        let chunks = split_message(text, MAX_MESSAGE_LENGTH);
        let mut last_ts = String::new();
        let mut reply_root = thread_ts.map(str::to_owned);

        for chunk in chunks {
            let mut body = serde_json::json!({
                "channel": channel,
                "text": chunk,
            });

            if let Some(ts) = &reply_root {
                body["thread_ts"] = serde_json::Value::String(ts.clone());
            }

            let resp = self.slack_post("chat.postMessage", &body).await?;
            if let Some(ts) = resp.ts {
                // The first posted message becomes the root for a new thread.
                if reply_root.is_none() && !ts.is_empty() {
                    reply_root = Some(ts.clone());
                }
                last_ts = ts;
            }
        }

        Ok(last_ts)
    }

    /// Post a message with Block Kit blocks.
    pub async fn post_blocks(
        &self,
        channel: &str,
        blocks: &serde_json::Value,
        fallback_text: &str,
        thread_ts: Option<&str>,
    ) -> Result<String, GatewayError> {
        let mut body = serde_json::json!({
            "channel": channel,
            "text": fallback_text,
            "blocks": blocks,
        });

        if let Some(ts) = thread_ts {
            body["thread_ts"] = serde_json::Value::String(ts.to_string());
        }

        let resp = self.slack_post("chat.postMessage", &body).await?;
        resp.ts
            .ok_or_else(|| GatewayError::SendFailed("No ts in response".into()))
    }

    /// Post a `BlockKitMessage` (type-safe builder variant).
    pub async fn post_block_kit(
        &self,
        channel: &str,
        message: &BlockKitMessage,
        fallback_text: &str,
        thread_ts: Option<&str>,
    ) -> Result<String, GatewayError> {
        self.post_blocks(channel, &message.to_json(), fallback_text, thread_ts)
            .await
    }

    /// Update an existing message using `chat.update`.
    pub async fn update_message(
        &self,
        channel: &str,
        ts: &str,
        text: &str,
    ) -> Result<(), GatewayError> {
        let body = serde_json::json!({
            "channel": channel,
            "ts": ts,
            "text": &text[..text.floor_char_boundary(MAX_MESSAGE_LENGTH)],
        });

        self.slack_post("chat.update", &body).await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Web API: File uploads
    // -----------------------------------------------------------------------

    /// Upload a file to a Slack channel using the external upload flow.
    pub async fn upload_file(
        &self,
        channel: &str,
        file_path: &str,
        title: Option<&str>,
        thread_ts: Option<&str>,
    ) -> Result<(), GatewayError> {
        let file_bytes = tokio::fs::read(file_path).await.map_err(|e| {
            GatewayError::SendFailed(format!("Failed to read file {}: {}", file_path, e))
        })?;

        let file_name = std::path::Path::new(file_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file");

        let length = file_bytes.len().to_string();
        let resp = self
            .client
            .post(format!("{}/files.getUploadURLExternal", self.api_base))
            .bearer_auth(&self.config.token)
            .form(&[("filename", file_name), ("length", length.as_str())])
            .send()
            .await
            .map_err(|e| {
                GatewayError::SendFailed(format!("Slack upload URL request failed: {}", e))
            })?;

        let result: SlackExternalUploadResponse = resp.json().await.map_err(|e| {
            GatewayError::SendFailed(format!("Failed to parse Slack upload URL response: {}", e))
        })?;

        if !result.ok {
            return Err(GatewayError::SendFailed(format!(
                "Slack files.getUploadURLExternal error: {}",
                result.error.unwrap_or_else(|| "unknown".into())
            )));
        }
        let (Some(file_id), Some(upload_url)) = (result.file_id, result.upload_url) else {
            return Err(GatewayError::SendFailed(
                "Slack upload response is missing the file ID or URL".into(),
            ));
        };
        let upload_url = reqwest::Url::parse(&upload_url)
            .ok()
            .filter(|url| {
                url.origin() == self.file_upload_origin.origin()
                    && url.username().is_empty()
                    && url.password().is_none()
            })
            .ok_or_else(|| {
                GatewayError::SendFailed("Slack returned an invalid file upload URL".into())
            })?;
        let status = self
            .file_upload_client
            .post(upload_url)
            .header("Content-Type", "application/octet-stream")
            .body(file_bytes)
            .send()
            .await
            .map_err(|e| {
                GatewayError::SendFailed(format!("Slack file upload failed: {}", e.without_url()))
            })?
            .status();
        if status != reqwest::StatusCode::OK {
            return Err(GatewayError::SendFailed(format!(
                "Slack file upload failed: HTTP {status}"
            )));
        }

        let mut file = serde_json::json!({ "id": file_id });
        if let Some(title) = title {
            file["title"] = serde_json::json!(title);
        }
        let mut body = serde_json::json!({ "files": [file], "channel_id": channel });
        if let Some(ts) = thread_ts {
            body["thread_ts"] = serde_json::json!(ts);
        }
        self.slack_post("files.completeUploadExternal", &body)
            .await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Socket Mode: Receiving events
    // -----------------------------------------------------------------------

    /// Get a WebSocket URL for Socket Mode connection.
    pub async fn get_socket_mode_url(&self) -> Result<String, GatewayError> {
        let app_token = self.config.app_token.as_ref().ok_or_else(|| {
            GatewayError::Auth("Socket Mode requires an app-level token (xapp-...)".into())
        })?;

        let resp = self
            .client
            .post(format!("{}/apps.connections.open", self.api_base))
            .header("Authorization", format!("Bearer {}", app_token))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .send()
            .await
            .map_err(|e| {
                GatewayError::ConnectionFailed(format!(
                    "Failed to open Socket Mode connection: {}",
                    e
                ))
            })?;

        let body: serde_json::Value = resp.json().await.map_err(|e| {
            GatewayError::ConnectionFailed(format!("Failed to parse Socket Mode response: {}", e))
        })?;

        if body.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let err = body
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            return Err(GatewayError::ConnectionFailed(format!(
                "Socket Mode connection failed: {}",
                err
            )));
        }

        body.get("url")
            .and_then(|v| v.as_str())
            .map(String::from)
            .ok_or_else(|| GatewayError::ConnectionFailed("No URL in Socket Mode response".into()))
    }

    pub(crate) async fn warn_if_slack_auth_test_health_issues(
        &self,
        base_url: &str,
    ) -> Result<SlackAuthHealthWarnings, GatewayError> {
        let resp = self
            .client
            .post(format!("{}/auth.test", base_url.trim_end_matches('/')))
            .header("Authorization", format!("Bearer {}", self.config.token))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .send()
            .await
            .map_err(|e| GatewayError::ConnectionFailed(format!("Slack auth.test failed: {e}")))?;
        let scopes = resp
            .headers()
            .get("x-oauth-scopes")
            .or_else(|| resp.headers().get("X-OAuth-Scopes"))
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        let body: SlackAuthTestResponse = resp.json().await.map_err(|e| {
            GatewayError::ConnectionFailed(format!("Failed to parse Slack auth.test response: {e}"))
        })?;
        if !body.ok {
            return Err(GatewayError::Auth(format!(
                "Slack auth.test error: {}",
                body.error.unwrap_or_else(|| "unknown".into())
            )));
        }
        let missing_group_dm_scopes = self.warn_if_missing_group_dm_scopes(
            &scopes,
            body.team.as_deref().or(body.team_id.as_deref()),
        );
        let user_token = self.warn_if_user_token(
            body.user_id.as_deref(),
            body.bot_id.as_deref(),
            body.team.as_deref().or(body.team_id.as_deref()),
        );
        Ok(SlackAuthHealthWarnings {
            missing_group_dm_scopes,
            user_token,
        })
    }

    pub(crate) fn warn_if_missing_group_dm_scopes(
        &self,
        scopes_header: &str,
        team_name: Option<&str>,
    ) -> bool {
        let granted = parse_slack_scope_header(scopes_header);
        if !granted.contains("im:history") || granted.contains("mpim:history") {
            return false;
        }
        let team_key = team_name
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("this workspace")
            .to_string();
        let Ok(mut warned) = self.group_dm_scope_warned.lock() else {
            return false;
        };
        if !warned.insert(team_key.clone()) {
            return false;
        }
        warn!(
            workspace = %team_key,
            "Slack Group DMs will not work: the app is missing `mpim:history` scope and `message.mpim` event subscription. Add `mpim:history` and `mpim:read` to bot scopes, add `message.mpim` to event subscriptions, then reinstall the app to the workspace."
        );
        true
    }

    pub(crate) fn warn_if_user_token(
        &self,
        user_id: Option<&str>,
        bot_id: Option<&str>,
        team_name: Option<&str>,
    ) -> bool {
        let Some(user_id) = user_id.map(str::trim).filter(|value| !value.is_empty()) else {
            return false;
        };
        if bot_id.map(str::trim).is_some_and(|value| !value.is_empty()) {
            return false;
        }
        let team_key = team_name
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("this workspace")
            .to_string();
        let Ok(mut warned) = self.user_token_warned.lock() else {
            return false;
        };
        if !warned.insert(team_key.clone()) {
            return false;
        }
        warn!(
            workspace = %team_key,
            user_id = %user_id,
            "Slack token authenticated as a user, not a bot. auth.test returned user_id without bot_id; use the Bot User OAuth Token (xoxb-...) for SLACK_BOT_TOKEN or mentions of that human can be misrouted as bot mentions."
        );
        true
    }

    /// Parse a Socket Mode envelope into an IncomingSlackMessage.
    pub fn parse_event(envelope: &SocketModeEnvelope) -> Option<IncomingSlackMessage> {
        Self::parse_event_unfiltered(envelope)
    }

    /// Parse a Socket Mode envelope and apply Slack mention/wake-word policy.
    pub fn parse_event_with_config(
        envelope: &SocketModeEnvelope,
        config: &SlackConfig,
    ) -> Option<IncomingSlackMessage> {
        Self::parse_event_with_mention_policy(envelope, &SlackMentionPolicy::from_config(config))
    }

    pub fn parse_event_with_mention_policy(
        envelope: &SocketModeEnvelope,
        policy: &SlackMentionPolicy,
    ) -> Option<IncomingSlackMessage> {
        let msg = Self::parse_event_unfiltered(envelope)?;
        if slack_event_is_dm(envelope, &msg.channel) || !policy.require_mention {
            return Some(msg);
        }

        let env_bot_user_id = std::env::var("SLACK_BOT_USER_ID")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let bot_user_id = policy
            .bot_user_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(env_bot_user_id.as_deref());

        if slack_message_is_addressed(&msg.text, bot_user_id, &policy.mention_patterns) {
            return Some(msg);
        }

        None
    }

    fn parse_event_unfiltered(envelope: &SocketModeEnvelope) -> Option<IncomingSlackMessage> {
        let payload = envelope.payload.as_ref()?;
        let event = payload.get("event")?;

        let event_type = event.get("type")?.as_str()?;
        if event_type != "message" {
            return None;
        }

        // Skip bot messages
        if event.get("bot_id").is_some() {
            return None;
        }

        let channel = event.get("channel")?.as_str()?.to_string();
        let text = event
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let user_id = event.get("user").and_then(|v| v.as_str()).map(String::from);
        let ts = event.get("ts")?.as_str()?.to_string();
        let thread_ts = event
            .get("thread_ts")
            .and_then(|v| v.as_str())
            .map(String::from);
        let media_files = parse_slack_media_files(event);

        Some(IncomingSlackMessage {
            channel,
            user_id,
            text,
            ts,
            thread_ts,
            is_bot: false,
            media_files,
        })
    }

    // -----------------------------------------------------------------------
    // Web API: App Home tab
    // -----------------------------------------------------------------------

    /// Publish a Home tab view for a specific user using `views.publish`.
    pub async fn publish_home_tab(
        &self,
        user_id: &str,
        view: &HomeView,
    ) -> Result<(), GatewayError> {
        let body = serde_json::json!({
            "user_id": user_id,
            "view": view.to_json(),
        });
        self.slack_post("views.publish", &body).await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Web API: Modals
    // -----------------------------------------------------------------------

    /// Open a modal view using `views.open`. Requires a `trigger_id` obtained
    /// from an interactive event or slash command.
    pub async fn open_modal(&self, trigger_id: &str, view: &ModalView) -> Result<(), GatewayError> {
        let body = serde_json::json!({
            "trigger_id": trigger_id,
            "view": view.to_json(),
        });
        self.slack_post("views.open", &body).await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Web API: Users
    // -----------------------------------------------------------------------

    /// Fetch user profile information using `users.info`.
    pub async fn get_user_info(&self, user_id: &str) -> Result<SlackUser, GatewayError> {
        let resp = self
            .client
            .get(format!("{}/users.info", self.api_base))
            .query(&[("user", user_id)])
            .header("Authorization", format!("Bearer {}", self.config.token))
            .send()
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Slack users.info failed: {}", e)))?;

        let result: UserInfoResponse = resp.json().await.map_err(|e| {
            GatewayError::SendFailed(format!("Failed to parse users.info response: {}", e))
        })?;

        if !result.ok {
            return Err(GatewayError::SendFailed(format!(
                "Slack users.info error: {}",
                result.error.unwrap_or_else(|| "unknown".into())
            )));
        }

        result.user.ok_or_else(|| {
            GatewayError::SendFailed("users.info returned ok but no user object".into())
        })
    }

    // -----------------------------------------------------------------------
    // Web API: Reactions
    // -----------------------------------------------------------------------

    /// Add an emoji reaction to a message using `reactions.add`.
    pub async fn add_reaction(
        &self,
        channel: &str,
        timestamp: &str,
        name: &str,
    ) -> Result<(), GatewayError> {
        let body = serde_json::json!({
            "channel": channel,
            "timestamp": timestamp,
            "name": name,
        });
        self.slack_post("reactions.add", &body).await?;
        Ok(())
    }

    /// Remove the bot's own reaction from a message.
    pub async fn remove_reaction(
        &self,
        channel: &str,
        timestamp: &str,
        name: &str,
    ) -> Result<(), GatewayError> {
        let body = serde_json::json!({
            "channel": channel,
            "timestamp": timestamp,
            "name": name,
        });
        self.slack_post("reactions.remove", &body).await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Web API: Conversations
    // -----------------------------------------------------------------------

    /// Set the topic for a channel using `conversations.setTopic`.
    pub async fn set_topic(&self, channel: &str, topic: &str) -> Result<(), GatewayError> {
        let body = serde_json::json!({
            "channel": channel,
            "topic": topic,
        });
        self.slack_post("conversations.setTopic", &body).await?;
        Ok(())
    }

    /// List channels visible to the bot user for channel-directory discovery.
    pub async fn list_user_conversations(&self) -> Result<Vec<ChannelEntry>, GatewayError> {
        self.list_user_conversations_from_base(&self.api_base).await
    }

    pub(super) async fn list_user_conversations_from_base(
        &self,
        base_url: &str,
    ) -> Result<Vec<ChannelEntry>, GatewayError> {
        let endpoint = format!("{}/users.conversations", base_url.trim_end_matches('/'));
        let mut cursor: Option<String> = None;
        let mut entries = Vec::new();

        loop {
            let mut query = vec![
                ("types", "public_channel,private_channel".to_string()),
                ("limit", "200".to_string()),
            ];
            if let Some(cursor) = cursor.as_deref().filter(|cursor| !cursor.is_empty()) {
                query.push(("cursor", cursor.to_string()));
            }

            let resp = self
                .client
                .get(&endpoint)
                .header("Authorization", format!("Bearer {}", self.config.token))
                .query(&query)
                .send()
                .await
                .map_err(|e| {
                    GatewayError::ConnectionFailed(format!(
                        "Slack users.conversations failed: {}",
                        e
                    ))
                })?;

            let page: SlackConversationsResponse = resp.json().await.map_err(|e| {
                GatewayError::ConnectionFailed(format!(
                    "Failed to parse Slack users.conversations response: {}",
                    e
                ))
            })?;

            if !page.ok {
                return Err(GatewayError::ConnectionFailed(format!(
                    "Slack users.conversations error: {}",
                    page.error.unwrap_or_else(|| "unknown".into())
                )));
            }

            for channel in page.channels {
                let Some(id) = channel.id.filter(|id| !id.is_empty()) else {
                    continue;
                };
                let Some(name) = channel.name.filter(|name| !name.is_empty()) else {
                    continue;
                };
                let kind = if channel.is_private {
                    "private"
                } else {
                    "channel"
                };
                entries.push(ChannelEntry::new("slack", id, name).with_kind(kind));
            }

            cursor = page
                .response_metadata
                .next_cursor
                .filter(|cursor| !cursor.is_empty());
            if cursor.is_none() {
                break;
            }
        }

        Ok(entries)
    }

    // -----------------------------------------------------------------------
    // Web API: Permalinks
    // -----------------------------------------------------------------------

    /// Get a permalink URL for a specific message using `chat.getPermalink`.
    pub async fn get_permalink(
        &self,
        channel: &str,
        message_ts: &str,
    ) -> Result<String, GatewayError> {
        let url = format!(
            "{}/chat.getPermalink?channel={}&message_ts={}",
            self.api_base, channel, message_ts
        );

        let resp = self
            .client
            .get(&url)
            .header("Authorization", format!("Bearer {}", self.config.token))
            .send()
            .await
            .map_err(|e| {
                GatewayError::SendFailed(format!("Slack chat.getPermalink failed: {}", e))
            })?;

        let result: PermalinkResponse = resp.json().await.map_err(|e| {
            GatewayError::SendFailed(format!("Failed to parse getPermalink response: {}", e))
        })?;

        if !result.ok {
            return Err(GatewayError::SendFailed(format!(
                "Slack chat.getPermalink error: {}",
                result.error.unwrap_or_else(|| "unknown".into())
            )));
        }

        result.permalink.ok_or_else(|| {
            GatewayError::SendFailed("getPermalink returned ok but no permalink".into())
        })
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    /// POST to a Slack Web API method with JSON body.
    async fn slack_post(
        &self,
        method: &str,
        body: &serde_json::Value,
    ) -> Result<SlackResponse, GatewayError> {
        let url = format!("{}/{}", self.api_base, method);

        let resp = self
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {}", self.config.token))
            .header("Content-Type", "application/json; charset=utf-8")
            .json(body)
            .send()
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Slack {} failed: {}", method, e)))?;

        let result: SlackResponse = resp.json().await.map_err(|e| {
            GatewayError::SendFailed(format!("Failed to parse Slack {} response: {}", method, e))
        })?;

        if !result.ok {
            return Err(GatewayError::SendFailed(format!(
                "Slack {} error: {}",
                method,
                result.error.unwrap_or_else(|| "unknown".into())
            )));
        }

        Ok(result)
    }
}

#[cfg(test)]
mod slack_plat_b_tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_adapter(api_base: String) -> SlackAdapter {
        let config: SlackConfig =
            serde_json::from_str(r#"{"token":"xoxb-test","app_token":"xapp-test"}"#).unwrap();
        let mut adapter = SlackAdapter::new(config).unwrap();
        adapter.api_base = api_base;
        adapter.client = Client::builder().no_proxy().build().unwrap();
        adapter
    }

    fn closed_local_base() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        format!("http://127.0.0.1:{port}")
    }

    #[test]
    fn slack_config_socket_and_helper_edge_cases() {
        let cfg: SlackConfig = serde_json::from_str(r#"{"token":"xoxb-test"}"#).unwrap();
        assert!(cfg.reactions);

        assert!(SlackMediaFile::from_value(&serde_json::json!({})).is_none());

        let mut session = SocketModeSession::new();
        for env_type in ["interactive", "slash_commands"] {
            let env = SocketModeEnvelope {
                envelope_type: env_type.into(),
                envelope_id: Some("e1".into()),
                payload: None,
            };
            assert_eq!(session.handle_envelope(&env), SocketModeAction::Ack);
        }

        assert!(parse_slack_mention_pattern_values("   ").is_empty());
        assert_eq!(
            parse_slack_mention_pattern_values("[123, true]"),
            vec!["123"]
        );
        assert_eq!(
            parse_slack_mention_pattern_values(r#"{"a":1}"#),
            vec![r#"{"a":1}"#]
        );
        assert!(compile_slack_mention_patterns(&["[unclosed".into()]).is_empty());
        assert!(!slack_message_matches_mention_patterns(
            "   ",
            &["bot".into()]
        ));
        assert_eq!(split_message("日本", 2), vec!["日", "本"]);
    }

    #[test]
    fn slack_reactions_enabled_and_poisoned_warning_locks() {
        let adapter = test_adapter(closed_local_base());
        let _ = adapter.reactions_enabled();

        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = adapter.group_dm_scope_warned.lock().unwrap();
            panic!("poison group_dm_scope_warned");
        }));
        assert!(!adapter.warn_if_missing_group_dm_scopes("im:history", Some("ws")));

        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = adapter.user_token_warned.lock().unwrap();
            panic!("poison user_token_warned");
        }));
        assert!(!adapter.warn_if_user_token(Some("U1"), None, Some("ws")));

        let err =
            SlackAdapter::build_file_upload_client(Client::builder().user_agent("\n")).unwrap_err();
        assert!(err
            .to_string()
            .contains("Failed to build Slack file upload client:"));
    }

    #[tokio::test]
    async fn slack_adapter_network_parse_and_remove_reaction_paths() {
        let closed = test_adapter(closed_local_base());
        assert!(closed.get_socket_mode_url().await.is_err());
        assert!(closed.list_user_conversations().await.is_err());
        assert!(closed.get_permalink("C1", "1.0").await.is_err());

        let server = MockServer::start().await;
        for (verb, route, body) in [
            ("POST", "/chat.postMessage", r#"{"ok":true}"#),
            ("POST", "/reactions.remove", r#"{"ok":true}"#),
            ("POST", "/files.getUploadURLExternal", "not-json"),
            ("POST", "/apps.connections.open", "not-json"),
            ("POST", "/auth.test", "not-json"),
            ("GET", "/users.info", "not-json"),
            ("GET", "/users.conversations", "not-json"),
            ("GET", "/chat.getPermalink", "not-json"),
            ("POST", "/conversations.setTopic", "not-json"),
        ] {
            Mock::given(method(verb))
                .and(path(route))
                .respond_with(ResponseTemplate::new(200).set_body_string(body))
                .mount(&server)
                .await;
        }

        let adapter = test_adapter(server.uri());
        assert_eq!(adapter.post_message("C1", "hi", None).await.unwrap(), "");
        adapter
            .remove_reaction("C1", "1.0", "thumbsup")
            .await
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        tokio::fs::write(&file, b"hi").await.unwrap();
        assert!(closed
            .upload_file("C1", file.to_str().unwrap(), None, None)
            .await
            .is_err());
        assert!(adapter
            .upload_file("C1", file.to_str().unwrap(), None, None)
            .await
            .is_err());

        let closed_upload_base = closed_local_base();
        let upload_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/files.getUploadURLExternal"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "file_id": "F1",
                "upload_url": format!("{closed_upload_base}/upload"),
            })))
            .expect(1)
            .mount(&upload_server)
            .await;
        let mut upload_err_adapter = test_adapter(upload_server.uri());
        upload_err_adapter.file_upload_origin = reqwest::Url::parse(&closed_upload_base).unwrap();
        upload_err_adapter.file_upload_client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let upload_err = upload_err_adapter
            .upload_file("C1", file.to_str().unwrap(), None, None)
            .await
            .unwrap_err();
        assert!(upload_err.to_string().contains("Slack file upload failed:"));
        assert!(adapter.get_socket_mode_url().await.is_err());
        assert!(adapter
            .warn_if_slack_auth_test_health_issues(&server.uri())
            .await
            .is_err());
        assert!(adapter.get_user_info("U1").await.is_err());
        assert!(adapter.list_user_conversations().await.is_err());
        assert!(adapter.get_permalink("C1", "1.0").await.is_err());
        assert!(adapter.set_topic("C1", "topic").await.is_err());
    }
}
