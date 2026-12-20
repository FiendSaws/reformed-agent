use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hermes_config::{GatewayConfig, LlmProviderConfig};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::test_env_lock;

#[test]
fn bf16_catalog_credentials_validate_env_overrides() {
    let _lock = test_env_lock::lock();
    let _env = test_env_lock::EnvGuard::capture(&["BF16_API_KEY", "BF16_BASE_URL"]);
    std::env::remove_var("BF16_API_KEY");
    std::env::remove_var("BF16_BASE_URL");

    assert_eq!(openai_compatible_catalog_credentials("bf16"), None);

    std::env::set_var("BF16_API_KEY", " bf16-token ");
    assert_eq!(
        openai_compatible_catalog_credentials("bf16"),
        Some((
            "https://api.bf16.ai/v1".to_string(),
            "bf16-token".to_string()
        ))
    );

    std::env::set_var("BF16_BASE_URL", " https://1.0.0.1/v1 ");
    assert_eq!(
        openai_compatible_catalog_credentials("bf16"),
        Some(("https://1.0.0.1/v1".to_string(), "bf16-token".to_string()))
    );

    for bad_url in [
        "http://1.1.1.1/v1",
        "https://127.0.0.1/v1",
        "https://169.254.169.254/v1",
        "https://metadata.google.internal/v1",
        "not-a-url",
    ] {
        std::env::set_var("BF16_BASE_URL", bad_url);
        assert_eq!(
            openai_compatible_catalog_credentials("bf16"),
            None,
            "bf16 must reject {bad_url}"
        );
    }
}

#[test]
fn bf16_catalog_request_omits_query_and_preserves_colon_bearing_ids() {
    let req = openai_compatible_catalog_request("bf16", "https://api.bf16.ai/v1/", Some(" tok "))
        .build()
        .expect("request");
    assert_eq!(req.url().as_str(), "https://api.bf16.ai/v1/models");
    assert_eq!(
        req.headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok()),
        Some("Bearer tok")
    );
    assert!(req.headers().get("user-agent").is_none());

    let deepinfra = openai_compatible_catalog_request("deepinfra", "https://1.1.1.1/v1", None)
        .build()
        .expect("request");
    assert_eq!(
        deepinfra.url().as_str(),
        "https://1.1.1.1/v1/models?output_modalities=all"
    );

    let payload = json!({
        "data": [
            {"id": "bf16/auto"},
            {"id": "bf16/auto:fast"},
            {"id": "bf16/auto:coding"},
            {"id": "bf16/auto:reasoning"},
            {"id": "bf16/auto:fast"}
        ]
    });
    assert_eq!(
        catalog_model_ids("bf16", &payload),
        vec![
            "bf16/auto",
            "bf16/auto:fast",
            "bf16/auto:coding",
            "bf16/auto:reasoning"
        ]
    );
}

#[tokio::test]
async fn catalog_http_client_refuses_redirects() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/redirected", server.uri())),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/redirected"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data": [{"id": "redirected-model"}]})),
        )
        .expect(0)
        .mount(&server)
        .await;

    let request = openai_compatible_catalog_request("bf16", &server.uri(), Some("bf16-secret"));
    let models = fetch_model_catalog_ids("bf16", request).await;
    assert!(models.is_empty(), "3xx redirects must not be followed");
    server.verify().await;
}

#[tokio::test]
async fn catalog_http_client_times_out_on_stalled_endpoint() {
    assert!(CATALOG_HTTP_TIMEOUT <= Duration::from_secs(15));
    assert!(CATALOG_HTTP_CONNECT_TIMEOUT <= CATALOG_HTTP_TIMEOUT);

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(5))
                .set_body_json(json!({"data": [{"id": "slow-model"}]})),
        )
        .mount(&server)
        .await;

    let client = build_catalog_http_client(Duration::from_millis(120)).expect("bounded client");
    let request = openai_compatible_catalog_request_with_client(
        &client,
        "bf16",
        &server.uri(),
        Some("bf16-secret"),
    );
    let models = tokio::time::timeout(
        Duration::from_secs(2),
        fetch_model_catalog_ids("bf16", request),
    )
    .await
    .expect("catalog fetch should respect bounded timeout");
    assert!(models.is_empty(), "stalled catalog should return empty");
}

