//! Sealed, atomic persistence for named HTTP MCP server configurations.
//!
//! Stores server definitions in `mcp-servers.json` with owner-only file
//! permissions (`0o600` on Unix, owner-only DACL on Windows), symlink refusal,
//! bounded reads, strict server-name and HTTPS/loopback URL validation, and
//! secret redaction on display/debug/summary surfaces.

use std::collections::BTreeMap;
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use hermes_config::{atomic_write_owner_only, read_regular_file_no_follow, ConfigError};
use reqwest::header::{HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};

use crate::http_security::validate_configured_http_url;
use crate::McpError;

/// Default filename used by [`HttpMcpServerStore::in_dir`].
pub const DEFAULT_STORE_FILENAME: &str = "mcp-servers.json";
/// Current schema version written to disk.
pub const STORE_SCHEMA_VERSION: u32 = 1;
/// Maximum accepted store file size in bytes (1 MiB).
pub const MAX_STORE_BYTES: u64 = 1_048_576;
/// Maximum length of a server slug name in ASCII bytes.
pub const MAX_SERVER_NAME_LEN: usize = 64;
/// Maximum number of custom headers allowed per server entry.
pub const MAX_HEADERS_PER_SERVER: usize = 32;
/// Maximum length of a custom header name in bytes.
pub const MAX_HEADER_NAME_LEN: usize = 128;
/// Maximum length of a custom header value or bearer token in bytes.
pub const MAX_HEADER_VALUE_LEN: usize = 4_096;
/// Maximum number of named HTTP MCP servers stored in one file.
pub const MAX_SERVERS: usize = 256;
/// Placeholder shown in redacted debug and display output.
pub const REDACTED_VALUE: &str = "[REDACTED]";

fn default_enabled() -> bool {
    true
}

/// Persisted configuration for one named HTTP MCP server.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedHttpMcpServer {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl NamedHttpMcpServer {
    /// Returns a secret-free summary suitable for listings and logs.
    pub fn summary(&self) -> NamedHttpMcpServerSummary {
        NamedHttpMcpServerSummary {
            name: self.name.clone(),
            url: self.url.clone(),
            enabled: self.enabled,
            header_names: self.headers.keys().cloned().collect(),
            has_bearer_token: self.bearer_token.is_some(),
        }
    }
}

impl fmt::Debug for NamedHttpMcpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: BTreeMap<&str, &str> = self
            .headers
            .keys()
            .map(|k| (k.as_str(), REDACTED_VALUE))
            .collect();
        let redacted_token = self.bearer_token.as_ref().map(|_| REDACTED_VALUE);
        f.debug_struct("NamedHttpMcpServer")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("headers", &redacted_headers)
            .field("bearer_token", &redacted_token)
            .field("enabled", &self.enabled)
            .finish()
    }
}

impl fmt::Display for NamedHttpMcpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.summary())
    }
}

/// Secret-free view of a [`NamedHttpMcpServer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedHttpMcpServerSummary {
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub header_names: Vec<String>,
    pub has_bearer_token: bool,
}

impl fmt::Display for NamedHttpMcpServerSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let token_state = if self.has_bearer_token {
            REDACTED_VALUE
        } else {
            "none"
        };
        write!(
            f,
            "{} ({}, enabled={}, headers={}, bearer={})",
            self.name,
            self.url,
            self.enabled,
            self.header_names.len(),
            token_state
        )
    }
}

#[derive(Serialize, Deserialize)]
struct StoredServersFile {
    version: u32,
    servers: BTreeMap<String, NamedHttpMcpServer>,
}

/// File-backed CRUD store for named HTTP MCP servers.
#[derive(Debug, Clone)]
pub struct HttpMcpServerStore {
    path: PathBuf,
}

impl HttpMcpServerStore {
    /// Opens a store backed by an explicit file path.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Opens a store backed by `dir/mcp-servers.json`.
    pub fn in_dir(dir: impl AsRef<Path>) -> Self {
        Self::new(dir.as_ref().join(DEFAULT_STORE_FILENAME))
    }

    /// Returns the backing file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Lists all configured servers in deterministic sorted name order.
    pub fn list(&self) -> Result<Vec<NamedHttpMcpServer>, McpError> {
        Ok(self.load_map()?.into_values().collect())
    }

    /// Lists secret-free summaries in deterministic sorted name order.
    pub fn list_summaries(&self) -> Result<Vec<NamedHttpMcpServerSummary>, McpError> {
        Ok(self
            .load_map()?
            .into_values()
            .map(|entry| entry.summary())
            .collect())
    }

    /// Returns the server with the given validated name, if present.
    pub fn get(&self, name: &str) -> Result<Option<NamedHttpMcpServer>, McpError> {
        validate_server_name(name)?;
        Ok(self.load_map()?.remove(name))
    }

