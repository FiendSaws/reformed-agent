//! Telegram Bot API adapter.
//!
//! Implements the `PlatformAdapter` trait for Telegram using the Bot API.
//! Supports sending/editing messages, file operations, long polling for
//! receiving updates, voice/photo/video/sticker message handling with media
//! caching, inline keyboards, callback queries, rate limiting, exponential
//! backoff reconnection, and group chat support.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tracing::{info, warn};

use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};
use hermes_tools::approval::{self, ApprovalChoice, GatewayApprovalRequest};

use crate::adapter::{describe_secret, AdapterProxyConfig, BasePlatformAdapter};
use crate::commands::all_commands;
use crate::format::to_telegram_markdown_v2;

/// Maximum message length for Telegram (4096 characters).
const MAX_MESSAGE_LENGTH: usize = 4096;

/// Bot API 10.1 rich-message raw markdown character cap.
const RICH_MESSAGE_MAX_CHARS: usize = 32_768;

/// Default long-polling timeout in seconds.
const DEFAULT_POLL_TIMEOUT: u64 = 30;

/// Extra time allowed beyond Telegram's long-poll window before treating a
/// getUpdates request as wedged and handing it to the reconnect ladder.
const DEFAULT_POLL_STALL_GRACE_SECONDS: u64 = 15;

/// Initial backoff delay for reconnection (in milliseconds).
const INITIAL_BACKOFF_MS: u64 = 1000;

/// Maximum backoff delay for reconnection (in milliseconds).
const MAX_BACKOFF_MS: u64 = 60_000;

/// Maximum number of retries for rate-limited requests.
const RATE_LIMIT_MAX_RETRIES: u32 = 3;

/// Maximum supported Telegram document size for processing (20 MB).
const TELEGRAM_MAX_DOCUMENT_SIZE_BYTES: u64 = 20 * 1024 * 1024;

/// Maximum supported Telegram video size for processing (20 MB).
const TELEGRAM_MAX_VIDEO_SIZE_BYTES: u64 = TELEGRAM_MAX_DOCUMENT_SIZE_BYTES;

/// Supported document extensions for Telegram document processing.
const SUPPORTED_DOCUMENT_EXTENSIONS: &[&str] = &[
    "pdf", "md", "txt", "docx", "xlsx", "pptx", "zip", "png", "jpg", "jpeg",
];

/// Telegram API host used for DNS fallback overrides.
const TELEGRAM_API_HOST: &str = "api.telegram.org";

/// Maximum Telegram caption length.
const MAX_CAPTION_LENGTH: usize = 1024;

/// Default aggregation delay for rapid Telegram text chunks.
const DEFAULT_TEXT_BATCH_DELAY_MS: u64 = 750;
const TELEGRAM_BOT_COMMAND_API_MAX: usize = 100;
const DEFAULT_TELEGRAM_COMMAND_MENU_MAX: usize = 60;
const TELEGRAM_COMMAND_MENU_PRIORITY: &[&str] = &[
    "start",
    "new",
    "help",
    "stop",
    "status",
    "resume",
    "sessions",
    "model",
    "update",
    "verbose",
    "commands",
    "approve",
    "deny",
    "queue",
    "steer",
    "background",
    "reasoning",
    "usage",
    "platform",
    "profile",
];

// ---------------------------------------------------------------------------
// TelegramConfig
// ---------------------------------------------------------------------------

