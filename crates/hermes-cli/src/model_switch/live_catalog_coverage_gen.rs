// Coverage tests for the private helpers in `model_switch::live_catalog`.

use super::*;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// Provider names that no lookup table recognises.
const UNKNOWN_PROVIDERS: [&str; 3] = ["definitely-not-a-provider", "", "   "];

#[tokio::test]
async fn model_catalog_filters_ids_and_returns_empty_on_failures() {
    let server = MockServer::start().await;
    let timeout = std::time::Duration::from_secs(5);
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .unwrap();
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"id": " Zeta-vision "},
                {"id": "zeta-VISION"},
                {"id": "   "},
                {"id": 42},
                {"owner": "fixture"},
                {"id": "beta"}
            ]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let ids = fetch_model_catalog_ids("", client.get(format!("{}/models", server.uri()))).await;
    assert_eq!(ids, ["Zeta-vision", "beta"]);

    for (route, response) in [
        (
            "/unavailable",
            ResponseTemplate::new(503).set_body_json(json!({"data": [{"id": "not-available"}]})),
        ),
        (
            "/invalid-json",
            ResponseTemplate::new(200).set_body_string("invalid JSON"),
        ),
        (
            "/invalid-data",
            ResponseTemplate::new(200).set_body_json(json!({"data": false})),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        let models = fetch_model_catalog_ids("", client.get(format!("{}{route}", server.uri()))).await;
        assert!(models.is_empty(), "{route} returned {models:?}");
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let disconnect = async {
        let (socket, _) = tokio::time::timeout(timeout, listener.accept())
            .await
            .unwrap()
            .unwrap();
        drop(socket);
    };
    let (models, ()) = tokio::join!(
        fetch_model_catalog_ids("", client.get(format!("http://{addr}/models"))),
        disconnect
    );
    assert!(models.is_empty());
    server.verify().await;
}

fn set_env(name: &str, value: &str) {
    std::env::set_var(name, value);
}

fn remove_env(name: &str) {
    // `remove_var` is unsafe in edition 2024 and safe in earlier editions.
    std::env::remove_var(name);
}

fn restore_env(name: &str, previous: Option<String>) {
    match previous {
        Some(value) => set_env(name, &value),
        None => remove_env(name),
    }
}

#[test]
fn unknown_provider_has_no_default_base_url() {
    if run_isolated("unknown_provider_has_no_default_base_url") {
        return;
    }

    for provider in UNKNOWN_PROVIDERS {
        assert_eq!(local_provider_default_base_url(provider), None);
    }
}

#[test]
fn unknown_provider_has_no_base_url_env_var() {
    if run_isolated("unknown_provider_has_no_base_url_env_var") {
        return;
    }

    for provider in UNKNOWN_PROVIDERS {
        assert_eq!(local_provider_base_url_env_var(provider), None);
    }
}

#[test]
fn unknown_provider_has_no_api_key() {
    if run_isolated("unknown_provider_has_no_api_key") {
        return;
    }

    for provider in UNKNOWN_PROVIDERS {
        assert_eq!(local_provider_api_key(provider), None);
    }
}

#[test]
fn unknown_provider_has_no_resolved_base_url() {
    if run_isolated("unknown_provider_has_no_resolved_base_url") {
        return;
    }

    assert_eq!(
        local_provider_resolved_base_url("definitely-not-a-provider"),
        None
    );
    assert!(!is_local_openai_compatible_provider(
        "definitely-not-a-provider"
    ));
}

#[test]
fn unknown_provider_has_no_catalog_credentials() {
    if run_isolated("unknown_provider_has_no_catalog_credentials") {
        return;
    }

    assert_eq!(
        openai_compatible_catalog_credentials("definitely-not-a-provider"),
        None
    );
    assert_eq!(openai_compatible_catalog_credentials(""), None);
}

#[test]
fn deepinfra_catalog_credentials_use_env_token_and_base_url() {
    if run_isolated("deepinfra_catalog_credentials_use_env_token_and_base_url") {
        return;
    }

    let prev_key = std::env::var("DEEPINFRA_API_KEY").ok();
    let prev_base = std::env::var("DEEPINFRA_BASE_URL").ok();

    // Token set, base URL unset: the default DeepInfra endpoint is used and
    // the token is trimmed.
    set_env("DEEPINFRA_API_KEY", "  deepinfra-token  ");
    remove_env("DEEPINFRA_BASE_URL");
    let default_result = openai_compatible_catalog_credentials("deepinfra");

    // An explicit HTTPS override to a public host replaces the default and is trimmed.
    set_env("DEEPINFRA_BASE_URL", "  https://1.1.1.1/v1  ");
    let override_result = openai_compatible_catalog_credentials("deepinfra");

    // A whitespace-only base URL falls back to the default.
    set_env("DEEPINFRA_BASE_URL", "   ");
    let blank_base_result = openai_compatible_catalog_credentials("deepinfra");

    // Without a token there are no credentials, whatever the base URL.
    remove_env("DEEPINFRA_API_KEY");
    let missing_token_result = openai_compatible_catalog_credentials("deepinfra");

    // Restore before asserting so a failure cannot leak env changes.
    restore_env("DEEPINFRA_API_KEY", prev_key);
    restore_env("DEEPINFRA_BASE_URL", prev_base);

    assert_eq!(
        default_result,
        Some((
            "https://api.deepinfra.com/v1/openai".to_string(),
            "deepinfra-token".to_string()
        ))
    );
    assert_eq!(
        override_result,
        Some((
            "https://1.1.1.1/v1".to_string(),
            "deepinfra-token".to_string()
        ))
    );
    assert_eq!(
        blank_base_result,
        Some((
            "https://api.deepinfra.com/v1/openai".to_string(),
            "deepinfra-token".to_string()
        ))
    );
    assert_eq!(missing_token_result, None);
}

#[test]
fn catalogue_plugin_catalog_credentials_use_their_env_vars() {
    if run_isolated("catalogue_plugin_catalog_credentials_use_their_env_vars") {
        return;
    }

    let names = [
        "COREWEAVE_API_KEY",
        "TOGETHER_API_KEY",
        "TOGETHER_BASE_URL",
        "REKA_API_KEY",
        "REKA_BASE_URL",
        "BF16_API_KEY",
        "BF16_BASE_URL",
    ];
    let previous: Vec<_> = names.iter().map(|name| std::env::var(name).ok()).collect();
    for name in names {
        remove_env(name);
    }
    let missing: Vec<_> = ["coreweave", "together", "reka", "bf16"]
        .map(openai_compatible_catalog_credentials)
        .into();

    set_env("COREWEAVE_API_KEY", " cw-token ");
    set_env("TOGETHER_API_KEY", "tg-token");
    set_env("REKA_API_KEY", "rk-token");
    set_env("BF16_API_KEY", "bf16-token");
    let defaults: Vec<_> = ["coreweave", "together", "reka", "bf16"]
        .map(openai_compatible_catalog_credentials)
        .into();

    set_env("TOGETHER_BASE_URL", " https://1.1.1.1/v1 ");
    set_env("REKA_BASE_URL", "https://[2606:4700:4700::1111]/v1");
    set_env("BF16_BASE_URL", " https://1.0.0.1/v1 ");
    let overrides: Vec<_> = ["together", "reka", "bf16"]
        .map(openai_compatible_catalog_credentials)
        .into();

    let mut rejected = Vec::new();
    for bad_url in [
        "http://1.1.1.1/v1",
        "https://127.0.0.1/v1",
        "https://169.254.169.254/v1",
        "https://metadata.google.internal/v1",
        "not-a-url",
    ] {
        set_env("TOGETHER_BASE_URL", bad_url);
        set_env("REKA_BASE_URL", bad_url);
        set_env("BF16_BASE_URL", bad_url);
        rejected.push((
            bad_url,
            openai_compatible_catalog_credentials("together"),
            openai_compatible_catalog_credentials("reka"),
            openai_compatible_catalog_credentials("bf16"),
        ));
    }

    for (name, value) in names.into_iter().zip(previous) {
        restore_env(name, value);
    }

    assert_eq!(missing, [None, None, None, None]);
    let pair = |url: &str, token: &str| Some((url.to_string(), token.to_string()));
    assert_eq!(
        defaults,
        [
            pair("https://api.inference.wandb.ai/v1", "cw-token"),
            pair("https://api.together.ai/v1", "tg-token"),
            pair("https://api.reka.ai/v1", "rk-token"),
            pair("https://api.bf16.ai/v1", "bf16-token"),
        ]
    );
    assert_eq!(
        overrides,
        [
            pair("https://1.1.1.1/v1", "tg-token"),
            pair("https://[2606:4700:4700::1111]/v1", "rk-token"),
            pair("https://1.0.0.1/v1", "bf16-token"),
        ]
    );
    for (bad_url, together, reka, bf16) in rejected {
        assert_eq!(together, None, "together must reject {bad_url}");
        assert_eq!(reka, None, "reka must reject {bad_url}");
        assert_eq!(bf16, None, "bf16 must reject {bad_url}");
    }
}

#[test]
fn together_catalog_keeps_only_chat_models() {
    let payload = json!({"data": [
        {"id": "chat-model", "type": "chat"},
        {"id": "untyped-model"},
        {"id": "null-typed-model", "type": null},
        {"id": "blank-typed-model", "type": ""},
        {"id": "embedding-model", "type": "embedding"},
        {"id": "image-model", "type": "image"},
        {"id": "numeric-typed-model", "type": 5},
        {"id": "Chat-Model", "type": "chat"},
        {"id": " spaced-model ", "type": "chat"},
        {"id": "chat-model", "type": "chat"}
    ]});
    // Ids stay exactly as listed: no trimming or case folding.
    let together = [
        "chat-model",
        "untyped-model",
        "null-typed-model",
        "blank-typed-model",
        "Chat-Model",
        " spaced-model ",
    ];
    assert_eq!(catalog_model_ids("together", &payload), together);
    // Upstream also accepts a bare array of rows.
    let bare = payload["data"].clone();
    assert_eq!(catalog_model_ids("together", &bare), together);
    assert_eq!(catalog_model_ids("together", &json!({"data": false})).len(), 0);
    // CoreWeave and bf16.ai keep every row, exactly.
    assert_eq!(catalog_model_ids("coreweave", &payload).len(), 9);
    assert_eq!(catalog_model_ids("bf16", &payload).len(), 9);
    // Other providers trim and fold case.
    assert_eq!(
        catalog_model_ids("gmi", &bare),
        [
            "chat-model",
            "untyped-model",
            "null-typed-model",
            "blank-typed-model",
            "embedding-model",
            "image-model",
            "numeric-typed-model",
            "spaced-model",
        ]
    );
}

#[test]
fn catalogue_plugin_requests_send_no_query_and_togethers_user_agent() {
    let request = |provider: &str, key: Option<&str>| {
        openai_compatible_catalog_request(provider, "https://fixture.example/v1/", key)
            .expect("catalog client")
            .build()
            .expect("request")
    };
    for provider in ["coreweave", "together", "reka", "bf16"] {
        assert_eq!(
            request(provider, None).url().as_str(),
            "https://fixture.example/v1/models",
            "{provider}"
        );
    }
    assert_eq!(
        request("deepinfra", None).url().as_str(),
        "https://fixture.example/v1/models?output_modalities=all"
    );
    let header = |provider: &str, key: Option<&str>, name: &str| {
        request(provider, key)
            .headers()
            .get(name)
            .map(|value| value.to_str().unwrap().to_string())
    };
    assert_eq!(
        header("together", None, "User-Agent").as_deref(),
        Some("HermesAgent (hermes-together-provider)")
    );
    assert_eq!(header("reka", None, "User-Agent"), None);
    assert_eq!(header("bf16", None, "User-Agent"), None);
    assert_eq!(
        header("reka", Some(" rk-key "), "Authorization").as_deref(),
        Some("Bearer rk-key")
    );
    assert_eq!(header("reka", Some("  "), "Authorization"), None);
}

#[tokio::test]
async fn catalogue_plugin_listings_filter_rows_over_http() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": "chat-model", "type": "chat", "context_length": 64_000,
             "supported_features": ["tools"]},
            {"id": "embedding-model", "type": "embedding"}
        ])))
        .mount(&server)
        .await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("{}/models", server.uri());
    for (provider, expected) in [
        ("together", vec!["chat-model"]),
        ("reka", vec!["chat-model"]),
        ("", vec!["chat-model", "embedding-model"]),
    ] {
        let ids = fetch_model_catalog_ids(provider, client.get(&url)).await;
        assert_eq!(ids, expected, "{provider:?}");
    }
}

