//! Shared OS/platform TLS verification helpers for direct `rustls` and
//! WebSocket (`tokio-tungstenite`) clients, matching `reqwest`'s
//! `rustls-platform-verifier` trust store.

use std::sync::Arc;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::TlsError;
use tokio_tungstenite::tungstenite::http::Response;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

/// Builds a `rustls::ClientConfig` backed by the OS/platform certificate verifier.
pub fn platform_tls_client_config() -> Result<rustls::ClientConfig, rustls::Error> {
    use rustls_platform_verifier::BuilderVerifierExt;
    rustls::ClientConfig::builder()
        .with_platform_verifier()
        .map(|builder| builder.with_no_client_auth())
}

/// Connects a WebSocket client using the OS/platform TLS certificate verifier
/// for `wss://` URLs (and plain TCP for `ws://` URLs).
pub async fn connect_ws_with_platform_tls<R>(
    request: R,
    config: Option<WebSocketConfig>,
) -> Result<
    (
        WebSocketStream<MaybeTlsStream<TcpStream>>,
        Response<Option<Vec<u8>>>,
    ),
    WsError,
>
where
    R: IntoClientRequest + Unpin,
{
    let tls_config = platform_tls_client_config().map_err(map_rustls_ws_error)?;
    let connector = Connector::Rustls(Arc::new(tls_config));
    tokio_tungstenite::connect_async_tls_with_config(request, config, false, Some(connector)).await
}

fn map_rustls_ws_error(err: rustls::Error) -> WsError {
    WsError::Tls(TlsError::Rustls(Box::new(err)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn platform_tls_client_config_succeeds_and_maps_ws_error() {
        assert!(platform_tls_client_config().is_ok());
        let err = map_rustls_ws_error(rustls::Error::General("boom".into()));
        assert!(matches!(err, WsError::Tls(TlsError::Rustls(_))));
    }

    #[tokio::test]
    async fn connect_ws_with_platform_tls_connects_to_loopback_ws() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        });

        let url = format!("ws://{addr}");
        let (_ws, _resp) = connect_ws_with_platform_tls(url.as_str(), None)
            .await
            .unwrap();
        server.await.unwrap();
    }
}
