//! Generic webhook platform adapter.
//!
//! Receives incoming HTTP webhooks with HMAC-SHA256 signature verification
//! and routes JSON payloads to the gateway. Outbound messages are queued
//! for the next poll from the external service.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Notify, RwLock};
use tracing::{debug, error, info, warn};

use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};

use crate::adapter::BasePlatformAdapter;
use crate::platforms::webhook_auth::{is_rejected_secret, verify_pinned_auth, ParsedHeaders};
pub use crate::platforms::webhook_auth::{
    system_clock, WebhookClock, WebhookSignatureScheme, REPLAY_WINDOW_SECS,
};
pub use crate::platforms::webhook_replay::{
    WebhookReplayStore, MAX_REPLAY_ENTRIES, REPLAY_TTL_SECS,
};

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookConfig {
    #[serde(default = "default_webhook_host")]
    pub host: String,
    #[serde(default = "default_webhook_port")]
    pub port: u16,
    #[serde(default = "default_webhook_path")]
    pub path: String,
    pub secret: String,
    #[serde(default)]
    pub signature_scheme: WebhookSignatureScheme,
    #[serde(default = "default_webhook_profile")]
    pub profile: String,
    #[serde(default)]
    pub replay_store_path: Option<PathBuf>,
    #[serde(skip)]
    pub invalid_config_error: Option<String>,
    #[serde(default = "default_webhook_rate_limit")]
    pub rate_limit: u32,
    #[serde(default = "default_webhook_max_body_bytes")]
    pub max_body_bytes: usize,
    #[serde(default)]
    pub routes: BTreeMap<String, WebhookRouteConfig>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WebhookRouteConfig {
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub event_types: Vec<String>,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default)]
    pub signature_scheme: WebhookSignatureScheme,
    #[serde(default)]
    pub deliver: Option<String>,
    #[serde(default)]
    pub deliver_only: bool,
    #[serde(default)]
    pub deliver_extra: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub chat_id: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub idempotency_header: Option<String>,
    #[serde(default)]
    pub rate_limit: Option<u32>,
}

const DELIVERY_TTL: Duration = Duration::from_secs(60 * 60);
const RATE_WINDOW: Duration = Duration::from_secs(60);
const MAX_HEADER_BYTES: usize = 16_384;
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(10);

fn default_webhook_profile() -> String {
    "default".to_string()
}

fn default_webhook_host() -> String {
    "0.0.0.0".to_string()
}
fn default_webhook_port() -> u16 {
    9000
}
fn default_webhook_path() -> String {
    "/webhook".to_string()
}
fn default_webhook_rate_limit() -> u32 {
    30
}
fn default_webhook_max_body_bytes() -> usize {
    1_048_576
}

// ---------------------------------------------------------------------------
// Incoming payload
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookPayload {
    pub chat_id: String,
    pub user_id: Option<String>,
    pub text: String,
    #[serde(default)]
    pub metadata: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Outbound message queue
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct OutboundMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    pub chat_id: String,
    pub text: String,
}

#[derive(Debug, Clone)]
struct RateWindow {
    started_at: Instant,
    count: u32,
}

// ---------------------------------------------------------------------------
// WebhookAdapter
// ---------------------------------------------------------------------------

pub struct WebhookAdapter {
    base: BasePlatformAdapter,
    config: WebhookConfig,
    stop_signal: Arc<Notify>,
    shutdown_tx: RwLock<Option<tokio::sync::oneshot::Sender<()>>>,
    outbound_queue: Arc<RwLock<VecDeque<OutboundMessage>>>,
    inbound_tx: Arc<RwLock<Option<tokio::sync::mpsc::Sender<WebhookPayload>>>>,
    seen_deliveries: Arc<RwLock<HashMap<String, Instant>>>,
    rate_windows: Arc<RwLock<HashMap<String, RateWindow>>>,
    replay_store: Result<Arc<WebhookReplayStore>, String>,
    clock: WebhookClock,
}

impl WebhookAdapter {
    pub fn new(config: WebhookConfig) -> Self {
        let base = BasePlatformAdapter::new(&config.secret);
        let replay_store = match config.replay_store_path.clone() {
            Some(path) => WebhookReplayStore::open(path).map(Arc::new),
            None => {
                Err("webhook replay_store_path is required for durable replay protection".into())
            }
        };
        Self {
            base,
            config,
            stop_signal: Arc::new(Notify::new()),
            shutdown_tx: RwLock::new(None),
            outbound_queue: Arc::new(RwLock::new(VecDeque::new())),
            inbound_tx: Arc::new(RwLock::new(None)),
            seen_deliveries: Arc::new(RwLock::new(HashMap::new())),
            rate_windows: Arc::new(RwLock::new(HashMap::new())),
            replay_store,
            clock: system_clock(),
        }
    }

    pub fn with_clock(mut self, clock: WebhookClock) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_replay_store(mut self, replay_store: Arc<WebhookReplayStore>) -> Self {
        self.replay_store = Ok(replay_store);
        self
    }

    pub fn config(&self) -> &WebhookConfig {
        &self.config
    }

    /// Checks config validity, secrets, and mandatory durable replay storage before start.
    fn validate_auth_safety(
        config: &WebhookConfig,
        replay_store: &Result<Arc<WebhookReplayStore>, String>,
    ) -> Result<(), GatewayError> {
        if let Some(err) = &config.invalid_config_error {
            return Err(GatewayError::Auth(err.clone()));
        }
        let routes = config.routes.iter().map(|(name, route)| {
            let secret = route.secret.as_deref().unwrap_or(&config.secret);
            (format!("route '{name}'"), secret)
        });
        let secrets = std::iter::once(("global".to_string(), config.secret.as_str())).chain(routes);
        for (owner, secret) in secrets {
            if is_rejected_secret(secret) {
                return Err(GatewayError::Auth(format!(
                    "webhook {owner} secret is blank, encodes a blank key, or uses retired INSECURE_NO_AUTH; configure a non-empty signing secret"
                )));
            }
        }
        if let Err(err) = replay_store {
            return Err(GatewayError::Auth(err.clone()));
        }
        Ok(())
    }

    /// Set a channel to forward inbound webhook payloads to.
    pub async fn set_inbound_sender(&self, tx: tokio::sync::mpsc::Sender<WebhookPayload>) {
        *self.inbound_tx.write().await = Some(tx);
    }

    /// Drain all queued outbound messages.
    pub async fn drain_outbound(&self) -> Vec<OutboundMessage> {
        let mut queue = self.outbound_queue.write().await;
        queue.drain(..).collect()
    }
}

fn lookup_payload_template_value(payload: &serde_json::Value, key: &str) -> Option<String> {
    if let Some(value) = lookup_string(payload, key) {
        return Some(value);
    }
    key.strip_prefix("payload.")
        .and_then(|stripped| lookup_string(payload, stripped))
}

impl WebhookAdapter {
    async fn spawn_listener<BindFuture>(
        &self,
        bind: impl FnOnce(SocketAddr) -> BindFuture + Send + 'static,
    ) -> Result<tokio::task::JoinHandle<()>, GatewayError>
    where
        BindFuture:
            std::future::Future<Output = std::io::Result<tokio::net::TcpListener>> + Send + 'static,
    {
        // Resolves names and bare IPv6 literals, which `"{host}:{port}"` parsing rejects.
        let host = self.config.host.as_str();
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, self.config.port))
            .await
            .map_err(|e| GatewayError::ConnectionFailed(format!("Invalid address {host}: {e}")))?
            .collect();
        Self::validate_auth_safety(&self.config, &self.replay_store)?;
        let addr = first_bind_addr(host, &addrs)?;

        info!(
            "Webhook adapter starting on port {} at path {}",
            self.config.port, self.config.path
        );

        let config = self.config.clone();
        let outbound_queue = self.outbound_queue.clone();
        let inbound_tx = self.inbound_tx.clone();
        let seen_deliveries = self.seen_deliveries.clone();
        let rate_windows = self.rate_windows.clone();
        let replay_store = self.replay_store.clone();
        let clock = self.clock.clone();

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        *self.shutdown_tx.write().await = Some(shutdown_tx);

        let task = tokio::spawn(async move {
            let listener = match bind(addr).await {
                Ok(l) => l,
                Err(e) => {
                    error!("Webhook server failed to bind: {e}");
                    return;
                }
            };

            info!("Webhook server listening on {addr}");

            super::listener::serve_connections(
                shutdown_rx,
                || listener.accept(),
                |stream, peer| {
                    let config = config.clone();
                    let outbound_queue = outbound_queue.clone();
                    let inbound_tx = inbound_tx.clone();
                    let seen_deliveries = seen_deliveries.clone();
                    let rate_windows = rate_windows.clone();
                    let replay_store = replay_store.clone();
                    let clock = clock.clone();
                    tokio::spawn(async move {
                        let res = handle_webhook_request(
                            stream,
                            peer,
                            config,
                            outbound_queue,
                            inbound_tx,
                            seen_deliveries,
                            rate_windows,
                            replay_store,
                            clock,
                        )
                        .await;
                        log_webhook_connection_result(peer, res);
                    });
                },
                log_webhook_accept_error,
            )
            .await;
            info!("Webhook server shutting down");
        });

        self.base.mark_running();
        Ok(task)
    }
}

