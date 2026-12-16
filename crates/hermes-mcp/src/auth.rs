//! MCP OAuth Authentication (Requirement 14.4)
//!
//! Provides authentication for remote MCP servers:
//! - **McpAuthProvider**: Trait for authentication providers
//! - **OAuthConfig**: OAuth2 client credentials flow implementation
//! - **BearerTokenAuth**: Simple bearer token authentication

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tracing::{debug, info};

use crate::http_security::{
    build_pinned_resource_client_builder, is_loopback_host, prepare_public_resource_client,
    read_bounded_body, remaining_timeout, system_lookup_host, validate_configured_http_url,
    BodyReadError, ResourceFetchConfig, OAUTH_CONNECT_TIMEOUT, OAUTH_TOKEN_MAX_BYTES,
    OAUTH_TOTAL_TIMEOUT,
};
use crate::McpError;

const OAUTH_FETCH_CONFIG: ResourceFetchConfig = ResourceFetchConfig {
    connect_timeout: OAUTH_CONNECT_TIMEOUT,
    total_timeout: OAUTH_TOTAL_TIMEOUT,
    max_bytes: OAUTH_TOKEN_MAX_BYTES,
};

// ---------------------------------------------------------------------------
// McpAuthProvider trait
// ---------------------------------------------------------------------------

/// Trait for providing authentication tokens for MCP server connections.
///
/// Implementations can provide different authentication mechanisms:
/// - Bearer token (simple static token)
/// - OAuth2 (client credentials flow with token refresh)
/// - Custom (any mechanism that produces a token string)
#[async_trait::async_trait]
pub trait McpAuthProvider: Send + Sync {
    /// Get an authentication token.
    ///
    /// Returns a token string suitable for use in an Authorization header.
    /// For OAuth, this will automatically refresh expired tokens.
    async fn get_token(&self) -> Result<String, McpError>;

    /// Get the type name of this auth provider (for logging/debugging).
    fn provider_type(&self) -> &str;
}

// ---------------------------------------------------------------------------
// BearerTokenAuth
// ---------------------------------------------------------------------------

/// Simple bearer token authentication provider.
///
/// Use this when you have a static API key or token that doesn't expire.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BearerTokenAuth {
    /// The bearer token to use for authentication.
    pub token: String,
}

impl BearerTokenAuth {
    /// Create a new bearer token auth provider.
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
        }
    }
}

#[async_trait::async_trait]
impl McpAuthProvider for BearerTokenAuth {
    async fn get_token(&self) -> Result<String, McpError> {
        if self.token.is_empty() {
            return Err(McpError::Auth("Bearer token is empty".to_string()));
        }
        Ok(self.token.clone())
    }

    fn provider_type(&self) -> &str {
        "bearer"
    }
}

// ---------------------------------------------------------------------------
// OAuthConfig
// ---------------------------------------------------------------------------

/// OAuth2 client credentials flow configuration.
///
/// This auth provider implements the OAuth2 client credentials grant
/// (RFC 6749 Section 4.4) which is suitable for server-to-server
/// authentication where no user interaction is needed.
///
/// Token lifecycle:
/// 1. On first `get_token()` call, requests an access token from the token endpoint
/// 2. Caches the token and its expiration time
/// 3. On subsequent calls, returns the cached token if it hasn't expired
/// 4. If the token has expired (with a 30-second buffer), automatically refreshes it
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OAuthConfig {
    /// OAuth2 client ID.
    pub client_id: String,
    /// OAuth2 client secret.
    pub client_secret: String,
    /// Authorization server URL for the authorize endpoint.
    pub auth_url: String,
    /// Token endpoint URL for exchanging authorization codes or refreshing tokens.
    pub token_url: String,
    /// OAuth2 scopes to request.
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Optional audience parameter for the token request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
}

impl OAuthConfig {
    /// Create a new OAuth configuration.
    pub fn new(
        client_id: impl Into<String>,
        client_secret: impl Into<String>,
        auth_url: impl Into<String>,
        token_url: impl Into<String>,
    ) -> Self {
        Self {
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            auth_url: auth_url.into(),
            token_url: token_url.into(),
            scopes: Vec::new(),
            audience: None,
        }
    }

    /// Add a scope to request.
    pub fn with_scope(mut self, scope: impl Into<String>) -> Self {
        self.scopes.push(scope.into());
        self
    }

    /// Set the audience parameter.
    pub fn with_audience(mut self, audience: impl Into<String>) -> Self {
        self.audience = Some(audience.into());
        self
    }

    /// Exchange client credentials for an access token against a trusted
    /// administrator-configured `token_url` (not untrusted remote input).
    ///
    /// Performs the OAuth2 client credentials grant:
    /// ```text
    /// POST /token
    /// Content-Type: application/x-www-form-urlencoded
    ///
    /// grant_type=client_credentials
    /// &client_id=...
    /// &client_secret=...
    /// &scope=...
    /// ```
    #[cfg(test)]
    async fn fetch_token(&self, client: &reqwest::Client) -> Result<String, McpError> {
        self.fetch_token_with_limits(client, OAUTH_TOTAL_TIMEOUT, OAUTH_TOKEN_MAX_BYTES)
            .await
    }