/// Configuration for the Telegram adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramConfig {
    /// Bot token from @BotFather.
    pub token: String,

    /// Optional webhook URL for receiving updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,

    /// Secret token required for webhook delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_secret: Option<String>,

    /// Whether to use polling (true) or webhooks (false) for updates.
    #[serde(default = "default_true")]
    pub polling: bool,

    /// Proxy configuration for outbound requests.
    #[serde(default)]
    pub proxy: AdapterProxyConfig,

    /// Whether to parse Markdown in messages.
    #[serde(default)]
    pub parse_markdown: bool,

    /// Whether to parse HTML in messages.
    #[serde(default)]
    pub parse_html: bool,

    /// Disable link previews on outbound Telegram text/rich messages.
    #[serde(default)]
    pub disable_link_previews: bool,

    /// Use Bot API 10.1 rich messages for eligible final text sends/edits.
    ///
    /// Opt-in because some Telegram desktop clients accept rich payloads but
    /// still render specific scripts/layouts worse than the legacy path.
    #[serde(default)]
    pub rich_messages: bool,

    /// Long-polling timeout in seconds.
    #[serde(default = "default_poll_timeout")]
    pub poll_timeout: u64,

    /// Reply threading behavior for split replies: off, first, or all.
    #[serde(default = "default_reply_to_mode")]
    pub reply_to_mode: String,

    /// Whether Telegram message reactions are enabled.
    #[serde(default)]
    pub reactions: bool,

    /// Optional Telegram API fallback IPs. Valid IPv4/IPv6 literals are used
    /// as reqwest DNS overrides for `api.telegram.org`.
    #[serde(default)]
    pub fallback_ips: Vec<String>,

    /// Whether group messages must directly address the bot.
    #[serde(default)]
    pub require_mention: bool,

    /// Allow direct mentions outside `allowed_chats` without opening the
    /// broader custom wake-word/reply gates.
    #[serde(default)]
    pub guest_mode: bool,

    /// Chats where group messages can bypass mention requirements.
    #[serde(default)]
    pub free_response_chats: Vec<String>,

    /// Group chats allowed to interact with the bot.
    #[serde(default)]
    pub allowed_chats: Vec<String>,

    /// Alias for Python `group_allowed_chats`.
    #[serde(default)]
    pub group_allowed_chats: Vec<String>,

    /// Telegram users allowed to interact when a user allowlist is configured.
    #[serde(default)]
    pub allowed_users: Vec<String>,

    /// Telegram group senders allowed to interact when group user allowlists are configured.
    #[serde(default)]
    pub group_allowed_users: Vec<String>,

    /// Forum topic/thread IDs to ignore.
    #[serde(default)]
    pub ignored_threads: Vec<String>,

    /// Forum topic/thread IDs allowed for processing. Threadless messages are
    /// treated as Telegram's general topic (`0`).
    #[serde(default)]
    pub allowed_topics: Vec<String>,

    /// Extra wake-word regexes accepted when `require_mention` is enabled.
    #[serde(default)]
    pub mention_patterns: Vec<String>,

    /// Require bot-command entities to address this bot explicitly.
    #[serde(default)]
    pub exclusive_bot_mentions: bool,

    /// Preserve unmentioned group media as observations instead of treating
    /// them as priority interrupts.
    #[serde(default)]
    pub observe_unmentioned_group_messages: bool,

    /// Delay for rapid text-chunk aggregation.
    #[serde(default = "default_text_batch_delay_ms")]
    pub text_batch_delay_ms: u64,

    /// Bot username (without @), used for mention filtering in groups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_username: Option<String>,

    /// Register Telegram BotCommand menu entries on startup.
    #[serde(default = "default_true")]
    pub command_menu_enabled: bool,

    /// Maximum BotCommand entries to register. Telegram caps this at 100.
    #[serde(default = "default_command_menu_max_commands")]
    pub command_menu_max_commands: usize,

    /// Priority command names that should survive a capped Telegram menu.
    #[serde(default)]
    pub command_menu_priority: Vec<String>,

    /// How configured priority interacts with defaults: prepend, append, replace.
    #[serde(default = "default_command_menu_priority_mode")]
    pub command_menu_priority_mode: String,
}

fn default_true() -> bool {
    true
}

fn default_poll_timeout() -> u64 {
    DEFAULT_POLL_TIMEOUT
}

fn poll_stall_grace_seconds() -> u64 {
    std::env::var("TELEGRAM_POLL_STALL_GRACE_SECONDS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(DEFAULT_POLL_STALL_GRACE_SECONDS)
}

fn default_reply_to_mode() -> String {
    "first".to_string()
}

fn default_text_batch_delay_ms() -> u64 {
    DEFAULT_TEXT_BATCH_DELAY_MS
}

fn default_command_menu_max_commands() -> usize {
    DEFAULT_TELEGRAM_COMMAND_MENU_MAX
}

fn default_command_menu_priority_mode() -> String {
    "prepend".to_string()
}

/// Effective behavior for Telegram reply anchors across split chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelegramReplyToMode {
    Off,
    First,
    All,
}

impl TelegramReplyToMode {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(mode) if mode.eq_ignore_ascii_case("off") => Self::Off,
            Some(mode) if mode.eq_ignore_ascii_case("all") => Self::All,
            _ => Self::First,
        }
    }

    pub fn references_chunk(self, chunk_index: usize) -> bool {
        match self {
            Self::Off => false,
            Self::First => chunk_index == 0,
            Self::All => true,
        }
    }
}

// ---------------------------------------------------------------------------
// Telegram API types
// ---------------------------------------------------------------------------

/// Telegram API response wrapper.
#[derive(Debug, Deserialize)]
pub struct TelegramResponse<T> {
    pub ok: bool,
    pub result: Option<T>,
    pub description: Option<String>,
    #[serde(default)]
    pub parameters: Option<ResponseParameters>,
}

/// Optional parameters returned on API errors (e.g. rate limiting).
#[derive(Debug, Clone, Deserialize)]
pub struct ResponseParameters {
    #[serde(default)]
    pub retry_after: Option<u64>,
    #[serde(default)]
    pub migrate_to_chat_id: Option<i64>,
}

/// Telegram Update object.
#[derive(Debug, Clone, Deserialize)]
pub struct Update {
    pub update_id: i64,
    #[serde(default)]
    pub message: Option<TelegramMessage>,
    #[serde(default)]
    pub callback_query: Option<CallbackQuery>,
}

/// Telegram CallbackQuery from inline keyboard interactions.
#[derive(Debug, Clone, Deserialize)]
pub struct CallbackQuery {
    pub id: String,
    pub from: User,
    #[serde(default)]
    pub message: Option<TelegramMessage>,
    #[serde(default)]
    pub data: Option<String>,
    #[serde(default)]
    pub chat_instance: Option<String>,
}

