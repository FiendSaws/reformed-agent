//! Gateway handshake (`client.hello`), UI locale catalogue (`i18n.catalog`),
//! and `model_catalog.changed` wire notifications.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};
use tokio::time::Instant;

use super::{
    ready, registered_method_names, Chat, Conn, Handler, Outbox, Outgoing, RpcError, INVALID_PARAMS,
};
use crate::CANONICAL_PROTOCOL;

const LEGACY_PROTOCOL: &str = "legacy";
const MAX_CLIENT_NAME_LEN: usize = 128;
const MAX_CLIENT_VERSION_LEN: usize = 64;
const MAX_CAPABILITIES: usize = 64;
const MAX_CAPABILITY_LEN: usize = 64;
const MAX_LOCALE_LEN: usize = 32;
const MAX_NAMESPACE_LEN: usize = 32;

const SUPPORTED_CAPABILITIES: &[&str] = &[
    "canonical_session_authority",
    "client_hello",
    "i18n_catalog",
    "model_catalog_notifications",
];

const AVAILABLE_LOCALES: &[&str] = &["en"];

const EN_CATALOG: &[(&str, &str)] = &[
    ("common.cancel", "Cancel"),
    ("common.close", "Close"),
    ("common.retry", "Retry"),
    ("common.save", "Save"),
    ("desktop.about.gateway_version", "Gateway version"),
    ("desktop.about.title", "About Reformed"),
    ("desktop.errors.disconnected", "Disconnected from gateway."),
    (
        "desktop.errors.saved_chat_too_large",
        "This saved chat is too large to open in one frame.",
    ),
    ("desktop.models.catalog_updated", "Model catalogue updated."),
    ("desktop.models.select", "Select model"),
    ("desktop.status.connected", "Connected"),
    ("desktop.status.reconnecting", "Reconnecting"),
];

pub(super) const METHODS: &[(&str, Handler)] = &[
    ("client.hello", |r| {
        ready(client_hello(&r.chat, &r.conn, &r.params))
    }),
    ("i18n.catalog", |r| ready(i18n_catalog(&r.params))),
];

/// Connections subscribed to gateway-level `model_catalog.changed` events.
#[derive(Default)]
pub(super) struct CatalogWatchers {
    revision: AtomicU64,
    subscribers: Mutex<Vec<(u64, Outbox)>>,
}

impl CatalogWatchers {
    pub(super) fn subscribe(&self, conn: &Conn) {
        let mut subs = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !subs.iter().any(|(id, _)| *id == conn.id) {
            subs.push((conn.id, conn.outbox.clone()));
        }
    }

    pub(super) fn detach(&self, conn_id: u64) {
        let mut subs = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subs.retain(|(id, _)| *id != conn_id);
    }

    pub(super) fn notify(
        &self,
        replay_epoch: &str,
        reason: &str,
        slug: Option<&str>,
        updated: Option<usize>,
    ) {
        let revision = self.revision.fetch_add(1, Ordering::AcqRel) + 1;
        let mut payload = Map::new();
        payload.insert("reason".into(), json!(reason));
        if let Some(slug) = slug {
            payload.insert("slug".into(), json!(slug));
        }
        if let Some(updated) = updated {
            payload.insert("updated".into(), json!(updated));
        }
        let params = json!({
            "type": "model_catalog.changed",
            "revision": revision,
            "replay_epoch": replay_epoch,
            "payload": Value::Object(payload),
        });
        let frame: Arc<str> =
            format!(r#"{{"jsonrpc":"2.0","method":"event","params":{params}}}"#).into();
        let queued = Instant::now();
        let mut subs = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subs.retain(|(_, outbox)| {
            outbox
                .send(Outgoing::shared(Arc::clone(&frame), queued, None))
                .is_ok()
        });
    }
}

fn optional_trimmed_str(
    params: &Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<Option<String>, RpcError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.len() > max_len {
                return Err((
                    INVALID_PARAMS,
                    format!("{key} must be at most {max_len} bytes"),
                ));
            }
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(_) => Err((INVALID_PARAMS, format!("{key} must be a string"))),
    }
}