#[test]
fn reka_catalog_keeps_agent_capable_models_preferred_first() {
    let row = |id: &str| {
        json!({
            "id": id,
            "context_length": 64_000,
            "supported_features": ["tools"],
        })
    };
    let with = |id: &str, field: &str, value: Value| {
        let mut entry = row(id);
        entry[field] = value;
        entry
    };
    let payload = json!({"data": [
        row("listed-first"),
        row("qwen3.6-27b"),
        with("ready", "is_ready", json!(true)),
        with("glm5.3-flash", "output_modalities", json!(["text", "image"])),
        row("qwen3.8-27b"),
        with("unlisted-outputs", "output_modalities", json!([])),
        row("q_w.e:n-1"),
        row("\u{00e9}t\u{00e9}"),
        row(&"m".repeat(128)),
        row("listed-first"),
        with("unready", "is_ready", json!(false)),
        with("image-only", "output_modalities", json!(["image"])),
        with("short-context", "context_length", json!(63_999)),
        with("float-context", "context_length", json!(64_000.0)),
        with("bool-context", "context_length", json!(true)),
        with("text-context", "context_length", json!("64000")),
        with("no-tools", "supported_features", json!(["reasoning"])),
        with("odd-tools", "supported_features", json!("tools")),
        {"id": "no-context", "supported_features": ["tools"]},
        row(" spaced "),
        row("slash/model"),
        row(""),
        row(&"m".repeat(129)),
        json!({"context_length": 64_000, "supported_features": ["tools"]}),
        json!("not-a-row")
    ]});
    assert_eq!(
        catalog_model_ids("reka", &payload),
        [
            "qwen3.8-27b".to_string(),
            "glm5.3-flash".to_string(),
            "qwen3.6-27b".to_string(),
            "listed-first".to_string(),
            "ready".to_string(),
            "unlisted-outputs".to_string(),
            "q_w.e:n-1".to_string(),
            "\u{00e9}t\u{00e9}".to_string(),
            "m".repeat(128),
        ]
    );
}

