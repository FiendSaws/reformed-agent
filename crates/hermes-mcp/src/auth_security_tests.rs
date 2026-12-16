use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::time::{timeout, Instant};

use super::*;
use crate::transport::tests::answer_once_with_body;

fn public_addr() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443)
}

fn private_addr() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 443)
}

fn metadata_addr() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), 443)
}

async fn prep_with_counting_dns(
    url: &str,
    deadline: Instant,
    calls: &Arc<AtomicUsize>,
) -> Result<(reqwest::Url, reqwest::Client), McpError> {
    let c = Arc::clone(calls);
    prepare_oauth_token_client_with(url, deadline, move |_h, _p| async move {
        c.fetch_add(1, Ordering::SeqCst);
        Ok(vec![public_addr()])
    })
    .await
}

async fn run_loopback_exchange(
    client: &reqwest::Client,
    reply: String,
    max_bytes: usize,
) -> Result<String, McpError> {
    let ep = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/token", ep.local_addr().unwrap());
    let cfg = OAuthConfig::new("cid", "csec", "about:blank", url);
    let srv = tokio::spawn(async move {
        answer_once_with_body(&ep, reply).await;
    });
    let res = timeout(
        Duration::from_secs(5),
        cfg.fetch_token_with_limits(client, Duration::from_secs(5), max_bytes),
    )
    .await
    .expect("loopback exchange timed out");
    srv.abort();
    res
}

#[tokio::test]
async fn oauth_client_prep_blocks_ssrf_ips_forbidden_domains_and_userinfo() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let dns_calls = Arc::new(AtomicUsize::new(0));
    let userinfo_url = format!("https://{}:{}@auth.example.com/token", "u", "p");
    for bad in [
        "http://auth.example.com/token",
        "https://169.254.169.254/latest/meta-data",
        "https://10.0.0.1/token",
        "https://172.16.0.1/token",
        "https://192.168.1.1/token",
        "https://100.64.0.1/token",
        "https://[::ffff:169.254.169.254]/token",
        "https://[::ffff:0:169.254.169.254]/token",
        "https://metadata.goog/token",
        "https://idp.internal/token",
        "https://idp.local/token",
        "https://sub.localhost/token",
        &userinfo_url,
    ] {
        let res = prep_with_counting_dns(bad, deadline, &dns_calls).await;
        assert!(res.is_err(), "must reject {bad}");
    }
    assert_eq!(dns_calls.load(Ordering::SeqCst), 0);

    let (ip_url, _ip_client) =
        prep_with_counting_dns("https://93.184.216.34/token", deadline, &dns_calls)
            .await
            .expect("public IP literal allowed");
    assert_eq!(ip_url.host_str(), Some("93.184.216.34"));
    for loopback_https in [
        "https://localhost/token",
        "https://127.0.0.1/token",
        "https://[::1]/token",
    ] {
        let (lb_url, _lb_client) = prep_with_counting_dns(loopback_https, deadline, &dns_calls)
            .await
            .expect("loopback https uses pinned no-proxy client");
        assert_eq!(lb_url.scheme(), "https");
    }
    assert_eq!(dns_calls.load(Ordering::SeqCst), 0);

    let (dom_url, _dom_client) =
        prep_with_counting_dns("https://auth.example.com/token", deadline, &dns_calls)
            .await
            .expect("vetted public domain allowed");
    assert_eq!(dom_url.host_str(), Some("auth.example.com"));
    assert_eq!(dns_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn oauth_client_prep_blocks_dns_rebinding_and_lookup_errors() {
    let deadline = Instant::now() + Duration::from_secs(5);
    for addrs in [
        vec![metadata_addr()],
        vec![public_addr(), private_addr()],
        vec![],
    ] {
        let err = prepare_oauth_token_client_with(
            "https://rebind.example.com/token",
            deadline,
            move |_h, _p| async move { Ok(addrs) },
        )
        .await
        .expect_err("non-public or empty DNS answer must fail");
        assert!(matches!(err, McpError::Forbidden(_)), "{err}");
    }

    let err = prepare_oauth_token_client_with(
        "https://fail.example.com/token",
        deadline,
        |_h, _p| async { Err(io::Error::other("dns failure")) },
    )
    .await
    .expect_err("dns error must fail");
    assert!(matches!(err, McpError::ConnectionError(_)), "{err}");
}

#[tokio::test]
async fn oauth_exchange_rejects_redirects_empty_tokens_and_oversized_bodies() {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap();

    let redir =
        "HTTP/1.1 302 Found\r\nLocation: https://evil.example/steal\r\nContent-Length: 0\r\n\r\n";
    let err1 = run_loopback_exchange(&client, redir.to_string(), 1024)
        .await
        .expect_err("redirect must be rejected");
    assert!(matches!(&err1, McpError::Auth(m) if m.contains("redirect rejected")));

    let empty_body = r#"{"access_token":"   "}"#;
    let empty_reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{empty_body}",
        empty_body.len()
    );
    let err2 = run_loopback_exchange(&client, empty_reply, 1024)
        .await
        .expect_err("empty access_token must fail");
    assert!(matches!(&err2, McpError::Auth(m) if m.contains("empty access_token")));

    let exact_body = r#"{"access_token":"ok"}"#;
    let exact_len = exact_body.len();
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {exact_len}\r\n\r\n{exact_body}"
    );
    assert_eq!(
        run_loopback_exchange(&client, reply.clone(), exact_len)
            .await
            .expect("exact limit succeeds"),
        "ok"
    );
    let err4 = run_loopback_exchange(&client, reply, exact_len - 1)
        .await
        .expect_err("oversized body must fail");
    assert!(matches!(&err4, McpError::Auth(m) if m.contains("exceeded")));
}

#[tokio::test]
async fn oauth_get_token_works_end_to_end_on_loopback_and_rejects_expired_deadline() {
    let ep = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/token", ep.local_addr().unwrap());
    let cfg = OAuthConfig::new("cid", "csec", "about:blank", url);
    let body = r#"{"access_token":"loopback-ok"}"#;
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let srv = tokio::spawn(async move {
        answer_once_with_body(&ep, reply).await;
    });
    let res = timeout(Duration::from_secs(5), cfg.get_token())
        .await
        .expect("loopback get_token timed out");
    srv.abort();
    assert_eq!(res.expect("loopback get_token"), "loopback-ok");

    let calls = Arc::new(AtomicUsize::new(0));
    let err = prep_with_counting_dns("https://auth.example.com/token", Instant::now(), &calls)
        .await
        .expect_err("expired deadline must fail");
    assert!(matches!(err, McpError::ConnectionError(_)), "{err}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
