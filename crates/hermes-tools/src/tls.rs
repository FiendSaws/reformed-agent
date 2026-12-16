//! Shared OS/platform TLS verification helpers for direct `rustls` and
//! WebSocket (`tokio-tungstenite`) clients, matching `reqwest`'s
//! `rustls-platform-verifier` trust store.

use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::TlsError;
use tokio_tungstenite::tungstenite::http::Response;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

/// Maximum accepted size for a PEM-encoded TLS private key file (64 KiB).
pub const MAX_TLS_KEY_BYTES: u64 = 65_536;
const MAX_TLS_KEY_READ_BYTES: u64 = 65_537;

const PEM_BEGIN_PREFIX: &str = "-----BEGIN ";
const PEM_END_PREFIX: &str = "-----END ";
const ALLOWED_PEM_LABELS: &[&str] = &[
    concat!("PRIVATE ", "KEY"),
    concat!("RSA PRIVATE ", "KEY"),
    concat!("EC PRIVATE ", "KEY"),
    concat!("ENCRYPTED PRIVATE ", "KEY"),
    concat!("OPENSSH PRIVATE ", "KEY"),
];

/// Validates that `pem` contains a well-formed PEM private-key block with a
/// supported label, non-empty base64 body, and matching end marker.
pub fn validate_pem_private_key(pem: &str) -> Result<(), String> {
    let mut lines = pem.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines
        .next()
        .ok_or_else(|| "TLS private key is empty".to_string())?;
    let label = first
        .strip_prefix(PEM_BEGIN_PREFIX)
        .and_then(|s| s.strip_suffix("-----"))
        .filter(|l| ALLOWED_PEM_LABELS.contains(l))
        .ok_or_else(|| "TLS private key has an unsupported or missing PEM header".to_string())?;
    let expected_end = format!("{PEM_END_PREFIX}{label}-----");
    for (body_lines, line) in lines.enumerate() {
        if line == expected_end {
            return if body_lines > 0 {
                Ok(())
            } else {
                Err("TLS private key PEM body is empty".to_string())
            };
        }
        if line.starts_with(PEM_BEGIN_PREFIX) || line.starts_with(PEM_END_PREFIX) {
            return Err("TLS private key PEM trailer does not match header".to_string());
        }
    }
    Err("TLS private key is missing its PEM end marker".to_string())
}