/// Telegram Message object.
#[derive(Debug, Clone, Deserialize)]
pub struct TelegramMessage {
    pub message_id: i64,
    pub chat: Chat,
    #[serde(default)]
    pub from: Option<User>,
    #[serde(default)]
    pub sender_chat: Option<Chat>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub voice: Option<Voice>,
    #[serde(default)]
    pub photo: Option<Vec<PhotoSize>>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub entities: Vec<MessageEntity>,
    #[serde(default)]
    pub caption_entities: Vec<MessageEntity>,
    #[serde(default)]
    pub sticker: Option<Sticker>,
    #[serde(default)]
    pub document: Option<Document>,
    #[serde(default)]
    pub video: Option<Video>,
    #[serde(default)]
    pub reply_to_message: Option<Box<TelegramMessage>>,
    /// Native Bot API rich-message echo for replies to rich bot messages.
    #[serde(default)]
    pub rich_message: Option<serde_json::Value>,
    #[serde(default)]
    pub message_thread_id: Option<i64>,
    #[serde(default)]
    pub is_topic_message: Option<bool>,
}

/// Telegram message entity metadata for mention/bot-command gates.
#[derive(Debug, Clone, Deserialize)]
pub struct MessageEntity {
    #[serde(rename = "type")]
    pub entity_type: String,
    pub offset: usize,
    pub length: usize,
}

/// Telegram Chat object.
#[derive(Debug, Clone, Deserialize)]
pub struct Chat {
    pub id: i64,
    #[serde(rename = "type")]
    pub chat_type: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
}

/// Telegram User object.
#[derive(Debug, Clone, Deserialize)]
pub struct User {
    pub id: i64,
    #[serde(default)]
    pub first_name: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub is_bot: Option<bool>,
}

/// Telegram Voice object.
#[derive(Debug, Clone, Deserialize)]
pub struct Voice {
    pub file_id: String,
    pub file_unique_id: String,
    pub duration: u32,
}

/// Telegram PhotoSize object.
#[derive(Debug, Clone, Deserialize)]
pub struct PhotoSize {
    pub file_id: String,
    pub file_unique_id: String,
    pub width: u32,
    pub height: u32,
}

/// Telegram Sticker object.
#[derive(Debug, Clone, Deserialize)]
pub struct Sticker {
    pub file_id: String,
    pub file_unique_id: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub is_animated: Option<bool>,
    #[serde(default)]
    pub is_video: Option<bool>,
    #[serde(default)]
    pub emoji: Option<String>,
    #[serde(default)]
    pub set_name: Option<String>,
}

/// Telegram Document object.
#[derive(Debug, Clone, Deserialize)]
pub struct Document {
    pub file_id: String,
    #[serde(default)]
    pub file_unique_id: Option<String>,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub file_size: Option<u64>,
}

/// Telegram Video object.
#[derive(Debug, Clone, Deserialize)]
pub struct Video {
    pub file_id: String,
    #[serde(default)]
    pub file_unique_id: Option<String>,
    #[serde(default)]
    pub duration: Option<u32>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub file_size: Option<u64>,
}

/// Telegram File object (from getFile).
#[derive(Debug, Clone, Deserialize)]
pub struct TelegramFile {
    pub file_id: String,
    #[serde(default)]
    pub file_path: Option<String>,
}

/// Telegram sent message result.
#[derive(Debug, Clone, Deserialize)]
pub struct SentMessage {
    pub message_id: i64,
}

/// Telegram ChatMember result.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatMember {
    pub status: String,
    pub user: User,
}

// ---------------------------------------------------------------------------
// Inline keyboard types
// ---------------------------------------------------------------------------

/// A single inline keyboard button.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InlineKeyboardButton {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// An inline keyboard markup containing rows of buttons.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InlineKeyboardMarkup {
    pub inline_keyboard: Vec<Vec<InlineKeyboardButton>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct TelegramBotCommand {
    command: String,
    description: String,
}

// ---------------------------------------------------------------------------
// IncomingMessage
// ---------------------------------------------------------------------------

/// Incoming message parsed from a Telegram update.
#[derive(Debug, Clone)]
pub struct IncomingMessage {
    pub chat_id: i64,
    pub user_id: Option<i64>,
    pub username: Option<String>,
    pub text: Option<String>,
    pub message_id: i64,
    pub is_voice: bool,
    pub is_photo: bool,
    pub is_sticker: bool,
    pub is_document: bool,
    pub is_video: bool,
    pub voice_file_id: Option<String>,
    pub photo_file_id: Option<String>,
    pub sticker_file_id: Option<String>,
    pub document_file_id: Option<String>,
    pub document_file_name: Option<String>,
    pub document_mime_type: Option<String>,
    pub document_file_size: Option<u64>,
    pub video_file_id: Option<String>,
    pub video_file_name: Option<String>,
    pub video_mime_type: Option<String>,
    pub video_file_size: Option<u64>,
    pub reply_to_message_id: Option<i64>,
    pub message_thread_id: Option<i64>,
    pub chat_type: ChatKind,
    pub is_group: bool,
    /// If this is a callback query, its ID (needed for `answerCallbackQuery`).
    pub callback_query_id: Option<String>,
    /// Data payload from a callback query button press.
    pub callback_data: Option<String>,
}

/// The kind of chat a message originated from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatKind {
    Private,
    Group,
    Supergroup,
    Channel,
    Unknown(String),
}