#[test]
fn reka_listing_records_each_models_reasoning_levels() {
    use hermes_agent::provider_profiles::reka_model_declares_no_reasoning;
    let row = |id: &str, levels: Option<Value>| {
        let mut entry = json!({
            "id": id,
            "context_length": 64_000,
            "supported_features": ["tools"],
        });
        if let Some(levels) = levels {
            entry["reasoning_efforts"] = levels;
        }
        entry
    };
    // Fixture ids unique to this test: the record is process-wide.
    let payload = json!([
        row("fixture-listed-none", Some(json!([]))),
        row("fixture-listed-some", Some(json!(["high", 3]))),
        row("fixture-listed-unset", None),
        // A repeated id keeps its first row's levels.
        row("fixture-listed-none", Some(json!(["high"]))),
        {"id": "fixture-not-agent", "reasoning_efforts": []}
    ]);
    catalog_model_ids("reka", &payload);
    catalog_model_ids("gmi", &json!([row("fixture-gmi-none", Some(json!([])))]));
    assert!(reka_model_declares_no_reasoning("fixture-listed-none"));
    for model in [
        "fixture-listed-some",
        "fixture-listed-unset",
        "fixture-not-agent",
        "fixture-gmi-none",
    ] {
        assert!(!reka_model_declares_no_reasoning(model), "{model}");
    }
}