#[async_trait]
impl PlatformAdapter for WebhookAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        drop(self.spawn_listener(tokio::net::TcpListener::bind).await?);
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        info!("Webhook adapter stopping");
        if let Some(tx) = self.shutdown_tx.write().await.take() {
            let _ = tx.send(());
        }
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
        let mut queue = self.outbound_queue.write().await;
        queue.push_back(OutboundMessage {
            platform: None,
            chat_id: chat_id.to_string(),
            text: text.to_string(),
        });
        Ok(())
    }

    async fn edit_message(
        &self,
        chat_id: &str,
        _message_id: &str,
        text: &str,
    ) -> Result<(), GatewayError> {
        self.send_message(chat_id, text, None).await
    }

    async fn send_file(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        let text = if let Some(cap) = caption {
            format!("[file:{}] {}", file_path, cap)
        } else {
            format!("[file:{}]", file_path)
        };
        self.send_message(chat_id, &text, None).await
    }

    async fn send_image_url(
        &self,
        chat_id: &str,
        image_url: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        let marker = image_marker_message(image_url, caption);
        self.send_message(chat_id, &marker, Some(ParseMode::Plain))
            .await
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }
    fn platform_name(&self) -> &str {
        "webhook"
    }
}

fn image_marker_message(image_url: &str, caption: Option<&str>) -> String {
    let mut marker = format!("[image] {image_url}");
    if let Some(cap) = caption.map(str::trim).filter(|s| !s.is_empty()) {
        marker.push_str(&format!(" | caption={cap}"));
    }
    marker
}