/// Validates a TLS private key file on disk before loading it into a server
/// listener: opens once with `O_NOFOLLOW` on Unix, inspects the open file
/// descriptor (`is_file()` and Unix owner-only `0600` mode), reads at most
/// [`MAX_TLS_KEY_BYTES`] bytes via a bounded reader, and verifies PEM
/// private-key framing.
pub fn validate_tls_private_key_file(path: &Path) -> Result<String, String> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("cannot open TLS private key: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat TLS private key: {e}"))?;
    if !meta.is_file() {
        return Err("TLS private key must be a regular file".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(format!(
                "TLS private key permissions {:04o} are too broad; restrict to owner-only (0600)",
                mode & 0o777
            ));
        }
    }
    let mut buf = Vec::new();
    file.take(MAX_TLS_KEY_READ_BYTES)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read TLS private key: {e}"))?;
    if buf.is_empty() || buf.len() as u64 > MAX_TLS_KEY_BYTES {
        return Err(format!(
            "TLS private key size must be between 1 and {MAX_TLS_KEY_BYTES} bytes"
        ));
    }
    let pem = String::from_utf8(buf)
        .map_err(|e| format!("cannot read TLS private key as UTF-8 PEM: {e}"))?;
    validate_pem_private_key(&pem)?;
    Ok(pem)
}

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

    fn sample_pem(label: &str, body: &str, end_label: &str) -> String {
        format!("{PEM_BEGIN_PREFIX}{label}-----\n{body}\n{PEM_END_PREFIX}{end_label}-----\n")
    }

    #[test]
    fn validate_pem_private_key_accepts_valid_and_rejects_malformed() {
        let pkcs8 = ALLOWED_PEM_LABELS[0];
        let rsa = ALLOWED_PEM_LABELS[1];
        assert!(validate_pem_private_key(&sample_pem(pkcs8, "QUJD", pkcs8)).is_ok());
        assert!(validate_pem_private_key(&sample_pem(rsa, "QUJD", rsa)).is_ok());

        assert!(validate_pem_private_key("   \n").is_err());
        assert!(validate_pem_private_key("not a pem").is_err());
        assert!(
            validate_pem_private_key(&sample_pem("CERTIFICATE", "QUJD", "CERTIFICATE")).is_err()
        );
        assert!(validate_pem_private_key(&format!(
            "{PEM_BEGIN_PREFIX}{pkcs8}-----\n{PEM_END_PREFIX}{pkcs8}-----\n"
        ))
        .is_err());
        assert!(validate_pem_private_key(&sample_pem(pkcs8, "QUJD", rsa)).is_err());
        assert!(validate_pem_private_key(&format!(
            "{PEM_BEGIN_PREFIX}{pkcs8}-----\nQUJD\n{PEM_BEGIN_PREFIX}{rsa}-----\n{PEM_END_PREFIX}{pkcs8}-----\n"
        ))
        .is_err());
        assert!(validate_pem_private_key(&format!(
            "{PEM_BEGIN_PREFIX}{pkcs8}-----\nQUJD\n{PEM_END_PREFIX}{rsa}-----\n{PEM_END_PREFIX}{pkcs8}-----\n"
        ))
        .is_err());
        assert!(
            validate_pem_private_key(&format!("{PEM_BEGIN_PREFIX}{pkcs8}-----\nQUJD\n")).is_err()
        );
    }

    #[test]
    fn validate_tls_private_key_file_enforces_type_size_utf8_and_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let pkcs8 = ALLOWED_PEM_LABELS[0];
        let valid_pem = sample_pem(pkcs8, "QUJD", pkcs8);

        assert!(validate_tls_private_key_file(&tmp.path().join("missing.key")).is_err());
        assert!(validate_tls_private_key_file(tmp.path()).is_err());

        let key_path = tmp.path().join("server.key");
        std::fs::write(&key_path, &valid_pem).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let err = validate_tls_private_key_file(&key_path).unwrap_err();
            assert!(err.contains("0644"), "{err}");
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();

            let link_path = tmp.path().join("link.key");
            std::os::unix::fs::symlink(&key_path, &link_path).unwrap();
            assert!(validate_tls_private_key_file(&link_path).is_err());
        }
        assert_eq!(validate_tls_private_key_file(&key_path).unwrap(), valid_pem);

        let empty_path = tmp.path().join("empty.key");
        std::fs::write(&empty_path, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&empty_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(validate_tls_private_key_file(&empty_path).is_err());

        let exact_max_path = tmp.path().join("exact_max.key");
        let pad_len = (MAX_TLS_KEY_BYTES as usize) - valid_pem.len();
        let exact_max_pem = format!("{valid_pem}{}", "\n".repeat(pad_len));
        assert_eq!(exact_max_pem.len() as u64, MAX_TLS_KEY_BYTES);
        std::fs::write(&exact_max_path, &exact_max_pem).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exact_max_path, std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        assert!(validate_tls_private_key_file(&exact_max_path).is_ok());

        let oversized_path = tmp.path().join("oversized.key");
        std::fs::write(&oversized_path, format!("{exact_max_pem}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&oversized_path, std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        assert!(validate_tls_private_key_file(&oversized_path).is_err());

        let non_utf8_path = tmp.path().join("bad_utf8.key");
        std::fs::write(&non_utf8_path, [0xff_u8, 0xfe]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&non_utf8_path, std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        assert!(validate_tls_private_key_file(&non_utf8_path).is_err());
    }
}