    /// Validates and atomically inserts or replaces a named server entry.
    pub fn upsert(
        &self,
        server: NamedHttpMcpServer,
    ) -> Result<NamedHttpMcpServerSummary, McpError> {
        validate_server_entry(&server)?;
        let mut servers = self.load_map()?;
        if !servers.contains_key(&server.name) && servers.len() >= MAX_SERVERS {
            return Err(McpError::Config(format!(
                "MCP HTTP server store limit ({MAX_SERVERS}) reached"
            )));
        }
        let summary = server.summary();
        servers.insert(server.name.clone(), server);
        self.save_map(&servers)?;
        Ok(summary)
    }

    /// Validates `name` and atomically removes it if present, returning whether
    /// an entry was deleted.
    pub fn remove(&self, name: &str) -> Result<bool, McpError> {
        validate_server_name(name)?;
        let mut servers = self.load_map()?;
        if servers.remove(name).is_none() {
            return Ok(false);
        }
        self.save_map(&servers)?;
        Ok(true)
    }

    fn load_map(&self) -> Result<BTreeMap<String, NamedHttpMcpServer>, McpError> {
        let meta = match std::fs::symlink_metadata(&self.path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(err) => return Err(McpError::Io(err.to_string())),
        };
        if !meta.is_file() {
            return Err(McpError::Config(
                "MCP HTTP server store path must be a regular file".into(),
            ));
        }
        if meta.len() > MAX_STORE_BYTES {
            return Err(McpError::Config(format!(
                "MCP HTTP server store exceeds {MAX_STORE_BYTES} bytes"
            )));
        }
        let read = read_regular_file_no_follow(&self.path).map_err(map_config_err)?;
        let parsed: StoredServersFile = serde_json::from_str(&read.content)?;
        if parsed.version != STORE_SCHEMA_VERSION {
            return Err(McpError::Config(format!(
                "Unsupported MCP HTTP server store version: {}",
                parsed.version
            )));
        }
        if parsed.servers.len() > MAX_SERVERS {
            return Err(McpError::Config(format!(
                "MCP HTTP server store exceeds {MAX_SERVERS} entries"
            )));
        }
        for (key, entry) in &parsed.servers {
            if key != &entry.name {
                return Err(McpError::Config(
                    "MCP HTTP server store key does not match entry name".into(),
                ));
            }
            validate_server_entry(entry)?;
        }
        Ok(parsed.servers)
    }

    fn save_map(&self, servers: &BTreeMap<String, NamedHttpMcpServer>) -> Result<(), McpError> {
        let payload = StoredServersFile {
            version: STORE_SCHEMA_VERSION,
            servers: servers.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&payload)?;
        atomic_write_owner_only(&self.path, &bytes).map_err(map_config_err)
    }
}

fn map_config_err(err: ConfigError) -> McpError {
    McpError::Config(err.to_string())
}

/// Validates a server slug name: 1..=64 ASCII bytes, starting with an
/// alphanumeric byte, containing only ASCII alphanumerics, `-`, and `_`.
pub fn validate_server_name(name: &str) -> Result<(), McpError> {
    if name.is_empty() || name.len() > MAX_SERVER_NAME_LEN {
        return Err(McpError::Config(format!(
            "MCP server name must be 1..={MAX_SERVER_NAME_LEN} bytes"
        )));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(McpError::Config(
            "MCP server name must start with an ASCII alphanumeric and contain only ASCII letters, digits, '-' or '_'".into(),
        ));
    }
    Ok(())
}

/// Validates all fields of a [`NamedHttpMcpServer`].
pub fn validate_server_entry(server: &NamedHttpMcpServer) -> Result<(), McpError> {
    validate_server_name(&server.name)?;
    validate_configured_http_url(&server.url, "MCP HTTP server")?;
    validate_headers(&server.headers)?;
    if let Some(token) = &server.bearer_token {
        validate_bearer_token(token)?;
    }
    Ok(())
}

fn validate_headers(headers: &BTreeMap<String, String>) -> Result<(), McpError> {
    if headers.len() > MAX_HEADERS_PER_SERVER {
        return Err(McpError::Config(format!(
            "MCP server exceeds {MAX_HEADERS_PER_SERVER} headers"
        )));
    }
    for (name, value) in headers {
        if name.len() > MAX_HEADER_NAME_LEN || HeaderName::from_bytes(name.as_bytes()).is_err() {
            return Err(McpError::Config("Invalid MCP server header name".into()));
        }
        if value.len() > MAX_HEADER_VALUE_LEN || HeaderValue::from_str(value).is_err() {
            return Err(McpError::Config("Invalid MCP server header value".into()));
        }
    }
    Ok(())
}

fn validate_bearer_token(token: &str) -> Result<(), McpError> {
    if token.is_empty()
        || token.len() > MAX_HEADER_VALUE_LEN
        || token
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(McpError::Config(
            "MCP server bearer token must be non-empty without control characters or whitespace"
                .into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "http_store_tests.rs"]
mod tests;