impl ChatKind {
    pub fn from_telegram_type(s: &str) -> Self {
        match s {
            "private" => ChatKind::Private,
            "group" => ChatKind::Group,
            "supergroup" => ChatKind::Supergroup,
            "channel" => ChatKind::Channel,
            other => ChatKind::Unknown(other.to_string()),
        }
    }

    pub fn is_group_like(&self) -> bool {
        matches!(self, ChatKind::Group | ChatKind::Supergroup)
    }
}

// ---------------------------------------------------------------------------
// Telegram text batching and topic-mode helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PendingTextBatch {
    message: IncomingMessage,
    parts: Vec<String>,
    ready_at: Instant,
}

/// Deterministic aggregator for Telegram clients that split long text into
/// rapid successive updates.
#[derive(Debug)]
pub struct TelegramTextBatcher {
    delay: Duration,
    pending: HashMap<String, PendingTextBatch>,
}

impl TelegramTextBatcher {
    pub fn new(delay: Duration) -> Self {
        Self {
            delay,
            pending: HashMap::new(),
        }
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn enqueue(&mut self, message: IncomingMessage) {
        self.enqueue_at(message, Instant::now());
    }

    pub fn enqueue_at(&mut self, message: IncomingMessage, now: Instant) {
        let key = Self::batch_key(&message);
        let ready_at = now + self.delay;
        let text = message.text.clone().unwrap_or_default();
        self.pending
            .entry(key)
            .and_modify(|batch| {
                if !text.is_empty() {
                    batch.parts.push(text.clone());
                }
                batch.ready_at = ready_at;
                batch.message = message.clone();
            })
            .or_insert_with(|| PendingTextBatch {
                message,
                parts: if text.is_empty() {
                    Vec::new()
                } else {
                    vec![text]
                },
                ready_at,
            });
    }

    pub fn drain_ready(&mut self) -> Vec<IncomingMessage> {
        self.drain_ready_at(Instant::now())
    }

    pub fn drain_ready_at(&mut self, now: Instant) -> Vec<IncomingMessage> {
        let ready_keys = self
            .pending
            .iter()
            .filter(|(_, batch)| batch.ready_at <= now)
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();

        ready_keys
            .into_iter()
            .filter_map(|key| self.pending.remove(&key))
            .map(|mut batch| {
                let joined = batch
                    .parts
                    .iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !joined.is_empty() {
                    batch.message.text = Some(joined);
                }
                batch.message
            })
            .collect()
    }

    fn batch_key(message: &IncomingMessage) -> String {
        format!(
            "{}:{}:{}",
            message.chat_id,
            message.user_id.map(|id| id.to_string()).unwrap_or_default(),
            message
                .message_thread_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "root".to_string())
        )
    }
}

/// In-memory Telegram DM topic binding. The Rust gateway currently uses an
/// in-process session manager, so this mirrors the upstream topic invariants
/// without introducing a parallel SQLite layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramTopicBinding {
    pub chat_id: String,
    pub thread_id: String,
    pub session_id: String,
    pub user_id: String,
    pub title: Option<String>,
    pub operator_declared: bool,
    touched_seq: u64,
}

/// Topic-mode state for Telegram DM topic lanes.
#[derive(Debug, Default)]
pub struct TelegramTopicBindingStore {
    enabled: HashSet<(String, String)>,
    bindings: HashMap<(String, String), TelegramTopicBinding>,
    seq: u64,
}

impl TelegramTopicBindingStore {
    pub fn enable(&mut self, chat_id: impl Into<String>, user_id: impl Into<String>) {
        self.enabled.insert((chat_id.into(), user_id.into()));
    }

    pub fn disable(&mut self, chat_id: &str, user_id: &str) {
        self.enabled
            .remove(&(chat_id.to_string(), user_id.to_string()));
        self.bindings.retain(|(chat, _), binding| {
            !(chat == chat_id && binding.user_id.eq_ignore_ascii_case(user_id))
        });
    }

    pub fn is_enabled(&self, chat_id: &str, user_id: &str) -> bool {
        self.enabled
            .contains(&(chat_id.to_string(), user_id.to_string()))
    }

    pub fn bind(
        &mut self,
        chat_id: impl Into<String>,
        thread_id: impl Into<String>,
        session_id: impl Into<String>,
        user_id: impl Into<String>,
        title: Option<String>,
        operator_declared: bool,
    ) {
        self.seq = self.seq.saturating_add(1);
        let binding = TelegramTopicBinding {
            chat_id: chat_id.into(),
            thread_id: thread_id.into(),
            session_id: session_id.into(),
            user_id: user_id.into(),
            title,
            operator_declared,
            touched_seq: self.seq,
        };
        self.bindings.insert(
            (binding.chat_id.clone(), binding.thread_id.clone()),
            binding,
        );
    }

    pub fn get(&self, chat_id: &str, thread_id: &str) -> Option<&TelegramTopicBinding> {
        self.bindings
            .get(&(chat_id.to_string(), thread_id.to_string()))
    }

    pub fn get_by_session(&self, session_id: &str) -> Option<&TelegramTopicBinding> {
        self.bindings
            .values()
            .find(|binding| binding.session_id == session_id)
    }