#[test]
fn openai_compatible_models_url_trims_trailing_slashes() {
    if run_isolated("openai_compatible_models_url_trims_trailing_slashes") {
        return;
    }

    assert_eq!(
        openai_compatible_models_url("deepinfra", "https://api.deepinfra.com/v1/openai///"),
        "https://api.deepinfra.com/v1/openai/models?output_modalities=all"
    );
}

/// Re-runs one test of this module alone in a child test process with the isolation marker set,
/// because these tests change process-wide state. Returns true in the parent (which then returns)
/// once the child passed, and false inside the child, which runs the test body.
fn run_isolated(test: &str) -> bool {
    if std::env::var_os("HERMES_COVERAGE_GEN_ISOLATED").is_some() {
        return false;
    }
    let path = format!("{}::{test}", module_path!());
    let name = path
        .split_once("::")
        .map_or(path.as_str(), |(_, rest)| rest);
    let out = std::process::Command::new(std::env::current_exe().expect("test binary")) // nosemgrep: rust.lang.security.current-exe.current-exe
        .args([name, "--exact", "--test-threads=1", "--nocapture"])
        .env("HERMES_COVERAGE_GEN_ISOLATED", "1")
        .output()
        .expect("run the isolated test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "isolated test {name} failed:\n{stdout}\n{stderr}"
    );
    true
}