// ---------------------------------------------------------------------------
// HTTP request handler
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn handle_webhook_request(
    stream: tokio::net::TcpStream,
    _peer: SocketAddr,
    config: WebhookConfig,
    outbound_queue: Arc<RwLock<VecDeque<OutboundMessage>>>,
    inbound_tx: Arc<RwLock<Option<tokio::sync::mpsc::Sender<WebhookPayload>>>>,
    seen_deliveries: Arc<RwLock<HashMap<String, Instant>>>,
    rate_windows: Arc<RwLock<HashMap<String, RateWindow>>>,
    replay_store: Result<Arc<WebhookReplayStore>, String>,
    clock: WebhookClock,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::AsyncReadExt;

    let mut buf = Vec::with_capacity(4096);
    let (mut reader, mut writer) = stream.into_split();
    let deadline = tokio::time::Instant::now() + REQUEST_READ_TIMEOUT;
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES {
            write_json_response(&mut writer, 400, r#"{"error":"request head too large"}"#).await?;
            return Ok(());
        }
        let mut chunk = [0u8; 4096];
        let read = match tokio::time::timeout_at(deadline, reader.read(&mut chunk)).await {
            Ok(res) => res?,
            Err(_) => {
                write_json_response(&mut writer, 400, r#"{"error":"request head timeout"}"#)
                    .await?;
                return Ok(());
            }
        };
        if read == 0 {
            if buf.is_empty() {
                return Ok(());
            }
            write_json_response(&mut writer, 400, r#"{"error":"malformed request head"}"#).await?;
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..read]);
    };
    if header_end > MAX_HEADER_BYTES {
        write_json_response(&mut writer, 400, r#"{"error":"request head too large"}"#).await?;
        return Ok(());
    }
    let (method, path, headers) = match ParsedHeaders::parse_strict(&buf[..header_end]) {
        Ok(parsed) => parsed,
        Err(_) => {
            write_json_response(&mut writer, 400, r#"{"error":"malformed headers"}"#).await?;
            return Ok(());
        }
    };
    let declared_len = match headers.strict_content_length() {
        Ok(len) => len,
        Err(_) => {
            write_json_response(&mut writer, 400, r#"{"error":"invalid content-length"}"#).await?;
            return Ok(());
        }
    };
    let body_start = header_end + 4;
    let content_len = match declared_len {
        Some(len) => len,
        None => {
            if buf.len() > body_start {
                write_json_response(&mut writer, 400, r#"{"error":"missing content-length"}"#)
                    .await?;
                return Ok(());
            }
            0
        }
    };
    if content_len > config.max_body_bytes {
        write_json_response(&mut writer, 413, r#"{"error":"body too large"}"#).await?;
        return Ok(());
    }
    while buf.len().saturating_sub(body_start) < content_len {
        let remaining = content_len - buf.len().saturating_sub(body_start);
        let mut chunk = vec![0u8; remaining.min(8192)];
        let read = match tokio::time::timeout_at(deadline, reader.read(&mut chunk)).await {
            Ok(res) => res?,
            Err(_) => {
                write_json_response(&mut writer, 400, r#"{"error":"body read timeout"}"#).await?;
                return Ok(());
            }
        };
        if read == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..read]);
    }
    let received_body_len = buf.len().saturating_sub(body_start);
    if received_body_len != content_len {
        write_json_response(&mut writer, 400, r#"{"error":"body length mismatch"}"#).await?;
        return Ok(());
    }

    let body_bytes = &buf[body_start..body_start + content_len];
    let (method, path) = (method.as_str(), path.as_str());

    if method == "POST" && path == config.path {
        if !admit_authenticated(
            config.signature_scheme,
            &headers,
            body_bytes,
            &config.secret,
            &config.profile,
            "__root__",
            &replay_store,
            &clock,
        )
        .await
        {
            write_empty_response(&mut writer, 404).await?;
            return Ok(());
        }
        handle_simple_payload(&mut writer, body_bytes, inbound_tx).await?;
    } else if method == "POST" {
        match route_name_for_path(path, &config.path) {
            Some(route_name) => {
                let route_ctx = RoutePayloadContext {
                    config: &config,
                    outbound_queue: outbound_queue.clone(),
                    inbound_tx: inbound_tx.clone(),
                    seen_deliveries: seen_deliveries.clone(),
                    rate_windows: rate_windows.clone(),
                    replay_store: replay_store.clone(),
                    clock: clock.clone(),
                };
                handle_route_payload(&mut writer, route_name, &headers, body_bytes, route_ctx)
                    .await?;
            }
            None => write_empty_response(&mut writer, 404).await?,
        }
    } else if method == "GET" && path == format!("{}/outbound", config.path).as_str() {
        // Outbound polling is a Hermes-owned endpoint and always requires timestamped
        // Generic V2 HMAC with the global secret so non-timestamped inbound schemes
        // (GitHub, Linear, GitLab) can poll repeatedly whilst retaining replay protection.
        if !admit_authenticated(
            WebhookSignatureScheme::Generic,
            &headers,
            body_bytes,
            &config.secret,
            &config.profile,
            "__outbound__",
            &replay_store,
            &clock,
        )
        .await
        {
            write_empty_response(&mut writer, 404).await?;
            return Ok(());
        }
        let messages = outbound_queue.write().await.drain(..).collect::<Vec<_>>();
        let body = serde_json::to_string(&messages)?;
        write_json_response(&mut writer, 200, &body).await?;
    } else {
        write_empty_response(&mut writer, 404).await?;
    }

    Ok(())
}

enum AdmissionOutcome {
    Admitted,
    Rejected,
    DuplicateDeliveryHeader,
}

struct AdmissionRequest<'a> {
    scheme: WebhookSignatureScheme,
    headers: &'a ParsedHeaders,
    body_bytes: &'a [u8],
    secret: &'a str,
    profile: &'a str,
    route_scope: &'a str,
    custom_id_header: Option<&'a str>,
    replay_store: &'a Result<Arc<WebhookReplayStore>, String>,
    clock: &'a WebhookClock,
}

async fn admit_authenticated_with_idempotency(req: AdmissionRequest<'_>) -> AdmissionOutcome {
    let store = match req.replay_store {
        Ok(store) => Arc::clone(store),
        Err(err) => {
            warn!("webhook admission failed closed: replay store unavailable ({err})");
            return AdmissionOutcome::Rejected;
        }
    };
    let scheme = req.scheme;
    let headers_owned = req.headers.clone();
    let body_owned = req.body_bytes.to_vec();
    let secret_owned = req.secret.to_string();
    let profile_owned = req.profile.to_string();
    let route_owned = req.route_scope.to_string();
    let custom_id_owned = req.custom_id_header.map(|h| h.to_ascii_lowercase());
    let clock_owned = Arc::clone(req.clock);

    match tokio::task::spawn_blocking(move || {
        store.admit_with_clock(
            &profile_owned,
            &route_owned,
            || clock_owned(),
            |now| {
                let Some(digest) =
                    verify_pinned_auth(scheme, &headers_owned, &body_owned, &secret_owned, now)
                else {
                    return Ok(None);
                };
                if let Some(ref id_hdr) = custom_id_owned {
                    if headers_owned.unique(id_hdr).is_err() {
                        return Err(());
                    }
                }
                Ok(Some(digest))
            },
        )
    })
    .await
    .unwrap_or_else(|err| Err(format!("replay task failed: {err}")))
    {
        Ok(Ok(true)) => AdmissionOutcome::Admitted,
        Ok(Ok(false)) => AdmissionOutcome::Rejected,
        Ok(Err(())) => AdmissionOutcome::DuplicateDeliveryHeader,
        Err(err) => {
            warn!("webhook admission failed closed: {err}");
            AdmissionOutcome::Rejected
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn admit_authenticated(
    scheme: WebhookSignatureScheme,
    headers: &ParsedHeaders,
    body_bytes: &[u8],
    secret: &str,
    profile: &str,
    route_scope: &str,
    replay_store: &Result<Arc<WebhookReplayStore>, String>,
    clock: &WebhookClock,
) -> bool {
    matches!(
        admit_authenticated_with_idempotency(AdmissionRequest {
            scheme,
            headers,
            body_bytes,
            secret,
            profile,
            route_scope,
            custom_id_header: None,
            replay_store,
            clock,
        })
        .await,
        AdmissionOutcome::Admitted
    )
}

async fn handle_simple_payload(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    body_bytes: &[u8],
    inbound_tx: Arc<RwLock<Option<tokio::sync::mpsc::Sender<WebhookPayload>>>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match serde_json::from_slice::<WebhookPayload>(body_bytes) {
        Ok(payload) => {
            if let Some(tx) = inbound_tx.read().await.as_ref() {
                let _ = tx.send(payload).await;
            }
            write_json_response(writer, 200, r#"{"status":"ok"}"#).await?;
        }
        Err(e) => {
            let body = format!("{{\"error\":\"invalid payload: {e}\"}}");
            write_json_response(writer, 400, &body).await?;
        }
    }
    Ok(())
}

struct RoutePayloadContext<'a> {
    config: &'a WebhookConfig,
    outbound_queue: Arc<RwLock<VecDeque<OutboundMessage>>>,
    inbound_tx: Arc<RwLock<Option<tokio::sync::mpsc::Sender<WebhookPayload>>>>,
    seen_deliveries: Arc<RwLock<HashMap<String, Instant>>>,
    rate_windows: Arc<RwLock<HashMap<String, RateWindow>>>,
    replay_store: Result<Arc<WebhookReplayStore>, String>,
    clock: WebhookClock,
}

async fn handle_route_payload(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    route_name: &str,
    headers: &ParsedHeaders,
    body_bytes: &[u8],
    ctx: RoutePayloadContext<'_>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = ctx.config;
    let Some(route) = config.routes.get(route_name) else {
        write_empty_response(writer, 404).await?;
        return Ok(());
    };
    let secret = route.secret.as_deref().unwrap_or(&config.secret);
    match admit_authenticated_with_idempotency(AdmissionRequest {
        scheme: route.signature_scheme,
        headers,
        body_bytes,
        secret,
        profile: &config.profile,
        route_scope: route_name,
        custom_id_header: route.idempotency_header.as_deref(),
        replay_store: &ctx.replay_store,
        clock: &ctx.clock,
    })
    .await
    {
        AdmissionOutcome::Admitted => {}
        AdmissionOutcome::Rejected => {
            // The unknown-route reply, so a probe cannot tell which route names exist.
            write_empty_response(writer, 404).await?;
            return Ok(());
        }
        AdmissionOutcome::DuplicateDeliveryHeader => {
            write_json_response(writer, 400, r#"{"error":"duplicate delivery header"}"#).await?;
            return Ok(());
        }
    }

    let payload: serde_json::Value = match serde_json::from_slice(body_bytes) {
        Ok(value) => value,
        Err(e) => {
            let body = format!("{{\"error\":\"invalid payload: {e}\"}}");
            write_json_response(writer, 400, &body).await?;
            return Ok(());
        }
    };

    let event_type = event_type(headers, &payload);
    if !route.event_types.is_empty()
        && !route
            .event_types
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&event_type))
    {
        write_json_response(writer, 202, r#"{"status":"ignored"}"#).await?;
        return Ok(());
    }

    let delivery_id_opt = delivery_id(headers, route);
    if let Some(delivery_id) = delivery_id_opt {
        let key = format!("{route_name}:{delivery_id}");
        let mut seen = ctx.seen_deliveries.write().await;
        prune_seen(&mut seen);
        if seen.contains_key(&key) {
            write_json_response(writer, 202, r#"{"status":"duplicate"}"#).await?;
            return Ok(());
        }
        seen.insert(key, Instant::now());
    }

    if !check_rate_limit(
        route_name,
        route.rate_limit.unwrap_or(config.rate_limit),
        ctx.rate_windows.clone(),
    )
    .await
    {
        write_json_response(writer, 429, r#"{"error":"rate limit"}"#).await?;
        return Ok(());
    }

    let rendered = render_prompt(route.prompt.as_deref(), &payload, &event_type, route_name);

    if route.deliver_only {
        let chat_id = route
            .deliver_extra
            .get("chat_id")
            .and_then(|v| render_value(v, &payload, &event_type, route_name))
            .or_else(|| {
                route
                    .chat_id
                    .as_deref()
                    .map(|s| render_template(s, &payload, &event_type, route_name))
            })
            .filter(|s| !s.trim().is_empty());
        let Some(chat_id) = chat_id else {
            write_json_response(writer, 502, r#"{"error":"missing delivery chat_id"}"#).await?;
            return Ok(());
        };
        ctx.outbound_queue.write().await.push_back(OutboundMessage {
            platform: route.deliver.clone(),
            chat_id,
            text: rendered,
        });
        write_json_response(writer, 200, r#"{"status":"delivered"}"#).await?;
        return Ok(());
    }

    let chat_id = route
        .chat_id
        .as_deref()
        .map(|s| render_template(s, &payload, &event_type, route_name))
        .or_else(|| lookup_string(&payload, "chat_id"))
        .unwrap_or_else(|| route_name.to_string());
    let user_id = route
        .user_id
        .as_deref()
        .map(|s| render_template(s, &payload, &event_type, route_name))
        .or_else(|| lookup_string(&payload, "user_id"))
        .unwrap_or_else(|| "webhook-client".to_string());
    let payload = WebhookPayload {
        chat_id,
        user_id: Some(user_id),
        text: rendered,
        metadata: payload,
    };
    if let Some(tx) = ctx.inbound_tx.read().await.as_ref() {
        let _ = tx.send(payload).await;
    }
    write_json_response(writer, 202, r#"{"status":"accepted"}"#).await?;
    Ok(())
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn route_name_for_path<'a>(path: &'a str, base_path: &str) -> Option<&'a str> {
    if let Some(rest) = path.strip_prefix("/webhooks/") {
        return rest.split('/').next().filter(|s| !s.is_empty());
    }
    let prefix = format!("{}/", base_path.trim_end_matches('/'));
    path.strip_prefix(&prefix)
        .and_then(|rest| rest.split('/').next())
        .filter(|s| !s.is_empty())
}

fn event_type(headers: &ParsedHeaders, payload: &serde_json::Value) -> String {
    for key in ["x-github-event", "x-gitlab-event", "x-webhook-event"] {
        if let Some(value) = headers
            .unique(key)
            .ok()
            .flatten()
            .filter(|v| !v.trim().is_empty())
        {
            return value.trim().to_string();
        }
    }
    for key in ["event_type", "event", "action", "type"] {
        if let Some(value) = lookup_string(payload, key).filter(|v| !v.trim().is_empty()) {
            return value;
        }
    }
    "webhook".to_string()
}

fn delivery_id(headers: &ParsedHeaders, route: &WebhookRouteConfig) -> Option<String> {
    if let Some(header) = route.idempotency_header.as_deref() {
        if let Some(value) = headers
            .unique(&header.to_ascii_lowercase())
            .ok()
            .flatten()
            .filter(|v| !v.trim().is_empty())
        {
            return Some(value.trim().to_string());
        }
    }
    for key in [
        "x-github-delivery",
        "x-gitlab-event-uuid",
        "x-webhook-delivery",
        "svix-id",
        "idempotency-key",
    ] {
        if let Some(value) = headers
            .unique(key)
            .ok()
            .flatten()
            .filter(|v| !v.trim().is_empty())
        {
            return Some(value.trim().to_string());
        }
    }
    None
}

fn prune_seen(seen: &mut HashMap<String, Instant>) {
    let now = Instant::now();
    seen.retain(|_, at| now.duration_since(*at) <= DELIVERY_TTL);
}

async fn check_rate_limit(
    route_name: &str,
    limit: u32,
    rate_windows: Arc<RwLock<HashMap<String, RateWindow>>>,
) -> bool {
    if limit == 0 {
        return true;
    }
    let now = Instant::now();
    let mut windows = rate_windows.write().await;
    let window = windows.entry(route_name.to_string()).or_insert(RateWindow {
        started_at: now,
        count: 0,
    });
    if now.duration_since(window.started_at) >= RATE_WINDOW {
        window.started_at = now;
        window.count = 0;
    }
    if window.count >= limit {
        return false;
    }
    window.count += 1;
    true
}

fn render_prompt(
    template: Option<&str>,
    payload: &serde_json::Value,
    event_type: &str,
    route_name: &str,
) -> String {
    match template.map(str::trim).filter(|s| !s.is_empty()) {
        Some(template) => render_template(template, payload, event_type, route_name),
        None => format!(
            "Webhook event {event_type} on {route_name}:\n{}",
            serde_json::to_string_pretty(payload).unwrap_or_else(|_| payload.to_string())
        ),
    }
}

fn render_template(
    template: &str,
    payload: &serde_json::Value,
    event_type: &str,
    route_name: &str,
) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let (before, after_start) = rest.split_at(start);
        out.push_str(before);
        if let Some(end) = after_start.find('}') {
            let key = after_start[1..end].trim();
            if let Some(value) = lookup_template_value(payload, key, event_type, route_name) {
                out.push_str(&value);
            } else {
                out.push_str(&after_start[..=end]);
            }
            rest = &after_start[end + 1..];
        } else {
            out.push_str(after_start);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

fn lookup_template_value(
    payload: &serde_json::Value,
    key: &str,
    event_type: &str,
    route_name: &str,
) -> Option<String> {
    match key {
        "event" | "event_type" => return Some(event_type.to_string()),
        "route" | "route_name" => return Some(route_name.to_string()),
        _ => {}
    }
    lookup_payload_template_value(payload, key)
}

fn lookup_string(payload: &serde_json::Value, path: &str) -> Option<String> {
    let mut current = payload;
    for part in path.split('.') {
        current = current.get(part)?;
    }
    match current {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn render_value(
    value: &serde_json::Value,
    payload: &serde_json::Value,
    event_type: &str,
    route_name: &str,
) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(render_template(s, payload, event_type, route_name)),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

async fn write_empty_response(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    status: u16,
) -> Result<(), std::io::Error> {
    let reason = reason_phrase(status);
    let resp = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\n\r\n");
    writer.write_all(resp.as_bytes()).await
}

async fn write_json_response(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    status: u16,
    body: &str,
) -> Result<(), std::io::Error> {
    let reason = reason_phrase(status);
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(), body
    );
    writer.write_all(resp.as_bytes()).await
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        502 => "Bad Gateway",
        _ => "OK",
    }
}

/// Runs untrusted request bytes through the steps a webhook request takes once read
/// (header parsing, body bounds, routing, signature checks, payload parsing and prompt
/// rendering), without a socket. For the fuzz target in `fuzz/`.
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub fn fuzz_request(request: &[u8], template: &str) {
    use base64::Engine;
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    const SECRET: &str = "fuzz-secret";
    const FIXED_NOW: i64 = 1_700_000_000;
    let Some(header_end) = find_header_end(request) else {
        return;
    };
    let Ok((_method, path, headers)) = ParsedHeaders::parse_strict(&request[..header_end]) else {
        return;
    };
    let Ok(declared) = headers.strict_content_length() else {
        return;
    };
    let body_start = header_end + 4;
    let content_len = declared.unwrap_or(0);
    if content_len > default_webhook_max_body_bytes()
        || request.len().saturating_sub(body_start) != content_len
    {
        return;
    }
    let body = &request[body_start..body_start + content_len];
    if let Some(route) = route_name_for_path(&path, &default_webhook_path()) {
        assert!(!route.is_empty() && !route.contains('/'), "{route:?}");
    }

    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).expect("HMAC takes any key");
    mac.update(b"1700000000.");
    mac.update(body);
    let v2_hex: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let v2_raw = format!(
        "POST /webhook HTTP/1.1\r\nX-Webhook-Timestamp: 1700000000\r\nX-Webhook-Signature-V2: {v2_hex}"
    );
    let (_, _, v2_headers) = ParsedHeaders::parse_strict(v2_raw.as_bytes()).unwrap();
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Generic,
        &v2_headers,
        body,
        SECRET,
        FIXED_NOW
    )
    .is_some());
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).expect("HMAC takes any key");
    mac.update(&[b"msg_1.1700000000.", body].concat());
    let svix_signature =
        base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
    let svix_raw = format!(
        "POST /webhook HTTP/1.1\r\nsvix-id: msg_1\r\nsvix-timestamp: 1700000000\r\nsvix-signature: v1,{svix_signature}"
    );
    let (_, _, svix_headers) = ParsedHeaders::parse_strict(svix_raw.as_bytes()).unwrap();
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Svix,
        &svix_headers,
        body,
        SECRET,
        FIXED_NOW
    )
    .is_some());
    let _ = verify_pinned_auth(
        WebhookSignatureScheme::Generic,
        &headers,
        body,
        SECRET,
        FIXED_NOW,
    );
    let _ = is_rejected_secret(template);

    let _ = serde_json::from_slice::<WebhookPayload>(body);
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(body) else {
        return;
    };
    let event = event_type(&headers, &payload);
    let _ = delivery_id(&headers, &WebhookRouteConfig::default());
    let rendered = render_prompt(Some(template), &payload, &event, "route");
    let template = template.trim();
    if !template.is_empty() && !template.contains('{') {
        assert_eq!(rendered, template);
    }
}

fn first_bind_addr(host: &str, addrs: &[SocketAddr]) -> Result<SocketAddr, GatewayError> {
    addrs.first().copied().ok_or_else(|| {
        GatewayError::ConnectionFailed(format!("Invalid address {host}: no address"))
    })
}

fn log_webhook_connection_result(
    peer: SocketAddr,
    result: Result<(), Box<dyn std::error::Error + Send + Sync>>,
) {
    if let Err(e) = result {
        debug!("Webhook connection error from {peer}: {e}");
    }
}

fn log_webhook_accept_error(e: &std::io::Error) {
    warn!("Webhook accept error: {e}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    const TEST_NOW: i64 = 1_760_000_000;

    fn test_clock() -> WebhookClock {
        Arc::new(|| Some(TEST_NOW))
    }

    fn sign(secret: &str, body: &[u8]) -> String {
        type HmacSha256 = Hmac<Sha256>;
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        let bytes = mac.finalize().into_bytes();
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    }

    fn sign_v2(secret: &str, ts: i64, body: &[u8]) -> String {
        let mut msg = format!("{ts}.").into_bytes();
        msg.extend_from_slice(body);
        sign(secret, &msg)
    }

    fn make_adapter(mut config: WebhookConfig) -> (tempfile::TempDir, WebhookAdapter) {
        let dir = tempfile::tempdir().unwrap();
        config.replay_store_path = Some(dir.path().join("replay.sqlite3"));
        (dir, WebhookAdapter::new(config).with_clock(test_clock()))
    }

    #[test]
    fn replay_fixture_removes_the_database_after_the_adapter_closes() {
        let path = {
            let (_dir, adapter) =
                make_adapter(config_with_route_secret("127.0.0.1", "route-secret"));
            let path = adapter.config.replay_store_path.clone().unwrap();
            assert!(path.is_file());
            path
        };
        assert!(!path.parent().unwrap().exists());
    }

    #[test]
    fn strict_header_parser_validates_request_line_and_content_length() {
        let buf = b"POST /webhook HTTP/1.1\r\nContent-Length: 7\r\n\r\n{\"a\":1}";
        let header_end = find_header_end(buf).unwrap();
        let (method, path, headers) = ParsedHeaders::parse_strict(&buf[..header_end]).unwrap();
        assert_eq!((method.as_str(), path.as_str()), ("POST", "/webhook"));
        assert_eq!(headers.strict_content_length().unwrap(), Some(7));

        let get_buf = b"GET /webhook/outbound HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let get_end = find_header_end(get_buf).unwrap();
        let (_, _, get_headers) = ParsedHeaders::parse_strict(&get_buf[..get_end]).unwrap();
        assert_eq!(get_headers.strict_content_length().unwrap(), None);
    }

    #[test]
    fn insecure_no_auth_and_missing_replay_store_are_refused_on_all_binds() {
        for host in ["0.0.0.0", "127.0.0.1", "localhost", "::1"] {
            let config = WebhookConfig {
                port: 9000,
                host: host.to_string(),
                path: "/webhook".to_string(),
                secret: "INSECURE_NO_AUTH".to_string(),
                signature_scheme: WebhookSignatureScheme::Generic,
                profile: "default".to_string(),
                replay_store_path: None,
                invalid_config_error: None,
                rate_limit: default_webhook_rate_limit(),
                max_body_bytes: default_webhook_max_body_bytes(),
                routes: BTreeMap::new(),
            };
            let (_dir, adapter) = make_adapter(config);
            let err = WebhookAdapter::validate_auth_safety(&adapter.config, &adapter.replay_store)
                .unwrap_err();
            assert!(
                err.to_string().contains("INSECURE_NO_AUTH"),
                "{host}: {err}"
            );
        }

        let no_store = WebhookAdapter::new(WebhookConfig {
            port: 9000,
            host: "127.0.0.1".to_string(),
            path: "/webhook".to_string(),
            secret: "good-secret".to_string(),
            signature_scheme: WebhookSignatureScheme::Generic,
            profile: "default".to_string(),
            replay_store_path: None,
            invalid_config_error: None,
            rate_limit: default_webhook_rate_limit(),
            max_body_bytes: default_webhook_max_body_bytes(),
            routes: BTreeMap::new(),
        });
        let err = WebhookAdapter::validate_auth_safety(&no_store.config, &no_store.replay_store)
            .unwrap_err();
        assert!(err.to_string().contains("replay_store_path"), "{err}");
    }

    /// The documented loopback hosts start with a real secret and durable replay store.
    #[tokio::test]
    async fn loopback_host_names_start() {
        for host in ["127.0.0.1", "localhost", "::1"] {
            let (dir, adapter) = make_adapter(WebhookConfig {
                host: host.into(),
                port: 0,
                path: "/webhook".into(),
                secret: "loopback-secret".into(),
                signature_scheme: WebhookSignatureScheme::Generic,
                profile: "default".into(),
                replay_store_path: None,
                invalid_config_error: None,
                rate_limit: default_webhook_rate_limit(),
                max_body_bytes: default_webhook_max_body_bytes(),
                routes: BTreeMap::new(),
            });
            adapter
                .start()
                .await
                .unwrap_or_else(|e| panic!("{host}: {e}"));
            adapter.stop().await.unwrap();
            // stop signals the detached listener. Windows needs its SQLite handle closed.
            let store = Arc::downgrade(adapter.replay_store.as_ref().unwrap());
            drop(adapter);
            tokio::time::timeout(Duration::from_secs(10), async {
                while store.strong_count() != 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the stopped listener releases its replay store");
            dir.close().expect("remove the closed replay database");
        }
    }

    #[tokio::test]
    async fn malformed_bind_host_leaves_adapter_stopped() {
        let config = config_with_route_secret("127.0.0.1\0", "fixture-route-secret");
        let (_dir, adapter) = make_adapter(config);
        let error = adapter.start().await.unwrap_err();
        assert!(matches!(
            error,
            GatewayError::ConnectionFailed(message) if message.starts_with("Invalid address")
        ));
        assert!(!adapter.is_running());
        assert!(adapter.shutdown_tx.read().await.is_none());
    }

    #[tokio::test]
    async fn started_loopback_listener_delivers_one_request_and_stops() {
        use tokio::io::AsyncReadExt;
        use tokio::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut config = config_with_route_secret("127.0.0.1", "fixture-route-secret");
        config.port = addr.port();
        config.path = "/fixture-webhook".into();
        let request = signed_post(
            &config.path,
            &config.secret,
            r#"{"chat_id":"fixture-chat","text":"A fixture note","user_id":"fixture-sender"}"#,
            "",
        );
        let (_dir, adapter) = make_adapter(config);
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        adapter.set_inbound_sender(tx).await;
        let task = adapter
            .spawn_listener(move |configured| {
                assert_eq!(configured, addr);
                std::future::ready(Ok(listener))
            })
            .await
            .unwrap();
        let started = adapter.is_running();

        let result = tokio::time::timeout(Duration::from_secs(10), async {
            let mut client = TcpStream::connect(addr).await?;
            client.write_all(request.as_bytes()).await?;
            client.shutdown().await?;
            let mut response = String::new();
            client.read_to_string(&mut response).await?;
            Ok::<_, std::io::Error>(response)
        })
        .await;
        adapter.stop().await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the stopped adapter closes its listener")
            .expect("listener task");
        assert!(started);
        assert!(!adapter.is_running());

        let response = result.expect("complete signed loopback request").unwrap();
        assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
        let payload = rx.try_recv().expect("one dispatch before the HTTP reply");
        assert_eq!(payload.chat_id, "fixture-chat");
        assert_eq!(payload.text, "A fixture note");
        assert_eq!(payload.user_id.as_deref(), Some("fixture-sender"));
        assert_eq!(
            rx.try_recv().unwrap_err(),
            tokio::sync::mpsc::error::TryRecvError::Empty
        );
    }

    fn config_with_route_secret(host: &str, route_secret: &str) -> WebhookConfig {
        let mut routes = BTreeMap::new();
        routes.insert(
            "open".into(),
            WebhookRouteConfig {
                secret: Some(route_secret.into()),
                ..WebhookRouteConfig::default()
            },
        );
        WebhookConfig {
            host: host.into(),
            port: 9000,
            path: "/webhook".into(),
            secret: "global-secret".into(),
            signature_scheme: WebhookSignatureScheme::Generic,
            profile: "default".into(),
            replay_store_path: None,
            invalid_config_error: None,
            rate_limit: default_webhook_rate_limit(),
            max_body_bytes: default_webhook_max_body_bytes(),
            routes,
        }
    }

    #[test]
    fn blank_and_retired_secrets_are_refused() {
        assert_eq!(sign("\0", b"{}"), sign("", b"{}"));
        for host in ["0.0.0.0", "127.0.0.1"] {
            for secret in [
                "",
                "  ",
                "\0",
                "whsec_",
                "whsec_ICAg",
                "whsec_AA==",
                "INSECURE_NO_AUTH",
                " INSECURE_NO_AUTH ",
            ] {
                let (_route_dir, route) = make_adapter(config_with_route_secret(host, secret));
                let err = WebhookAdapter::validate_auth_safety(&route.config, &route.replay_store)
                    .unwrap_err();
                assert!(err.to_string().contains("'open'"), "{err}");

                let mut global_cfg = config_with_route_secret(host, "route-secret");
                global_cfg.secret = secret.into();
                let (_global_dir, global) = make_adapter(global_cfg);
                assert!(
                    WebhookAdapter::validate_auth_safety(&global.config, &global.replay_store)
                        .is_err()
                );
            }
        }
        let (_svix_dir, svix) = make_adapter(config_with_route_secret(
            "0.0.0.0",
            "whsec_YWdlbnRtYWlsLXNlY3JldA==",
        ));
        WebhookAdapter::validate_auth_safety(&svix.config, &svix.replay_store).unwrap();
    }

    /// Secrets that only look like a blank Svix key start, and sign with their own bytes.
    #[test]
    fn whsec_lookalike_secrets_start() {
        let lookalikes = [" whsec_", "whsec_!!"];
        for host in ["0.0.0.0", "127.0.0.1"] {
            for secret in lookalikes {
                let (_route_dir, route) = make_adapter(config_with_route_secret(host, secret));
                WebhookAdapter::validate_auth_safety(&route.config, &route.replay_store).unwrap();
                let mut global_cfg = config_with_route_secret(host, "route-secret");
                global_cfg.secret = secret.into();
                let (_global_dir, global) = make_adapter(global_cfg);
                WebhookAdapter::validate_auth_safety(&global.config, &global.replay_store).unwrap();
            }
        }
        for lookalike in lookalikes {
            let signature = sign_v2(lookalike, TEST_NOW, b"{}");
            let raw = format!(
                "POST /webhook HTTP/1.1\r\nX-Webhook-Timestamp: {TEST_NOW}\r\nX-Webhook-Signature-V2: {signature}"
            );
            let (_, _, headers) = ParsedHeaders::parse_strict(raw.as_bytes()).unwrap();
            assert!(
                verify_pinned_auth(
                    WebhookSignatureScheme::Generic,
                    &headers,
                    b"{}",
                    lookalike,
                    TEST_NOW
                )
                .is_some(),
                "{lookalike}"
            );
        }
    }

    #[test]
    fn render_prompt_supports_dot_notation_and_fallback() {
        let payload = serde_json::json!({
            "pull_request": {"number": 42, "title": "Fix bug"},
            "sender": {"login": "octocat"}
        });
        let rendered = render_prompt(
            Some("PR #{pull_request.number}: {payload.pull_request.title} by {sender.login}"),
            &payload,
            "pull_request",
            "github",
        );
        assert_eq!(rendered, "PR #42: Fix bug by octocat");

        let fallback = render_prompt(None, &payload, "push", "github");
        assert!(fallback.contains("Webhook event push on github"));
        assert!(fallback.contains("octocat"));

        let payload = serde_json::json!({"confirmed": true, "label": null, "rooms": ["workshop"]});
        let rendered = render_prompt(
            Some("{confirmed} {label} {rooms} {missing} {unfinished"),
            &payload,
            "registration",
            "workshop",
        );
        assert_eq!(
            rendered,
            r#"true {label} ["workshop"] {missing} {unfinished"#
        );
    }

    #[tokio::test]
    async fn route_payload_filters_duplicates_and_rate_limits() {
        let mut routes = BTreeMap::new();
        routes.insert(
            "github".into(),
            WebhookRouteConfig {
                prompt: Some("opened {pull_request.title}".into()),
                event_types: vec!["pull_request".into()],
                secret: Some("route-secret".into()),
                rate_limit: Some(1),
                ..WebhookRouteConfig::default()
            },
        );
        let config = WebhookConfig {
            host: "127.0.0.1".into(),
            port: 0,
            path: "/webhook".into(),
            secret: "global-secret".into(),
            signature_scheme: WebhookSignatureScheme::Generic,
            profile: "default".into(),
            replay_store_path: None,
            invalid_config_error: None,
            rate_limit: 30,
            max_body_bytes: default_webhook_max_body_bytes(),
            routes,
        };
        let body = br#"{"pull_request":{"title":"Rust parity"},"chat_id":"chat-1"}"#;
        let raw_headers = format!(
            "POST /webhook/github HTTP/1.1\r\nX-GitHub-Event: pull_request\r\nX-GitHub-Delivery: delivery-1\r\nX-Hub-Signature-256: sha256={}",
            sign("route-secret", body)
        );
        let (_, _, headers) = ParsedHeaders::parse_strict(raw_headers.as_bytes()).unwrap();

        let payload: serde_json::Value = serde_json::from_slice(body).unwrap();
        assert_eq!(
            event_type(&headers, &payload),
            "pull_request",
            "provider event header wins"
        );
        let seen = Arc::new(RwLock::new(HashMap::new()));
        let rate = Arc::new(RwLock::new(HashMap::new()));
        assert!(check_rate_limit("github", 1, rate.clone()).await);
        assert!(!check_rate_limit("github", 1, rate).await);

        let key = format!(
            "github:{}",
            delivery_id(&headers, config.routes.get("github").unwrap()).unwrap()
        );
        seen.write().await.insert(key.clone(), Instant::now());
        assert!(seen.read().await.contains_key(&key));
    }

    #[tokio::test]
    async fn expired_route_rate_window_allows_one_new_event() {
        let windows = Arc::new(RwLock::new(HashMap::from([(
            "updates".into(),
            RateWindow {
                started_at: Instant::now() - RATE_WINDOW,
                count: 1,
            },
        )])));

        assert!(check_rate_limit("updates", 1, windows.clone()).await);
        assert!(!check_rate_limit("updates", 1, windows).await);
    }

    /// What `handle_route_payload` writes for `route_name` and a `{}` body with `signature`.
    async fn route_reply(config: &WebhookConfig, route_name: &str, signature: &str) -> String {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let (_read, mut writer) = server.into_split();
        let dir = tempfile::tempdir().unwrap();
        let ctx = RoutePayloadContext {
            config,
            outbound_queue: Arc::new(RwLock::new(VecDeque::new())),
            inbound_tx: Arc::new(RwLock::new(None)),
            seen_deliveries: Arc::new(RwLock::new(HashMap::new())),
            rate_windows: Arc::new(RwLock::new(HashMap::new())),
            replay_store: WebhookReplayStore::open(dir.path().join("replay.sqlite3")).map(Arc::new),
            clock: test_clock(),
        };
        let raw = format!(
            "POST /webhook/{route_name} HTTP/1.1\r\nX-Webhook-Timestamp: {TEST_NOW}\r\nX-Webhook-Signature-V2: {signature}"
        );
        let (_, _, headers) = ParsedHeaders::parse_strict(raw.as_bytes()).unwrap();
        handle_route_payload(&mut writer, route_name, &headers, b"{}", ctx)
            .await
            .unwrap();
        drop(writer);
        let mut reply = String::new();
        client.read_to_string(&mut reply).await.unwrap();
        reply
    }

    /// A bad signature on a configured route gets the reply an unknown route gets, so route
    /// names cannot be found by probing.
    #[tokio::test]
    async fn a_bad_signature_reads_as_an_unknown_route() {
        let mut routes = BTreeMap::new();
        routes.insert(
            "deploys".into(),
            WebhookRouteConfig {
                secret: Some("route-secret".into()),
                ..WebhookRouteConfig::default()
            },
        );
        // Signed with the global secret it falls back to.
        routes.insert("alerts".into(), WebhookRouteConfig::default());
        let config = WebhookConfig {
            host: "127.0.0.1".into(),
            port: 0,
            path: "/webhook".into(),
            secret: "global-secret".into(),
            signature_scheme: WebhookSignatureScheme::Generic,
            profile: "default".into(),
            replay_store_path: None,
            invalid_config_error: None,
            rate_limit: 30,
            max_body_bytes: default_webhook_max_body_bytes(),
            routes,
        };
        let bad = "00";
        let unknown = route_reply(&config, "no-such-route", bad).await;
        assert!(unknown.starts_with("HTTP/1.1 404"), "{unknown}");
        for route in ["deploys", "alerts"] {
            assert_eq!(route_reply(&config, route, bad).await, unknown, "{route}");
        }

        // A valid V2 signature still gets past the check.
        for (route, secret) in [("deploys", "route-secret"), ("alerts", "global-secret")] {
            let signature = sign_v2(secret, TEST_NOW, b"{}");
            let reply = route_reply(&config, route, &signature).await;
            assert!(reply.starts_with("HTTP/1.1 2"), "{route}: {reply}");
        }
    }

    /// What `handle_webhook_request` replies to a raw `request`.
    async fn request_reply(adapter: &WebhookAdapter, request: &str) -> String {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server, peer) = listener.accept().await.unwrap();
        client.write_all(request.as_bytes()).await.unwrap();
        client.shutdown().await.unwrap();
        handle_webhook_request(
            server,
            peer,
            adapter.config.clone(),
            adapter.outbound_queue.clone(),
            adapter.inbound_tx.clone(),
            adapter.seen_deliveries.clone(),
            adapter.rate_windows.clone(),
            adapter.replay_store.clone(),
            adapter.clock.clone(),
        )
        .await
        .unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).await.unwrap();
        reply
    }

    fn signed_post_at(path: &str, secret: &str, ts: i64, body: &str, headers: &str) -> String {
        format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nX-Webhook-Timestamp: {ts}\r\nX-Webhook-Signature-V2: {}\r\n{headers}\r\n{body}",
            body.len(),
            sign_v2(secret, ts, body.as_bytes()),
        )
    }

    fn signed_post(path: &str, secret: &str, body: &str, headers: &str) -> String {
        signed_post_at(path, secret, TEST_NOW, body, headers)
    }

    #[tokio::test]
    async fn empty_connection_and_unknown_path_do_not_queue_messages() {
        let config = config_with_route_secret("127.0.0.1", "route-fixture");
        let (_dir, adapter) = make_adapter(config);
        let (sender, mut received) = tokio::sync::mpsc::channel(1);
        adapter.set_inbound_sender(sender).await;

        assert!(request_reply(&adapter, "").await.is_empty());
        let reply = request_reply(
            &adapter,
            "GET /elsewhere HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .await;
        assert!(reply.starts_with("HTTP/1.1 404 "), "{reply}");
        assert!(matches!(
            received.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        assert!(adapter.drain_outbound().await.is_empty());
    }

    /// `gateway.multiplex_profiles` adds no `/p/<profile>/` prefix yet: with multiplexing off,
    /// a validly signed request under `/p/`, `/p/default/` included, is an unknown path.
    #[tokio::test]
    async fn profile_prefix_paths_are_not_found_without_multiplexing() {
        let config = config_with_route_secret("127.0.0.1", "route-fixture");
        let (_dir, adapter) = make_adapter(config);
        let (sender, mut received) = tokio::sync::mpsc::channel(1);
        adapter.set_inbound_sender(sender).await;
        let body = r#"{"chat_id":"fixture-chat","text":"hello"}"#;
        for (idx, (path, secret)) in [
            ("/p/default/webhook", "global-secret"),
            ("/p/default/webhooks/open", "route-fixture"),
            ("/p/default/webhook/open", "route-fixture"),
            ("/p/work/webhooks/open", "route-fixture"),
        ]
        .into_iter()
        .enumerate()
        {
            let request = signed_post_at(path, secret, TEST_NOW + idx as i64, body, "");
            let reply = request_reply(&adapter, &request).await;
            assert!(reply.starts_with("HTTP/1.1 404 "), "{path}: {reply}");
        }
        let poll = "GET /p/default/webhook/outbound HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let reply = request_reply(&adapter, poll).await;
        assert!(reply.starts_with("HTTP/1.1 404 "), "{reply}");
        assert!(matches!(
            received.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn signed_simple_requests_forward_only_valid_payloads_within_the_body_limit() {
        let mut config = config_with_route_secret("127.0.0.1", "route-secret");
        config.max_body_bytes = 128;
        let (_dir, adapter) = make_adapter(config);
        let (sender, mut received) = tokio::sync::mpsc::channel(8);
        adapter.set_inbound_sender(sender).await;
        let body = r#"{"chat_id":"fixture-chat","user_id":"fixture-user","text":"hello","metadata":{"count":2}}"#;
        let oversized_body = serde_json::json!({
            "chat_id": "fixture-chat",
            "text": "x".repeat(128)
        })
        .to_string();
        for (idx, (path, request_body, signing_secret, status, expected_body)) in [
            ("/webhook", body, "route-secret", 404, ""),
            ("/webhook", "{}", "global-secret", 400, "invalid payload"),
            (
                "/webhook",
                oversized_body.as_str(),
                "global-secret",
                413,
                r#"{"error":"body too large"}"#,
            ),
            ("/other", body, "global-secret", 404, ""),
            ("/webhook", body, "global-secret", 200, r#"{"status":"ok"}"#),
        ]
        .into_iter()
        .enumerate()
        {
            let request = signed_post_at(
                path,
                signing_secret,
                TEST_NOW + idx as i64,
                request_body,
                "",
            );
            let reply = request_reply(&adapter, &request).await;
            assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")), "{reply}");
            let (_, response_body) = reply.split_once("\r\n\r\n").expect("HTTP response body");
            if status == 400 {
                assert!(response_body.contains(expected_body), "{reply}");
            } else {
                assert_eq!(response_body, expected_body);
            }
            if status != 200 {
                assert!(matches!(
                    received.try_recv(),
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty)
                ));
            }
        }
        let payload = received.try_recv().expect("accepted payload");
        assert_eq!(payload.chat_id, "fixture-chat");
        assert_eq!(payload.user_id.as_deref(), Some("fixture-user"));
        assert_eq!(payload.text, "hello");
        assert_eq!(payload.metadata, serde_json::json!({"count": 2}));
        assert!(matches!(
            received.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn webhook_defaults_accept_a_signed_body_larger_than_one_read() {
        let signing_key = "webhook-fixture";
        let config: WebhookConfig =
            serde_json::from_value(serde_json::json!({"secret": signing_key})).unwrap();
        assert_eq!(config.host, "0.0.0.0");
        assert_eq!(config.port, 9000);
        assert_eq!(config.path, "/webhook");
        assert_eq!(config.rate_limit, 30);
        assert_eq!(config.max_body_bytes, 1_048_576);
        assert!(config.routes.is_empty());

        let (_dir, adapter) = make_adapter(config);
        let (sender, mut received) = tokio::sync::mpsc::channel(1);
        adapter.set_inbound_sender(sender).await;
        let text = "Survey complete.\n".repeat(1024);
        let body = serde_json::json!({"chat_id": "croft-manor", "text": text}).to_string();
        let request = signed_post("/webhook", signing_key, &body, "");
        let reply = request_reply(&adapter, &request).await;
        assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
        assert!(reply.ends_with(r#"{"status":"ok"}"#), "{reply}");
        let payload = received.try_recv().expect("accepted payload");
        assert_eq!(payload.chat_id, "croft-manor");
        assert_eq!(payload.text, text);
    }

    #[tokio::test]
    async fn signed_route_requests_filter_events_deduplicate_and_share_the_rate_limit() {
        let mut config = config_with_route_secret("127.0.0.1", "route-secret");
        let route = config.routes.get_mut("open").expect("fixture route");
        route.prompt = Some("received {event} for {ticket.label}".into());
        route.event_types = vec!["created".into()];
        route.chat_id = Some("{ticket.id}".into());
        route.user_id = Some("{actor}".into());
        route.idempotency_header = Some("X-Fixture-Id".into());
        route.rate_limit = Some(1);
        let (_dir, adapter) = make_adapter(config);
        let (sender, mut received) = tokio::sync::mpsc::channel(8);
        adapter.set_inbound_sender(sender).await;

        let request = signed_post("/webhook/open", "route-secret", "{\"event\":", "");
        let reply = request_reply(&adapter, &request).await;
        let (status, body) = reply.split_once("\r\n\r\n").expect("HTTP response body");
        assert!(status.starts_with("HTTP/1.1 400 "), "{reply}");
        assert!(body.contains("invalid payload"), "{reply}");
        assert!(matches!(
            received.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));

        let body =
            r#"{"event":"created","ticket":{"id":41,"label":"fixtures"},"actor":"reviewer"}"#;
        for (idx, (event, delivery_id, status, response_body)) in [
            ("updated", "event-1", 202, r#"{"status":"ignored"}"#),
            ("CREATED", "event-1", 202, r#"{"status":"accepted"}"#),
            ("CREATED", "event-1", 202, r#"{"status":"duplicate"}"#),
            ("CREATED", "event-2", 429, r#"{"error":"rate limit"}"#),
        ]
        .into_iter()
        .enumerate()
        {
            let headers = format!("X-Webhook-Event: {event}\r\nX-Fixture-Id: {delivery_id}\r\n");
            let request = signed_post_at(
                "/webhook/open",
                "route-secret",
                TEST_NOW + 1 + idx as i64,
                body,
                &headers,
            );
            let reply = request_reply(&adapter, &request).await;
            assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")), "{reply}");
            assert_eq!(
                reply.split_once("\r\n\r\n").expect("HTTP response body").1,
                response_body
            );
        }
        // Replaying the exact same signed V2 request (same timestamp & body) returns 404.
        let replay = signed_post_at(
            "/webhook/open",
            "route-secret",
            TEST_NOW + 2,
            body,
            "X-Webhook-Event: CREATED\r\nX-Fixture-Id: event-1\r\n",
        );
        let replay_reply = request_reply(&adapter, &replay).await;
        assert!(replay_reply.starts_with("HTTP/1.1 404 "), "{replay_reply}");

        let payload = received.try_recv().expect("accepted event");
        assert_eq!(payload.chat_id, "41");
        assert_eq!(payload.user_id.as_deref(), Some("reviewer"));
        assert_eq!(payload.text, "received CREATED for fixtures");
        assert_eq!(
            payload.metadata,
            serde_json::from_str::<serde_json::Value>(body).expect("fixture metadata")
        );
        assert!(matches!(
            received.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    fn poll(headers: &str) -> String {
        format!("GET /webhook/outbound HTTP/1.1\r\n{headers}\r\n")
    }

    #[tokio::test]
    async fn route_with_no_limit_uses_the_event_from_the_body() {
        let signing_key = "route-fixture";
        let mut config = config_with_route_secret("127.0.0.1", signing_key);
        let route = config.routes.get_mut("open").unwrap();
        route.event_types = vec!["checked_in".into()];
        route.prompt = Some("{event_type} on {route_name}".into());
        route.rate_limit = Some(0);
        let (_dir, adapter) = make_adapter(config);
        let (sender, mut received) = tokio::sync::mpsc::channel(1);
        adapter.set_inbound_sender(sender).await;

        let body = r#"{"type":"checked_in","chat_id":null,"user_id":true}"#;
        let request = signed_post("/webhooks/open", signing_key, body, "");
        let reply = request_reply(&adapter, &request).await;
        assert!(reply.starts_with("HTTP/1.1 202 "), "{reply}");
        assert!(reply.ends_with(r#"{"status":"accepted"}"#), "{reply}");
        let payload = received.try_recv().expect("accepted event");
        assert_eq!(payload.chat_id, "open");
        assert_eq!(payload.user_id.as_deref(), Some("true"));
        assert_eq!(payload.text, "checked_in on open");
        assert!(adapter.rate_windows.read().await.is_empty());
    }

    /// Polling the outbound queue drains it, so it needs the global secret on every bind.
    #[tokio::test]
    async fn outbound_poll_needs_the_global_secret() {
        for host in ["0.0.0.0", "127.0.0.1"] {
            let config = config_with_route_secret(host, "route-secret");
            let (_dir, adapter) = make_adapter(config);
            adapter.send_message("chat-1", "reply", None).await.unwrap();
            for headers in [
                String::new(),
                format!("X-Webhook-Timestamp: {TEST_NOW}\r\nX-Webhook-Signature-V2: 00\r\n"),
                format!("X-Webhook-Signature: {}\r\n", sign("global-secret", b"")),
                format!(
                    "X-Webhook-Timestamp: {TEST_NOW}\r\nX-Webhook-Signature-V2: {}\r\n",
                    sign_v2("route-secret", TEST_NOW, b"")
                ),
            ] {
                let reply = request_reply(&adapter, &poll(&headers)).await;
                assert!(
                    reply.starts_with("HTTP/1.1 404"),
                    "{host} {headers}: {reply}"
                );
                assert_eq!(adapter.outbound_queue.read().await.len(), 1);
            }

            let signed = format!(
                "X-Webhook-Timestamp: {TEST_NOW}\r\nX-Webhook-Signature-V2: {}\r\n",
                sign_v2("global-secret", TEST_NOW, b"")
            );
            let reply = request_reply(&adapter, &poll(&signed)).await;
            assert!(reply.starts_with("HTTP/1.1 200"), "{host}: {reply}");
            assert!(reply.contains(r#""text":"reply""#), "{host}: {reply}");
            assert!(adapter.drain_outbound().await.is_empty(), "{host}");
        }
    }

    #[tokio::test]
    async fn outbound_poll_supports_repeated_polls_when_inbound_scheme_is_non_timestamped() {
        let mut config = config_with_route_secret("127.0.0.1", "route-secret");
        config.signature_scheme = WebhookSignatureScheme::Github;
        let (_dir, adapter) = make_adapter(config);
        adapter.send_message("chat-1", "m1", None).await.unwrap();

        // Properly formatted inbound GitHub signature header is rejected on the Hermes-owned outbound endpoint.
        let github_poll = format!(
            "X-Hub-Signature-256: sha256={}\r\n",
            sign("global-secret", b"")
        );
        assert!(request_reply(&adapter, &poll(&github_poll))
            .await
            .starts_with("HTTP/1.1 404"));

        let poll1 = format!(
            "X-Webhook-Timestamp: {TEST_NOW}\r\nX-Webhook-Signature-V2: {}\r\n",
            sign_v2("global-secret", TEST_NOW, b"")
        );
        let reply1 = request_reply(&adapter, &poll(&poll1)).await;
        assert!(reply1.starts_with("HTTP/1.1 200"), "{reply1}");
        assert!(reply1.contains(r#""text":"m1""#), "{reply1}");

        // Replaying poll1 is still rejected.
        assert!(request_reply(&adapter, &poll(&poll1))
            .await
            .starts_with("HTTP/1.1 404"));

        // A second poll with a fresh timestamp succeeds.
        adapter.send_message("chat-1", "m2", None).await.unwrap();
        let next_ts = TEST_NOW + 1;
        let poll2 = format!(
            "X-Webhook-Timestamp: {next_ts}\r\nX-Webhook-Signature-V2: {}\r\n",
            sign_v2("global-secret", next_ts, b"")
        );
        let reply2 = request_reply(&adapter, &poll(&poll2)).await;
        assert!(reply2.starts_with("HTTP/1.1 200"), "{reply2}");
        assert!(reply2.contains(r#""text":"m2""#), "{reply2}");
    }

    #[tokio::test]
    async fn signed_delivery_routes_queue_only_events_with_a_resolved_chat() {
        let cases = [
            (
                "configured",
                serde_json::json!("chat-{payload.user}"),
                Some("unused-fallback"),
                Some("chat-a"),
            ),
            ("numeric", serde_json::json!(12), None, Some("12")),
            ("boolean", serde_json::json!(true), None, Some("true")),
            (
                "fallback",
                serde_json::Value::Null,
                Some("fallback-{payload.user}"),
                Some("fallback-a"),
            ),
            ("missing", serde_json::json!("  "), None, None),
        ];
        let mut config = config_with_route_secret("127.0.0.1", "route-secret");
        let mut route = config.routes.remove("open").unwrap();
        route.prompt = Some("{payload.user} matched {payload.other}".into());
        route.deliver = Some("fixture-platform".into());
        route.deliver_only = true;
        for (name, extra, fallback, _) in &cases {
            route.chat_id = fallback.map(str::to_string);
            route.deliver_extra.insert("chat_id".into(), extra.clone());
            config.routes.insert((*name).into(), route.clone());
        }
        let (_dir, adapter) = make_adapter(config);
        let (sender, mut received) = tokio::sync::mpsc::channel(4);
        adapter.set_inbound_sender(sender).await;

        let body = r#"{"payload":{"user":"a","other":"b"}}"#;
        for (name, _, _, expected_chat) in cases {
            let request = signed_post(&format!("/webhook/{name}"), "route-secret", body, "");
            let reply = request_reply(&adapter, &request).await;
            let (status, answer) = reply.split_once("\r\n\r\n").unwrap();
            let outbound = adapter.drain_outbound().await;
            if let Some(chat) = expected_chat {
                assert!(status.starts_with("HTTP/1.1 200 "), "{reply}");
                assert_eq!(answer, r#"{"status":"delivered"}"#);
                assert_eq!(outbound.len(), 1);
                assert_eq!(outbound[0].platform.as_deref(), Some("fixture-platform"));
                assert_eq!(outbound[0].chat_id, chat);
                assert_eq!(outbound[0].text, "a matched b");
            } else {
                assert!(status.starts_with("HTTP/1.1 502 "), "{reply}");
                assert_eq!(answer, r#"{"error":"missing delivery chat_id"}"#);
                assert!(outbound.is_empty());
            }
        }
        assert!(matches!(
            received.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    #[test]
    fn image_marker_message_with_caption() {
        let marker = image_marker_message("https://cdn.example.com/a.png", Some("Diagram"));
        assert_eq!(
            marker,
            "[image] https://cdn.example.com/a.png | caption=Diagram"
        );
    }

    #[tokio::test]
    async fn adapter_queues_edited_text_files_and_images_in_order() {
        let config = config_with_route_secret("127.0.0.1", "route-fixture");
        let (_dir, adapter) = make_adapter(config);
        adapter
            .edit_message("workshop", "first-message", "Schedule updated")
            .await
            .unwrap();
        adapter
            .send_file("workshop", "schedule.txt", Some("Final"))
            .await
            .unwrap();
        adapter
            .send_file("workshop", "rooms.txt", None)
            .await
            .unwrap();
        adapter
            .send_image_url("workshop", "https://example.com/rooms.png", Some("Map"))
            .await
            .unwrap();

        let messages = adapter.drain_outbound().await;
        let queued: Vec<_> = messages
            .iter()
            .map(|message| {
                (
                    message.platform.as_deref(),
                    message.chat_id.as_str(),
                    message.text.as_str(),
                )
            })
            .collect();
        assert_eq!(
            queued,
            [
                (None, "workshop", "Schedule updated"),
                (None, "workshop", "[file:schedule.txt] Final"),
                (None, "workshop", "[file:rooms.txt]"),
                (
                    None,
                    "workshop",
                    "[image] https://example.com/rooms.png | caption=Map"
                ),
            ]
        );
    }

    #[test]
    fn image_marker_message_without_caption() {
        let marker = image_marker_message("https://cdn.example.com/a.png", Some("   "));
        assert_eq!(marker, "[image] https://cdn.example.com/a.png");
    }

    #[tokio::test]
    async fn strict_framing_single_clock_and_zero_side_effects_on_rejection() {
        use std::sync::atomic::{AtomicI64, Ordering};

        let config = config_with_route_secret("127.0.0.1", "route-secret");
        let ticks = Arc::new(AtomicI64::new(TEST_NOW));
        let ticks_ref = Arc::clone(&ticks);
        // Clock advances by 500s on every call; if admission sampled twice, verify & store would desync.
        let (_dir, adapter) = make_adapter(config);
        let adapter = adapter.with_clock(Arc::new(move || {
            Some(ticks_ref.fetch_add(500, Ordering::SeqCst))
        }));
        let (sender, mut received) = tokio::sync::mpsc::channel(4);
        adapter.set_inbound_sender(sender).await;

        let bad_requests = [
            "POST /webhook HTTP/1.1\r\nHost: localhost",
            "POST /webhook HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            "POST /webhook HTTP/1.1\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
            "POST /webhook HTTP/1.1\r\nContent-Length: 10\r\n\r\n{}",
            "POST /webhook HTTP/1.1\r\nHost: localhost\r\n\r\n{}",
        ];
        for req in bad_requests {
            let reply = request_reply(&adapter, req).await;
            assert!(reply.starts_with("HTTP/1.1 400 "), "{req:?} -> {reply}");
        }
        assert!(matches!(
            received.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));

        // Valid request consumes exactly 1 clock tick (TEST_NOW -> TEST_NOW + 500).
        let body = r#"{"chat_id":"c1","text":"hi"}"#;
        let req = signed_post_at("/webhook", "global-secret", TEST_NOW, body, "");
        let reply = request_reply(&adapter, &req).await;
        assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
        assert_eq!(ticks.load(Ordering::SeqCst), TEST_NOW + 500);
        assert_eq!(received.try_recv().unwrap().text, "hi");

        // Adapter with missing replay store fails closed with 404 and zero side effects.
        let no_store_cfg = config_with_route_secret("127.0.0.1", "route-secret");
        let no_store = WebhookAdapter::new(no_store_cfg).with_clock(test_clock());
        let (s2, mut r2) = tokio::sync::mpsc::channel(2);
        no_store.set_inbound_sender(s2).await;
        let r = request_reply(&no_store, &req).await;
        assert!(r.starts_with("HTTP/1.1 404 "), "{r}");
        assert!(matches!(
            r2.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));

        // Duplicate metadata headers on a route return 400 rather than silently falling back.
        let dup_ev = signed_post_at(
            "/webhook/open",
            "route-secret",
            TEST_NOW + 1,
            r#"{"event":"created"}"#,
            "X-Webhook-Event: a\r\nX-Webhook-Event: b\r\n",
        );
        let (_dir, adapter) = make_adapter(config_with_route_secret("127.0.0.1", "route-secret"));
        let dup_ev_reply = request_reply(&adapter, &dup_ev).await;
        assert!(dup_ev_reply.starts_with("HTTP/1.1 400 "), "{dup_ev_reply}");

        let dup_del = signed_post_at(
            "/webhook/open",
            "route-secret",
            TEST_NOW + 2,
            r#"{"event":"created"}"#,
            "X-Webhook-Delivery: d1\r\nX-Webhook-Delivery: d2\r\n",
        );
        let (_dir, adapter) = make_adapter(config_with_route_secret("127.0.0.1", "route-secret"));
        let dup_del_reply = request_reply(&adapter, &dup_del).await;
        assert!(
            dup_del_reply.starts_with("HTTP/1.1 400 "),
            "{dup_del_reply}"
        );
    }

    #[tokio::test]
    async fn fragmented_tcp_request_head_is_accumulated_and_admitted() {
        use tokio::io::AsyncReadExt;

        let (_dir, adapter) = make_adapter(config_with_route_secret("127.0.0.1", "route-secret"));
        let (sender, mut received) = tokio::sync::mpsc::channel(2);
        adapter.set_inbound_sender(sender).await;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (server, peer) = listener.accept().await.unwrap();

        let body = r#"{"chat_id":"frag","text":"split-head"}"#;
        let full = signed_post_at("/webhook", "global-secret", TEST_NOW, body, "");
        let split = full.find("X-Webhook-Signature-V2").unwrap();
        let part1 = full[..split].to_string();
        let part2 = full[split..].to_string();

        let server_task = tokio::spawn(handle_webhook_request(
            server,
            peer,
            adapter.config.clone(),
            adapter.outbound_queue.clone(),
            adapter.inbound_tx.clone(),
            adapter.seen_deliveries.clone(),
            adapter.rate_windows.clone(),
            adapter.replay_store.clone(),
            adapter.clock.clone(),
        ));

        client.write_all(part1.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        client.write_all(part2.as_bytes()).await.unwrap();
        client.shutdown().await.unwrap();

        server_task.await.unwrap().unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
        assert_eq!(received.try_recv().unwrap().text, "split-head");
    }

    #[tokio::test]
    async fn webhook_accessors_bind_error_delivery_id_and_reason_phrases() {
        let (_dir, adapter) = make_adapter(config_with_route_secret("127.0.0.1", "route-secret"));
        assert_eq!(adapter.config().host, "127.0.0.1");
        assert_eq!(PlatformAdapter::platform_name(&adapter), "webhook");

        // spawn_listener bind failure branch
        let task = adapter
            .spawn_listener(|_| async { Err(std::io::Error::other("simulated bind failure")) })
            .await
            .expect("spawn_listener");
        task.await.expect("bind error task exits cleanly");

        // handle_simple_payload with inbound_tx == None
        let body = r#"{"chat_id":"c1","text":"no-sender"}"#;
        let req = signed_post_at("/webhook", "global-secret", TEST_NOW, body, "");
        let reply = request_reply(&adapter, &req).await;
        assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");

        // delivery_id with custom idempotency_header
        let (_, _, headers) =
            ParsedHeaders::parse_strict(b"POST / HTTP/1.1\r\nX-Custom-Id: custom-99")
                .expect("headers");
        let route = WebhookRouteConfig {
            idempotency_header: Some("X-Custom-Id".into()),
            ..Default::default()
        };
        assert_eq!(delivery_id(&headers, &route).as_deref(), Some("custom-99"));

        let (_, _, blank_headers) =
            ParsedHeaders::parse_strict(b"POST / HTTP/1.1\r\nX-Custom-Id:   ")
                .expect("blank headers");
        assert_eq!(delivery_id(&blank_headers, &route), None);

        // reason_phrase 403 and fallback arm
        assert_eq!(reason_phrase(403), "Forbidden");
        assert_eq!(reason_phrase(418), "OK");

        // first_bind_addr empty slice + webhook connection/accept error loggers
        assert!(first_bind_addr("empty.test", &[]).is_err());
        let peer: SocketAddr = "127.0.0.1:9999".parse().unwrap();
        log_webhook_connection_result(peer, Err(std::io::Error::other("conn boom").into()));
        log_webhook_accept_error(&std::io::Error::other("accept boom"));
    }
}