    pub fn remove_session(&mut self, session_id: &str) {
        self.bindings
            .retain(|_, binding| binding.session_id != session_id);
    }

    pub fn remove(&mut self, chat_id: &str, thread_id: &str) -> bool {
        self.bindings
            .remove(&(chat_id.to_string(), thread_id.to_string()))
            .is_some()
    }

    pub fn list_for_chat(&self, chat_id: &str) -> Vec<TelegramTopicBinding> {
        let mut rows = self
            .bindings
            .values()
            .filter(|binding| binding.chat_id == chat_id)
            .cloned()
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| std::cmp::Reverse(row.touched_seq));
        rows
    }

    /// Recover stripped Telegram DM-topic replies. Known topics and brand-new
    /// non-root topic IDs must be preserved; only root/lobby messages can be
    /// rewritten to the most recently active topic.
    pub fn recover_thread_id(
        &self,
        chat_id: &str,
        user_id: &str,
        incoming_thread_id: Option<&str>,
    ) -> Option<String> {
        if !self.is_enabled(chat_id, user_id) {
            return None;
        }
        if let Some(thread_id) = incoming_thread_id.map(str::trim).filter(|s| !s.is_empty()) {
            if thread_id != "0" {
                return None;
            }
        }
        self.list_for_chat(chat_id)
            .into_iter()
            .find(|binding| binding.user_id == user_id)
            .map(|binding| binding.thread_id)
    }
}

// ---------------------------------------------------------------------------
// PollResult – returned from poll_with_backoff
// ---------------------------------------------------------------------------

/// Outcome of a single `poll_with_backoff` call.
#[derive(Debug)]
pub enum PollResult {
    Updates(Vec<Update>),
    Backoff { error: GatewayError, delay_ms: u64 },
}

// ---------------------------------------------------------------------------
// TelegramAdapter
// ---------------------------------------------------------------------------

/// An inline approval card: its session key, approval request and numeric chat.
type ApprovalCard = (String, String, i64);

/// Telegram Bot API platform adapter.
pub struct TelegramAdapter {
    base: BasePlatformAdapter,
    config: TelegramConfig,
    client: Client,
    /// Base URL for Telegram Bot API calls.
    api_base: String,
    /// Current offset for long polling (tracks last processed update).
    poll_offset: AtomicI64,
    /// Notify handle to signal the polling loop to stop.
    stop_signal: Arc<Notify>,
    /// Current backoff delay in milliseconds for reconnection logic.
    backoff_ms: AtomicU64,
    /// Consecutive poll error count.
    consecutive_errors: AtomicU64,
    /// Status message IDs keyed by `(chat_id, status_key)` so repeated status
    /// events edit one Telegram bubble instead of appending noisy updates.
    status_message_ids: Mutex<HashMap<(String, String), String>>,
    /// Inline approval callback IDs mapped to the gateway session key, the
    /// approval request the card showed and the numeric chat it was sent to.
    approval_state: Mutex<HashMap<u64, ApprovalCard>>,
    approval_counter: AtomicU64,
    /// Latched off after the rich endpoint is proven unavailable.
    rich_send_disabled: Mutex<bool>,
    /// DM topic bindings used to recover Telegram clients that strip topic ids.
    topic_bindings: Mutex<TelegramTopicBindingStore>,
}

#[derive(Clone, Copy)]
struct TelegramMultipartRequest<'a> {
    chat_id: &'a str,
    file_path: &'a str,
    caption: Option<&'a str>,
    method: &'a str,
    field_name: &'a str,
    reply_to_message_id: Option<i64>,
    message_thread_id: Option<i64>,
}

impl TelegramMultipartRequest<'_> {
    fn has_thread_context(self) -> bool {
        self.reply_to_message_id.is_some() || self.message_thread_id.is_some()
    }

    fn without_thread_context(self) -> Self {
        Self {
            reply_to_message_id: None,
            message_thread_id: None,
            ..self
        }
    }
}

mod adapter_impl;
#[cfg(test)]
use adapter_impl::*;