#[test]
fn configured_catalog_url_policy_enforces_https_and_exempts_local_or_loopback() {
    assert!(is_safe_configured_catalog_base_url(
        "bf16",
        "https://1.0.0.1/v1"
    ));
    for unsafe_remote in [
        "http://1.1.1.1/v1",
        "http://127.0.0.1:8080/v1",
        "https://127.0.0.1/v1",
        "https://169.254.169.254/v1",
        "https://metadata.google.internal/v1",
        "https://10.0.0.1/v1",
        "ftp://1.0.0.1/v1",
        "not-a-url",
    ] {
        assert!(
            !is_safe_configured_catalog_base_url("bf16", unsafe_remote),
            "bf16 must reject {unsafe_remote}"
        );
    }

    for allowed_local in [
        "http://127.0.0.1:11434/v1",
        "https://127.0.0.1:11434/v1",
        "http://localhost:11434/v1",
        "http://[::1]:11434/v1",
        "http://[::ffff:127.0.0.1]:11434/v1",
        "http://192.168.1.50:11434/v1",
        "https://192.168.1.50:11434/v1",
        "http://[fd12:3456:789a::1]:11434/v1",
        "http://workstation.local:11434/v1",
        "http://Workstation.LOCAL.:11434/v1",
    ] {
        assert!(
            is_safe_configured_catalog_base_url("ollama-local", allowed_local),
            "ollama-local should accept {allowed_local}"
        );
    }
    for blocked_local in [
        "http://169.254.169.254/v1",
        "http://[fd00:ec2::254]/v1",
        "https://metadata.google.internal/v1",
        "http://ollama.example:11434/v1",
        "http://local:11434/v1",
        "ftp://127.0.0.1:11434/v1",
        "ftp://192.168.1.50:11434/v1",
        "not-a-url",
    ] {
        assert!(
            !is_safe_configured_catalog_base_url("ollama-local", blocked_local),
            "ollama-local must reject {blocked_local}"
        );
    }

    assert!(is_safe_configured_catalog_base_url(
        "custom-gw",
        "http://127.0.0.1:8080/v1"
    ));
    assert!(is_safe_configured_catalog_base_url(
        "custom-gw",
        "https://1.1.1.1/v1"
    ));
    assert!(!is_safe_configured_catalog_base_url(
        "custom-gw",
        "http://1.1.1.1/v1"
    ));
    assert!(!is_safe_configured_catalog_base_url(
        "custom-gw",
        "https://169.254.169.254/v1"
    ));
    assert!(!is_safe_configured_catalog_base_url(
        "custom-gw",
        "http://10.0.0.1/v1"
    ));
}

#[tokio::test]
async fn provider_model_ids_for_config_rejects_unsafe_bf16_override_without_probing() {
    let _lock = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = test_env_lock::EnvGuard::capture(&[
        "HERMES_HOME",
        "BF16_API_KEY",
        "BF16_BASE_URL",
    ]);
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::remove_var("BF16_API_KEY");
    std::env::remove_var("BF16_BASE_URL");

    for bad_url in [
        "http://1.1.1.1/v1",
        "https://127.0.0.1/v1",
        "https://169.254.169.254/v1",
    ] {
        let mut cfg = GatewayConfig::default();
        cfg.llm_providers.insert(
            "bf16".into(),
            LlmProviderConfig {
                base_url: Some(bad_url.into()),
                api_key: Some("bf16-secret".into()),
                discover_models: true,
                ..Default::default()
            },
        );
        let probed = Arc::new(AtomicBool::new(false));
        let probed_flag = Arc::clone(&probed);
        let models = provider_model_ids_for_config_with_probe(
            "bf16",
            &cfg,
            move |_provider, _url, _key| {
                probed_flag.store(true, Ordering::SeqCst);
                async { vec!["should-not-probe".to_string()] }
            },
        )
        .await;
        assert!(
            !probed.load(Ordering::SeqCst),
            "unsafe override {bad_url} must not be probed"
        );
        assert!(models.contains(&"bf16/auto:fast".to_string()));
    }
}