#[tokio::test]
async fn catalog_cache_and_nous_fallback_cover_edge_branches() {
    if run_isolated("catalog_cache_and_nous_fallback_cover_edge_branches") {
        return;
    }

    let sandbox = tempfile::tempdir().unwrap();
    let prev_home = std::env::var("HERMES_HOME").ok();
    let prev_key = std::env::var("HERMES_PROVENANCE_SIGNING_KEY").ok();
    let prev_nous_key = std::env::var("NOUS_API_KEY").ok();
    let prev_nous_url = std::env::var("NOUS_INFERENCE_BASE_URL").ok();

    // Exercise restore_env(Some(...)) explicitly.
    set_env("HERMES_PROVENANCE_SIGNING_KEY", "not-hex");
    restore_env(
        "HERMES_PROVENANCE_SIGNING_KEY",
        Some("still-not-hex".to_string()),
    );

    // parse_hex_key edge cases: empty & too short.
    assert!(parse_hex_key("   ").is_none());
    assert!(parse_hex_key("deadbeef").is_none());

    // write_by_rename edge cases: no parent & missing dir.
    assert!(!write_by_rename(std::path::Path::new(""), b"x"));
    assert!(!write_by_rename(
        &sandbox.path().join("missing-dir").join("f.json"),
        b"x"
    ));

    // When auth dir is blocked by a regular file, ensure_provenance_key and persist fail cleanly.
    let blocked_home = sandbox.path().join("blocked");
    std::fs::create_dir_all(&blocked_home).unwrap();
    std::fs::write(blocked_home.join("auth"), b"not-a-dir").unwrap();
    set_env("HERMES_HOME", blocked_home.to_str().unwrap());
    assert!(ensure_provenance_key().is_none());
    persist_provider_catalog_cache("openai", &["m1".to_string()]);
    struct FailingCacheSerialize;
    impl serde::Serialize for FailingCacheSerialize {
        fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("forced serialize error"))
        }
    }
    let tmp_cache = sandbox.path().join("ser_fail.json");
    let tmp_sig = sandbox.path().join("ser_fail.sig.json");
    assert!(!persist_catalog_cache_record(
        &tmp_cache,
        &tmp_sig,
        &FailingCacheSerialize,
        sign_cache_payload,
    ));
    assert!(!persist_catalog_cache_record(
        &tmp_cache,
        &tmp_sig,
        &0u8,
        |_| Some(FailingCacheSerialize),
    ));

    // Valid HERMES_HOME with invalid provenance.key on disk falls back to generating a new key.
    let home = sandbox.path().join("home");
    std::fs::create_dir_all(home.join("auth")).unwrap();
    std::fs::write(home.join("auth").join("provenance.key"), "bad-key").unwrap();
    set_env("HERMES_HOME", home.to_str().unwrap());
    let key = ensure_provenance_key().expect("generated provenance key");
    assert_eq!(key.len(), 32);

    // Helper to write a signed cache record with custom fields.
    let write_signed = |provider: &str, record: &ProviderCatalogCacheRecord| {
        let cache_path = provider_catalog_cache_path(provider).unwrap();
        let sig_path = provider_catalog_signature_path(provider).unwrap();
        std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
        let payload = serde_json::to_vec_pretty(record).unwrap();
        let sig = sign_cache_payload(&payload).unwrap();
        std::fs::write(&cache_path, &payload).unwrap();
        std::fs::write(&sig_path, serde_json::to_vec_pretty(&sig).unwrap()).unwrap();
    };

    // Expired cache (> TTL) returns None.
    write_signed(
        "openai",
        &ProviderCatalogCacheRecord {
            version: PROVIDER_CATALOG_CACHE_VERSION,
            provider: "openai".to_string(),
            generated_at: "2020-01-01T00:00:00Z".to_string(),
            models: vec!["old".to_string()],
        },
    );
    assert!(load_provider_catalog_cache("openai").is_none());

    // Wrong version returns None.
    write_signed(
        "openai",
        &ProviderCatalogCacheRecord {
            version: PROVIDER_CATALOG_CACHE_VERSION + 1,
            provider: "openai".to_string(),
            generated_at: hermes_core::time::now_rfc3339(),
            models: vec!["v2".to_string()],
        },
    );
    assert!(load_provider_catalog_cache("openai").is_none());

    // Mismatched provider returns None.
    write_signed(
        "openai",
        &ProviderCatalogCacheRecord {
            version: PROVIDER_CATALOG_CACHE_VERSION,
            provider: "anthropic".to_string(),
            generated_at: hermes_core::time::now_rfc3339(),
            models: vec!["other".to_string()],
        },
    );
    assert!(load_provider_catalog_cache("openai").is_none());

    // clear_provider_catalog_cache returns Err(Io) when cache path is a directory.
    let _ = clear_provider_catalog_cache("openai").unwrap();
    let cache_dir_as_file = provider_catalog_cache_path("openai").unwrap();
    std::fs::create_dir_all(&cache_dir_as_file).unwrap();
    assert!(clear_provider_catalog_cache("openai").is_err());
    std::fs::remove_dir(&cache_dir_as_file).unwrap();

    // Nous fallback reads access_token from auth.json when NOUS_API_KEY and agent_key are absent.
    remove_env("NOUS_API_KEY");
    remove_env("NOUS_INFERENCE_BASE_URL");
    let auth_json = serde_json::json!({
        "providers": {
            "nous": {
                "access_token": "nous-fallback-token"
            }
        }
    });
    std::fs::write(home.join("auth.json"), auth_json.to_string()).unwrap();
    let resolved = resolve_nous_catalog_endpoint_and_token().await;
    assert_eq!(
        resolved.as_ref().map(|(_, tok)| tok.as_str()),
        Some("nous-fallback-token")
    );

    restore_env("HERMES_HOME", prev_home);
    restore_env("HERMES_PROVENANCE_SIGNING_KEY", prev_key);
    restore_env("NOUS_API_KEY", prev_nous_key);
    restore_env("NOUS_INFERENCE_BASE_URL", prev_nous_url);
}