#[path = "telegram/gateway_polling.rs"]
mod gateway_polling;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod telegram_cov_tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn base_cfg() -> TelegramConfig {
        serde_json::from_value(serde_json::json!({ "token": "fake_token_12345" })).expect("cfg")
    }

    fn mk_adapter(cfg: TelegramConfig, api_base: String) -> TelegramAdapter {
        let mut adapter = TelegramAdapter::new(cfg).expect("adapter");
        adapter.api_base = api_base;
        adapter
    }

    fn mk_msg(val: serde_json::Value) -> TelegramMessage {
        serde_json::from_value(val).expect("msg")
    }

    #[test]
    fn telegram_pure_helpers_and_routing_branches() {
        // telegram.rs: batcher empty text, topic store disable/recover
        let mut batcher = TelegramTextBatcher::new(Duration::from_millis(10));
        let now = Instant::now();
        let empty_in = TelegramAdapter::parse_update(&Update {
            update_id: 1,
            message: Some(mk_msg(serde_json::json!({
                "message_id": 1,
                "chat": { "id": 10, "type": "private" }
            }))),
            callback_query: None,
        })
        .expect("parsed");
        batcher.enqueue_at(empty_in, now);
        assert_eq!(batcher.pending_len(), 1);

        let mut store = TelegramTopicBindingStore::default();
        assert_eq!(store.recover_thread_id("10", "u1", None), None);
        store.enable("10", "u1");
        store.bind("10", "77", "s1", "u1", None, false);
        store.disable("10", "u1");
        assert!(store.get("10", "77").is_none());

        // adapter_impl.rs: split_message tiny limit, parse_approval_callback edge cases
        assert_eq!(split_message("😀a", 1), vec!["😀", "a"]);
        assert_eq!(parse_approval_callback("approval:bogus:1"), None);
        assert_eq!(parse_approval_callback("approval:once:1:extra"), None);

        // core.rs: split_gateway_chat_thread, fallback_socket_addrs, sanitize_bot_command_name, build_client proxies
        assert_eq!(
            TelegramAdapter::split_gateway_chat_thread(":123"),
            (":123", None)
        );
        assert_eq!(
            TelegramAdapter::fallback_socket_addrs(&["".into(), "1.2.3.4, , 1.2.3.4".into()]).len(),
            1
        );
        assert_eq!(TelegramAdapter::sanitize_bot_command_name("/@bot"), None);
        assert_eq!(
            TelegramAdapter::sanitize_bot_command_name(&"a".repeat(40)).map(|s| s.len()),
            Some(32)
        );

        let mut proxy_cfg = base_cfg();
        proxy_cfg.fallback_ips = vec!["149.154.167.220".into()];
        proxy_cfg.proxy.http_proxy = Some("http://127.0.0.1:8080".into());
        proxy_cfg.proxy.socks_proxy = Some("socks5://127.0.0.1:1080".into());
        let adapter = TelegramAdapter::new(proxy_cfg.clone()).expect("proxy adapter");
        assert!(PlatformAdapter::splits_long_messages(&adapter));

        let mut bad_http = proxy_cfg.clone();
        bad_http.proxy.http_proxy = Some("://bad".into());
        assert!(TelegramAdapter::new(bad_http).is_err());

        let mut bad_socks = proxy_cfg;
        bad_socks.proxy.http_proxy = None;
        bad_socks.proxy.socks_proxy = Some("://bad".into());
        assert!(TelegramAdapter::new(bad_socks).is_err());

        // files_admin.rs: extension_from_mime
        for (mime, expected) in [
            ("image/jpeg", Some("jpg")),
            (
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                Some("docx"),
            ),
            (
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                Some("xlsx"),
            ),
            (
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                Some("pptx"),
            ),
            ("application/octet-stream", None),
        ] {
            assert_eq!(
                TelegramAdapter::extension_from_mime(mime).as_deref(),
                expected
            );
        }

        // http_helpers.rs: resolve_parse_mode
        assert_eq!(
            adapter.resolve_parse_mode(Some(ParseMode::Markdown)),
            Some("MarkdownV2")
        );
        assert_eq!(
            adapter.resolve_parse_mode(Some(ParseMode::Html)),
            Some("HTML")
        );
        let mut md_cfg = base_cfg();
        md_cfg.parse_markdown = true;
        assert_eq!(
            TelegramAdapter::new(md_cfg)
                .expect("md")
                .resolve_parse_mode(None),
            Some("MarkdownV2")
        );
        let mut html_cfg = base_cfg();
        html_cfg.parse_html = true;
        assert_eq!(
            TelegramAdapter::new(html_cfg)
                .expect("html")
                .resolve_parse_mode(None),
            Some("HTML")
        );

        // rich_text.rs: CJK ranges, needs_rich_rendering, rich_normalize_linebreaks
        assert!(TelegramAdapter::has_telegram_desktop_cjk_rich_garble_shape(
            "\u{f900}"
        ));
        assert!(TelegramAdapter::has_telegram_desktop_cjk_rich_garble_shape(
            "\u{20000}"
        ));
        assert!(!TelegramAdapter::needs_rich_rendering("   "));
        assert!(TelegramAdapter::needs_rich_rendering(
            "<details>hi</details>"
        ));
        assert_eq!(
            TelegramAdapter::rich_normalize_linebreaks("single"),
            "single"
        );

        // text_delivery.rs: pure helpers
        let mut null_val = serde_json::json!(null);
        assert!(!TelegramAdapter::strip_thread_fields_for_fallback(
            &mut null_val
        ));
        adapter.prune_stale_dm_topic_binding_target(None);
        adapter.bind_dm_topic("123", "45", "s1", "u1", None, false);
        adapter.prune_stale_dm_topic_binding_target(Some(("123".into(), "45".into())));
        assert!(adapter.dm_topic_binding("123", "45").is_none());
        assert!(TelegramAdapter::gateway_error_thread_or_reply_missing(
            &GatewayError::Platform("thread not found".into())
        ));

        // message_routing.rs: remaining branches
        let mut routing_cfg = base_cfg();
        routing_cfg.require_mention = true;
        routing_cfg.free_response_chats = vec!["-1001".into()];
        let routing = TelegramAdapter::new(routing_cfg).expect("routing");

        let free_group_msg = mk_msg(serde_json::json!({
            "message_id": 1,
            "chat": { "id": -1001, "type": "supergroup" },
            "from": { "id": 9, "is_bot": true, "username": "somebot" },
            "text": "hello"
        }));
        assert!(routing.should_process_message(&free_group_msg, false));

        let no_sender = mk_msg(serde_json::json!({
            "message_id": 2,
            "chat": { "id": 10, "type": "private" }
        }));
        assert!(routing.telegram_message_sender_authorized(&no_sender, false));

        let chan_sender = mk_msg(serde_json::json!({
            "message_id": 3,
            "chat": { "id": -1001, "type": "supergroup" },
            "sender_chat": { "id": -2002, "type": "channel", "username": "mychan" }
        }));
        assert!(routing.telegram_message_sender_authorized(&chan_sender, true));

        let u = User {
            id: 42,
            first_name: None,
            username: Some("alice".into()),
            is_bot: Some(false),
        };
        assert!(!TelegramAdapter::telegram_user_matches_allowed(&u, "   "));
        assert!(TelegramAdapter::telegram_user_matches_allowed(&u, "*"));

        let c = Chat {
            id: -2002,
            chat_type: "channel".into(),
            title: None,
            username: Some("mychan".into()),
        };
        assert!(!TelegramAdapter::telegram_chat_matches_allowed(&c, "   "));
        assert!(TelegramAdapter::telegram_chat_matches_allowed(&c, "*"));
        assert!(TelegramAdapter::telegram_chat_matches_allowed(&c, "-2002"));
        assert!(!TelegramAdapter::telegram_chat_matches_allowed(&c, "other"));

        let mut blank_bot_cfg = base_cfg();
        blank_bot_cfg.bot_username = Some(" @ ".into());
        let blank_bot = TelegramAdapter::new(blank_bot_cfg).expect("blank_bot");
        assert!(!blank_bot.is_own_bot_message(&free_group_msg));
        assert!(!blank_bot.has_direct_bot_mention(&free_group_msg, false));

        let mut cmd_cfg = base_cfg();
        cmd_cfg.bot_username = Some("mybot".into());
        let cmd_adapter = TelegramAdapter::new(cmd_cfg).expect("cmd_adapter");
        let cmd_msg = mk_msg(serde_json::json!({
            "message_id": 4,
            "chat": { "id": -1001, "type": "group" },
            "text": "/help hi",
            "entities": [
                { "type": "mention", "offset": 99, "length": 5 },
                { "type": "bold", "offset": 6, "length": 2 },
                { "type": "bot_command", "offset": 0, "length": 5 }
            ]
        }));
        assert!(cmd_adapter.has_direct_bot_mention(&cmd_msg, true));

        let other_cmd = mk_msg(serde_json::json!({
            "message_id": 5,
            "chat": { "id": -1001, "type": "group" },
            "text": "/help@other",
            "entities": [{ "type": "bot_command", "offset": 0, "length": 11 }]
        }));
        assert!(!cmd_adapter.has_direct_bot_mention(&other_cmd, true));

        let reply_no_from = mk_msg(serde_json::json!({
            "message_id": 6,
            "chat": { "id": -1001, "type": "group" },
            "reply_to_message": { "message_id": 1, "chat": { "id": -1001, "type": "group" } }
        }));
        assert!(!cmd_adapter.is_reply_to_bot(&reply_no_from));

        let reply_no_user = mk_msg(serde_json::json!({
            "message_id": 7,
            "chat": { "id": -1001, "type": "group" },
            "reply_to_message": {
                "message_id": 1,
                "chat": { "id": -1001, "type": "group" },
                "from": { "id": 5, "is_bot": false }
            }
        }));
        assert!(!cmd_adapter.is_reply_to_bot(&reply_no_user));
    }

    #[tokio::test]
    async fn telegram_http_and_trait_edge_branches() {
        let server = MockServer::start().await;
        let mut cfg = base_cfg();
        cfg.reactions = true;
        cfg.rich_messages = true;
        let adapter = mk_adapter(cfg, server.uri());

        // image_approval.rs: invalid reaction message_id & non-approval callback
        assert!(adapter
            .set_message_reaction("123", "not-a-num", Some("👍"))
            .await
            .is_err());
        let cq = CallbackQuery {
            id: "cq1".into(),
            from: User {
                id: 1,
                first_name: None,
                username: None,
                is_bot: None,
            },
            message: None,
            data: Some("other:data".into()),
            chat_instance: None,
        };
        assert!(!adapter.handle_approval_callback(&cq).await.expect("cb"));

        // adapter_impl.rs: delete_message invalid id
        assert!(PlatformAdapter::delete_message(&adapter, "123", "bad")
            .await
            .is_err());

        // adapter_impl.rs: delete_message ok=false, description=None
        Mock::given(method("POST"))
            .and(path("/deleteMessage"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "ok": false, "description": null })),
            )
            .mount(&server)
            .await;
        assert!(PlatformAdapter::delete_message(&adapter, "123", "99")
            .await
            .is_err());

        // core.rs: register_command_menu ok=false, description=None
        Mock::given(method("POST"))
            .and(path("/setMyCommands"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "ok": false, "description": null })),
            )
            .mount(&server)
            .await;
        assert!(adapter.register_command_menu().await.is_err());

        // media_delivery.rs: send_sticker_by_id result=None, description=None
        Mock::given(method("POST"))
            .and(path("/sendSticker"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "ok": true, "result": null })),
            )
            .mount(&server)
            .await;
        assert!(adapter.send_sticker_by_id("123", "stk1").await.is_err());

        // polling.rs: get_updates result=None, delete_webhook ok=false, sleep_backoff
        Mock::given(method("POST"))
            .and(path("/getUpdates"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "ok": true, "result": null })),
            )
            .mount(&server)
            .await;
        assert!(adapter.get_updates().await.expect("updates").is_empty());

        Mock::given(method("POST"))
            .and(path("/deleteWebhook"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "ok": false, "description": null })),
            )
            .mount(&server)
            .await;
        assert!(adapter.delete_webhook(true).await.is_err());

        adapter.backoff_ms.store(1, Ordering::SeqCst);
        adapter.sleep_backoff().await;

        // adapter_impl.rs: send_or_update_status + send_file
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "ok": true, "result": { "message_id": 42 } }),
                ),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        PlatformAdapter::send_or_update_status(&adapter, "123", "st", "working", None)
            .await
            .expect("status");

        Mock::given(method("POST"))
            .and(path("/sendDocument"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "ok": true, "result": { "message_id": 43 } }),
                ),
            )
            .mount(&server)
            .await;
        let tmp = tempfile::Builder::new()
            .suffix(".txt")
            .tempfile()
            .expect("tmp");
        std::fs::write(tmp.path(), b"hi").expect("write");
        PlatformAdapter::send_file(&adapter, "123", tmp.path().to_str().expect("utf8"), None)
            .await
            .expect("send_file");

        // text_delivery.rs: sendMessage result=None
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "ok": true, "result": null })),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert!(adapter.send_text("123", "plain", None, None).await.is_err());

        // text_delivery.rs: try_send_rich_text capability error + non-fallback error
        Mock::given(method("POST"))
            .and(path("/sendRichMessage"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "ok": false, "description": "no such method" }),
                ),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert_eq!(
            adapter
                .try_send_rich_text("123", "| a | b |\n| --- | --- |", None, None)
                .await
                .expect("fallback"),
            None
        );
        assert!(adapter.rich_send_is_disabled());

        Mock::given(method("POST"))
            .and(path("/sendRichMessage"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "ok": false, "description": "forbidden" })),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert!(adapter
            .try_send_rich_text("123", "| a | b |\n| --- | --- |", None, None)
            .await
            .is_err());

        // text_delivery.rs: try_edit_rich_text capability error + non-fallback error
        Mock::given(method("POST"))
            .and(path("/editMessageText"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "ok": false, "description": "no such method" }),
                ),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert_eq!(
            adapter
                .try_edit_rich_text("123", "10", "| a | b |\n| --- | --- |", None)
                .await
                .expect("edit fallback"),
            None
        );

        Mock::given(method("POST"))
            .and(path("/editMessageText"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "ok": false, "description": "forbidden" })),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert!(adapter
            .try_edit_rich_text("123", "10", "| a | b |\n| --- | --- |", None)
            .await
            .is_err());

        // text_delivery.rs: edit_text with thread_id + parse_mode
        Mock::given(method("POST"))
            .and(path("/editMessageText"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "ok": true, "result": true })),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        adapter
            .edit_text("123:45", "10", "plain", Some("HTML"))
            .await
            .expect("edit_text");

        // text_delivery.rs: send_json_with_thread_fallback ok=false retry failure
        let fallback_server = MockServer::start().await;
        let fb_adapter = mk_adapter(base_cfg(), fallback_server.uri());
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "ok": false, "description": "message thread not found" }),
            ))
            .up_to_n_times(1)
            .mount(&fallback_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "ok": false, "description": "retry failed" }),
                ),
            )
            .up_to_n_times(1)
            .mount(&fallback_server)
            .await;
        assert!(fb_adapter
            .send_json_with_thread_fallback::<SentMessage>(
                "sendMessage",
                serde_json::json!({ "chat_id": "123", "message_thread_id": 45, "text": "x" }),
            )
            .await
            .is_err());

        // text_delivery.rs: send_json_with_thread_fallback HTTP 400 with & without thread fields
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(ResponseTemplate::new(400).set_body_string("message thread not found"))
            .up_to_n_times(1)
            .mount(&fallback_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "ok": true, "result": { "message_id": 99 } }),
                ),
            )
            .up_to_n_times(1)
            .mount(&fallback_server)
            .await;
        assert!(fb_adapter
            .send_json_with_thread_fallback::<SentMessage>(
                "sendMessage",
                serde_json::json!({ "chat_id": "123", "message_thread_id": 45, "text": "x" }),
            )
            .await
            .is_ok());

        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(ResponseTemplate::new(400).set_body_string("message thread not found"))
            .up_to_n_times(1)
            .mount(&fallback_server)
            .await;
        assert!(fb_adapter
            .send_json_with_thread_fallback::<SentMessage>(
                "sendMessage",
                serde_json::json!({ "chat_id": "123", "text": "x" }),
            )
            .await
            .is_err());
    }
}