#[tokio::test]
async fn provider_model_ids_for_config_passes_canonical_provider_and_merges_curated_bf16() {
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "bf16".into(),
        LlmProviderConfig {
            base_url: Some("https://1.0.0.1/v1".into()),
            api_key: Some("bf16-secret".into()),
            discover_models: true,
            ..Default::default()
        },
    );

    let models = provider_model_ids_for_config_with_probe(
        "bf16.ai",
        &cfg,
        |provider, base_url, api_key| async move {
            assert_eq!(provider, "bf16");
            assert_eq!(base_url, "https://1.0.0.1/v1");
            assert_eq!(api_key.as_deref(), Some("bf16-secret"));
            vec!["bf16/live-only".to_string()]
        },
    )
    .await;

    assert_eq!(models.first().map(String::as_str), Some("bf16/live-only"));
    assert!(models.contains(&"bf16/auto:fast".to_string()));
    assert!(models.contains(&"bf16/auto:coding".to_string()));
    assert!(models.contains(&"bf16/auto:reasoning".to_string()));
    assert!(models.contains(&"deepseek/deepseek-v4.1-flash-uncensored".to_string()));
}

#[tokio::test]
async fn provider_model_ids_for_config_respects_reka_replace_local_and_custom_loopback() {
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "reka".into(),
        LlmProviderConfig {
            base_url: Some("https://1.0.0.1/v1".into()),
            api_key: Some("reka-secret".into()),
            discover_models: true,
            ..Default::default()
        },
    );
    cfg.llm_providers.insert(
        "ollama-local".into(),
        LlmProviderConfig {
            base_url: Some("http://127.0.0.1:11434/v1".into()),
            discover_models: true,
            ..Default::default()
        },
    );
    cfg.llm_providers.insert(
        "custom-gw".into(),
        LlmProviderConfig {
            base_url: Some("http://127.0.0.1:8080/v1".into()),
            discover_models: true,
            ..Default::default()
        },
    );

    let reka = provider_model_ids_for_config_with_probe("reka", &cfg, |provider, _, _| async move {
        assert_eq!(provider, "reka");
        vec!["reka-live".to_string()]
    })
    .await;
    assert_eq!(reka, vec!["reka-live".to_string()]);

    let ollama = provider_model_ids_for_config_with_probe(
        "ollama-local",
        &cfg,
        |provider, _, _| async move {
            assert_eq!(provider, "ollama-local");
            vec!["custom-local:7b".to_string()]
        },
    )
    .await;
    assert_eq!(ollama.first().map(String::as_str), Some("custom-local:7b"));
    assert!(ollama.contains(&"qwen3:14b".to_string()));

    let custom = provider_model_ids_for_config_with_probe(
        "custom-gw",
        &cfg,
        |provider, _, _| async move {
            assert_eq!(provider, "custom-gw");
            vec!["gw-model".to_string()]
        },
    )
    .await;
    assert_eq!(custom, vec!["gw-model".to_string()]);
}

#[tokio::test]
async fn provider_model_ids_for_config_maps_nous_api_to_nous_catalog() {
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "nous".into(),
        LlmProviderConfig {
            base_url: Some("https://1.0.0.1/v1".into()),
            api_key: Some("nous-secret".into()),
            discover_models: true,
            ..Default::default()
        },
    );

    let models = provider_model_ids_for_config_with_probe(
        "nous-api",
        &cfg,
        |provider, base_url, api_key| async move {
            assert_eq!(provider, "nous");
            assert_eq!(base_url, "https://1.0.0.1/v1");
            assert_eq!(api_key.as_deref(), Some("nous-secret"));
            vec!["nous-live-model".to_string()]
        },
    )
    .await;

    assert_eq!(models.first().map(String::as_str), Some("nous-live-model"));
}