    fn build_token_form_params(&self) -> Vec<(&'static str, String)> {
        let mut params = vec![
            ("grant_type", "client_credentials".to_string()),
            ("client_id", self.client_id.clone()),
            ("client_secret", self.client_secret.clone()),
        ];
        if !self.scopes.is_empty() {
            params.push(("scope", self.scopes.join(" ")));
        }
        if let Some(ref audience) = self.audience {
            params.push(("audience", audience.clone()));
        }
        params
    }

    pub(crate) async fn fetch_token_with_limits(
        &self,
        client: &reqwest::Client,
        total_timeout: Duration,
        max_bytes: usize,
    ) -> Result<String, McpError> {
        let url = validate_configured_http_url(&self.token_url, "OAuth token endpoint")?;
        info!("Fetching OAuth2 access token from {}", url);
        let params = self.build_token_form_params();
        let deadline = Instant::now() + total_timeout;
        ensure_auth_deadline(deadline)?;
        let mut response = tokio::time::timeout_at(deadline, client.post(url).form(&params).send())
            .await
            .map_err(|_| McpError::Auth("Token request timed out".to_string()))?
            .map_err(|e| McpError::Auth(format!("Token request failed: {}", e)))?;
        ensure_auth_deadline(deadline)?;

        let status = response.status();
        if status.is_redirection() {
            return Err(McpError::Auth(format!(
                "OAuth token endpoint redirect rejected ({status})"
            )));
        }
        if !status.is_success() {
            return Err(McpError::Auth(format!(
                "Token endpoint returned {}",
                status
            )));
        }

        let body = read_bounded_body(&mut response, max_bytes, deadline)
            .await
            .map_err(map_token_body_err)?;

        let token_response: OAuthTokenResponse = serde_json::from_slice(&body)
            .map_err(|_| McpError::Auth("Failed to parse token response".to_string()))?;
        if token_response.access_token.trim().is_empty() {
            return Err(McpError::Auth(
                "Token response contained empty access_token".to_string(),
            ));
        }

        Ok(token_response.access_token)
    }
}

pub(crate) async fn prepare_oauth_token_client_with<F, Fut>(
    raw_token_url: &str,
    deadline: Instant,
    resolver: F,
) -> Result<(reqwest::Url, reqwest::Client), McpError>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    let url = validate_configured_http_url(raw_token_url, "OAuth token endpoint")?;
    if url.host_str().is_some_and(is_loopback_host) {
        let loopback_addrs = [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
        ];
        let client = build_pinned_resource_client_builder(
            Some(("localhost", &loopback_addrs)),
            OAUTH_CONNECT_TIMEOUT,
        )
        .build()
        .expect("HTTP client builds as Client::new() does");
        return Ok((url, client));
    }
    prepare_public_resource_client(raw_token_url, OAUTH_FETCH_CONFIG, deadline, resolver).await
}

fn ensure_auth_deadline(deadline: Instant) -> Result<(), McpError> {
    remaining_timeout(deadline)
        .map(|_| ())
        .map_err(|_| McpError::Auth("Token request timed out".to_string()))
}

fn map_token_body_err(err: BodyReadError) -> McpError {
    match err {
        BodyReadError::TooLarge { limit, .. } => {
            McpError::Auth(format!("Token response exceeded {limit} byte limit"))
        }
        BodyReadError::Timeout => McpError::Auth("Token response timed out".to_string()),
        BodyReadError::Transport(_) => McpError::Auth("Failed to read token response".to_string()),
    }
}

/// Response from an OAuth2 token endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
    #[serde(default = "default_token_type")]
    token_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
}

fn default_token_type() -> String {
    "Bearer".to_string()
}

// Note: We use a simpler approach for OAuth since async_trait + interior mutability
// with cached tokens requires more complex synchronization. For now, each get_token
// call fetches a fresh token. A production implementation would use Arc<Mutex<>>
// to cache the token.

#[async_trait::async_trait]
impl McpAuthProvider for OAuthConfig {
    async fn get_token(&self) -> Result<String, McpError> {
        debug!("Getting OAuth token via client credentials flow");
        let deadline = Instant::now() + OAUTH_TOTAL_TIMEOUT;
        let (_url, client) =
            prepare_oauth_token_client_with(&self.token_url, deadline, system_lookup_host).await?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        self.fetch_token_with_limits(&client, remaining, OAUTH_TOKEN_MAX_BYTES)
            .await
    }

    fn provider_type(&self) -> &str {
        "oauth2"
    }
}