fn parse_capabilities(params: &Map<String, Value>) -> Result<Vec<String>, RpcError> {
    let Some(value) = params.get("capabilities") else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let Some(items) = value.as_array() else {
        return Err((INVALID_PARAMS, "capabilities must be an array".into()));
    };
    if items.len() > MAX_CAPABILITIES {
        return Err((
            INVALID_PARAMS,
            format!("capabilities must contain at most {MAX_CAPABILITIES} items"),
        ));
    }
    let mut negotiated = Vec::new();
    for item in items {
        let Some(raw) = item.as_str() else {
            return Err((
                INVALID_PARAMS,
                "capabilities entries must be strings".into(),
            ));
        };
        let cap = raw.trim();
        if cap.len() > MAX_CAPABILITY_LEN {
            return Err((
                INVALID_PARAMS,
                format!("capability entry must be at most {MAX_CAPABILITY_LEN} bytes"),
            ));
        }
        if SUPPORTED_CAPABILITIES.contains(&cap) && !negotiated.iter().any(|c| c == cap) {
            negotiated.push(cap.to_string());
        }
    }
    negotiated.sort_unstable();
    Ok(negotiated)
}

fn parse_resumed(params: &Map<String, Value>) -> Result<bool, RpcError> {
    match params.get("resumed") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err((INVALID_PARAMS, "resumed must be a boolean".into())),
    }
}

fn client_hello(chat: &Chat, conn: &Conn, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let client_name = optional_trimmed_str(params, "client_name", MAX_CLIENT_NAME_LEN)?;
    let client_version = optional_trimmed_str(params, "client_version", MAX_CLIENT_VERSION_LEN)?;
    let requested_protocol =
        optional_trimmed_str(params, "protocol_version", MAX_CLIENT_VERSION_LEN)?;
    let resumed = parse_resumed(params)?;
    let client_capabilities = parse_capabilities(params)?;

    chat.catalog_watchers.subscribe(conn);

    let active_protocol = if conn.canonical {
        CANONICAL_PROTOCOL
    } else {
        LEGACY_PROTOCOL
    };
    let (negotiated_protocol, protocol_supported) = match requested_protocol.as_deref() {
        None => (active_protocol, true),
        Some(req) if req == CANONICAL_PROTOCOL || req == LEGACY_PROTOCOL => (req, true),
        Some(_) => (active_protocol, false),
    };

    Ok(json!({
        "protocol": active_protocol,
        "canonical": conn.canonical,
        "negotiated_protocol": negotiated_protocol,
        "protocol_supported": protocol_supported,
        "resumed": resumed,
        "gateway_version": hermes_core::version::PACKAGE_VERSION,
        "gateway_version_label": hermes_core::version::version_label(),
        "gateway_git_sha": hermes_core::version::build_git_sha(),
        "replay_epoch": chat.replay_epoch(),
        "capabilities": SUPPORTED_CAPABILITIES,
        "methods": registered_method_names(conn.canonical),
        "client": {
            "name": client_name,
            "version": client_version,
            "capabilities": client_capabilities,
        },
    }))
}

fn parse_locale_tag(params: &Map<String, Value>) -> Result<String, RpcError> {
    match params.get("locale") {
        None | Some(Value::Null) => Ok("en".to_string()),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.len() > MAX_LOCALE_LEN {
                return Err((
                    INVALID_PARAMS,
                    format!("locale must be 1..={MAX_LOCALE_LEN} bytes"),
                ));
            }
            if !trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Err((INVALID_PARAMS, "locale contains invalid characters".into()));
            }
            Ok(trimmed.replace('_', "-").to_ascii_lowercase())
        }
        Some(_) => Err((INVALID_PARAMS, "locale must be a string".into())),
    }
}

fn i18n_catalog(params: &Map<String, Value>) -> Result<Value, RpcError> {
    let requested = parse_locale_tag(params)?;
    let namespace = optional_trimmed_str(params, "namespace", MAX_NAMESPACE_LEN)?;
    let base = requested.split('-').next().unwrap_or("en");
    let fallback = base != "en";
    let prefix = namespace.as_deref().map(|ns| format!("{ns}."));
    let mut strings = Map::new();
    for &(key, value) in EN_CATALOG {
        if prefix
            .as_deref()
            .is_none_or(|wanted| key.starts_with(wanted))
        {
            strings.insert(key.to_string(), json!(value));
        }
    }
    Ok(json!({
        "locale": "en",
        "requested_locale": requested,
        "fallback": fallback,
        "available_locales": AVAILABLE_LOCALES,
        "strings": Value::Object(strings),
    }))
}