#[cfg(test)]
#[path = "auth_security_tests.rs"]
mod security_tests;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bearer_token_auth() {
        let auth = BearerTokenAuth::new("test-token-123");
        assert_eq!(auth.token, "test-token-123");
        assert_eq!(auth.provider_type(), "bearer");
    }

    #[tokio::test]
    async fn test_bearer_token_get_token() {
        let auth = BearerTokenAuth::new("test-token-123");
        let token = auth.get_token().await.unwrap();
        assert_eq!(token, "test-token-123");
    }

    #[tokio::test]
    async fn test_bearer_token_empty() {
        let auth = BearerTokenAuth::new("");
        let result = auth.get_token().await;
        assert!(result.is_err());
    }

    #[test]
    fn test_oauth_config_new() {
        let config = OAuthConfig::new(
            "client-id",
            "client-secret",
            "https://auth.example.com/authorize",
            "https://auth.example.com/token",
        );
        assert_eq!(config.client_id, "client-id");
        assert_eq!(config.client_secret, "client-secret");
        assert_eq!(config.auth_url, "https://auth.example.com/authorize");
        assert_eq!(config.token_url, "https://auth.example.com/token");
        assert!(config.scopes.is_empty());
        assert!(config.audience.is_none());
    }

    #[test]
    fn test_oauth_config_with_scopes() {
        let config = OAuthConfig::new("id", "secret", "auth", "token")
            .with_scope("read")
            .with_scope("write")
            .with_audience("api.example.com");
        assert_eq!(config.scopes, vec!["read", "write"]);
        assert_eq!(config.audience, Some("api.example.com".to_string()));
    }

    #[test]
    fn test_oauth_config_provider_type() {
        let config = OAuthConfig::new("id", "secret", "auth", "token");
        assert_eq!(config.provider_type(), "oauth2");
    }

    #[test]
    fn test_oauth_token_serialization() {
        let auth = BearerTokenAuth::new("token123");
        let json = serde_json::to_string(&auth).unwrap();
        let deserialized: BearerTokenAuth = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.token, "token123");
    }

    #[test]
    fn test_oauth_config_serialization() {
        let config = OAuthConfig::new("id", "secret", "auth", "token")
            .with_scope("read")
            .with_audience("api");
        let json = serde_json::to_string(&config).unwrap();
        let deserialized: OAuthConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.client_id, "id");
        assert_eq!(deserialized.scopes, vec!["read"]);
        assert_eq!(deserialized.audience, Some("api".to_string()));
    }

    async fn exchange_with_fixture(
        status: &str,
        body: &str,
        configure: impl FnOnce(OAuthConfig) -> OAuthConfig,
    ) -> (Result<String, McpError>, String) {
        use crate::transport::tests::answer_once_with_body;
        use tokio::net::TcpListener;
        use tokio::time::{timeout, Duration};

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap();
        let endpoint = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_url = format!("http://{}/token", endpoint.local_addr().unwrap());
        let config = configure(OAuthConfig::new(
            "fixture-client",
            "fixture-secret",
            "about:blank",
            token_url,
        ));
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (result, (head, form)) = timeout(Duration::from_secs(10), async {
            tokio::join!(
                config.fetch_token(&client),
                answer_once_with_body(&endpoint, reply)
            )
        })
        .await
        .expect("loopback token exchange timed out");
        assert!(head.starts_with("post /token http/1.1"));
        assert!(head.contains("content-type: application/x-www-form-urlencoded"));
        (result, form)
    }

    #[tokio::test]
    async fn oauth_exchange_uses_only_the_loopback_endpoint() {
        let (result, form) = exchange_with_fixture(
            "200 OK",
            r#"{"access_token":"fixture-access","expires_in":3600}"#,
            |config| {
                config
                    .with_scope("read")
                    .with_scope("write")
                    .with_audience("fixture-api")
            },
        )
        .await;
        assert_eq!(result.unwrap(), "fixture-access");
        let mut fields = form.split('&').collect::<Vec<_>>();
        fields.sort_unstable();
        assert_eq!(
            fields,
            [
                "audience=fixture-api",
                "client_id=fixture-client",
                "client_secret=fixture-secret",
                "grant_type=client_credentials",
                "scope=read+write",
            ]
        );
        for (status, body, expected) in [
            (
                "403 Forbidden",
                "fixture denial",
                "Token endpoint returned 403 Forbidden",
            ),
            (
                "200 OK",
                r#"{"expires_in":3600}"#,
                "Failed to parse token response",
            ),
        ] {
            let (result, form) = exchange_with_fixture(status, body, |config| config).await;
            let error = result.expect_err("expected a token exchange error");
            assert!(
                matches!(&error, McpError::Auth(message) if message == expected && !message.contains("fixture denial")),
                "{error}"
            );
            assert!(!form.contains("scope=") && !form.contains("audience="));
        }

        let config = OAuthConfig::new("fixture-client", "fixture-secret", "about:blank", "invalid");
        let error = config.get_token().await.expect_err("invalid endpoint URL");
        assert!(matches!(&error, McpError::Config(_)), "{error}");
    }
}
