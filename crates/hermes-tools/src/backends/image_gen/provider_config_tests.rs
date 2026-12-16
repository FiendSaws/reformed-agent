use super::*;

const CHILD_HOME: &str = "HERMES_IMAGE_CONFIG_FIXTURE_HOME";
const AUTH_FILE: &str = "fixture-image-auth.json";

#[tokio::test]
async fn image_provider_selection_preserves_scoped_settings() {
    if let Some(home) = std::env::var_os(CHILD_HOME) {
        let home = PathBuf::from(home);
        assert_eq!(
            ImageGenRuntimeBackend::from_env_or_managed().provider_label(),
            "fal"
        );
        assert_openai_image_config(&home);
        assert_openai_image_tier_fallbacks(&home);
        assert_xai_image_config(&home);
        assert_nous_image_config(&home);
        assert_krea_image_config(&home);
        assert_openai_codex_image_config(&home);
        assert_unconfigured_image_providers(&home);
        assert_remaining_image_config_edges(&home);
        return;
    }

    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().canonicalize().unwrap();
    let managed = home.join("managed");
    std::fs::create_dir(&managed).unwrap();
    let (_, module) = module_path!().split_once("::").unwrap();
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            &format!("{module}::image_provider_selection_preserves_scoped_settings"),
        ])
        .kill_on_drop(true)
        .env_clear()
        .current_dir(&home)
        .env(CHILD_HOME, &home)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("HERMES_HOME", &home)
        .env("HERMES_AUTH_FILE", home.join(AUTH_FILE))
        .env("HERMES_MANAGED_DIR", managed)
        .env("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "0")
        .env("HERMES_IMAGE_GEN_PROVIDER", "unsupported-provider")
        .env("IMAGE_FIXTURE_VALUE", "fixture-image-value")
        .env("OPENAI_API_KEY", "fixture-openai-fallback")
        .env("OPENAI_IMAGE_BASE_URL", "https://env.fixture.invalid/");
    if let Some(root) = std::env::var_os("SystemRoot") {
        child.env("SystemRoot", root);
    }
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        child.env(
            "LLVM_PROFILE_FILE",
            std::env::current_dir().unwrap().join(profile),
        );
    }
    let output = tokio::time::timeout(Duration::from_secs(15), child.output())
        .await
        .expect("image configuration fixture exits")
        .expect("launch image configuration fixture");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed;"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_openai_image_config(home: &Path) {
    std::fs::write(
        home.join("config.yaml"),
        r#"image_gen:
  backend: " OpenAI-Images "
  model: gpt-image-2-high
  openai:
    model: gpt-image-2-low
    api_base_url: https://images.fixture.invalid/v1/
    api_key: "${IMAGE_FIXTURE_VALUE}"
"#,
    )
    .unwrap();
    let runtime = ImageGenRuntimeBackend::from_env_or_managed();
    assert_eq!(runtime.provider_label(), "openai");
    assert_eq!(runtime.required_env_vars(), ["OPENAI_API_KEY"]);
    let ImageGenRuntimeBackend::OpenAi(backend) = &runtime else {
        panic!("expected the configured OpenAI image provider");
    };
    let config = backend.config();
    assert_eq!(config.model(), "gpt-image-2-low");
    assert_eq!(config.quality(), "low");
    assert_eq!(config.base_url, "https://images.fixture.invalid/v1");
    assert_eq!(config.api_key.as_deref(), Some("fixture-image-value"));
    assert_eq!(config.output_dir, home.join("cache/images"));
}

fn assert_openai_image_tier_fallbacks(home: &Path) {
    std::fs::write(
        home.join("config.yaml"),
        r#"image_gen:
  model: gpt-image-2-high
  openai:
    model: unavailable-fixture-tier
  openai-codex:
    model: unavailable-fixture-tier
"#,
    )
    .unwrap();

    let openai = OpenAiImageGenConfig::new(None);
    assert_eq!(openai.model(), "gpt-image-2-high");
    assert_eq!(openai.quality(), "high");
    let codex = OpenAICodexImageGenConfig::new(None);
    assert_eq!(codex.tier_id(), "gpt-image-2-high");
    assert_eq!(codex.quality(), "high");
}

fn assert_xai_image_config(home: &Path) {
    let yaml = r#"image_gen:
  provider: grok
  xai:
    model: grok-imagine-image-quality
    resolution: 2K
    base_url: https://edit.fixture.invalid/v1/
    storage:
      enabled: true
      public_url: "no"
      expires_after: 3600
"#;
    let path = home.join("config.yaml");
    std::fs::write(
        &path,
        format!("{yaml}    api_key_env: IMAGE_FIXTURE_VALUE\n"),
    )
    .unwrap();
    let runtime = ImageGenRuntimeBackend::from_env_or_managed();
    assert_eq!(runtime.provider_label(), "xai");
    assert_eq!(runtime.required_env_vars(), ["XAI_API_KEY"]);
    let ImageGenRuntimeBackend::Xai(backend) = &runtime else {
        panic!("expected the configured xAI image provider");
    };
    assert_eq!(backend.config.model(), DEFAULT_XAI_IMAGE_EDIT_MODEL);
    assert_eq!(backend.config.resolution(), "2k");
    assert_eq!(backend.config.base_url, "https://edit.fixture.invalid/v1");
    assert_eq!(backend.config.source, "config");
    assert_eq!(
        backend.config.storage,
        XaiImagineStorage {
            plan: Ok(Some(XaiStoragePlan {
                public_url: false,
                expires_after: Some(3600),
            })),
        }
    );
    assert_eq!(
        backend.config.api_key.as_deref(),
        Some("fixture-image-value")
    );

    std::fs::write(path, yaml).unwrap();
    let ImageGenRuntimeBackend::Xai(unconfigured) = ImageGenRuntimeBackend::from_env_or_managed()
    else {
        panic!("the selected provider remains xAI when credentials are absent");
    };
    assert_eq!(unconfigured.config.source, "unconfigured");
    assert!(unconfigured.config.api_key.is_none());
}

fn assert_nous_image_config(home: &Path) {
    std::fs::write(
        home.join("config.yaml"),
        r#"image_gen:
  provider: nous-api
  model: fixture-image-model
llm_providers:
  nous-api:
    inference_base_url: https://nous.fixture.invalid/v1/
    api_key_env: IMAGE_FIXTURE_VALUE
"#,
    )
    .unwrap();
    let runtime = ImageGenRuntimeBackend::from_env_or_managed();
    assert_eq!(runtime.provider_label(), "nous");
    assert_eq!(runtime.required_env_vars(), ["NOUS_API_KEY"]);
    let ImageGenRuntimeBackend::OpenRouterCompat(backend) = &runtime else {
        panic!("expected a compatible image provider");
    };
    assert_eq!(
        backend.config.provider(),
        OpenRouterCompatImageProviderKind::Nous
    );
    assert_eq!(backend.config.model(), "fixture-image-model");
    assert_eq!(backend.config.base_url(), "https://nous.fixture.invalid/v1");
    assert_eq!(
        backend.config.api_key.as_deref(),
        Some("fixture-image-value")
    );
}

fn assert_krea_image_config(home: &Path) {
    std::fs::write(
        home.join("config.yaml"),
        r#"image_gen:
  provider: krea-ai
  krea:
    api_key_env: IMAGE_FIXTURE_VALUE
    base_url: https://images.fixture.invalid/
"#,
    )
    .unwrap();
    let runtime = ImageGenRuntimeBackend::from_env_or_managed();
    assert_eq!(runtime.provider_label(), "krea");
    assert_eq!(runtime.required_env_vars(), ["KREA_API_KEY"]);
    let ImageGenRuntimeBackend::Krea(backend) = runtime else {
        panic!("expected the configured Krea image provider");
    };
    let KreaTransport::Direct { api_key, base_url } = &backend.config().transport else {
        panic!("expected the direct image transport");
    };
    assert_eq!(api_key, "fixture-image-value");
    assert_eq!(base_url, "https://images.fixture.invalid");
    assert_eq!(backend.config().output_dir, home.join("cache/images"));
}

fn assert_openai_codex_image_config(home: &Path) {
    std::fs::write(home.join("config.yaml"), "image_gen:\n  provider: codex\n").unwrap();
    let runtime = ImageGenRuntimeBackend::from_env_or_managed();
    assert_eq!(runtime.provider_label(), "openai-codex");
    assert_eq!(runtime.required_env_vars(), ["HERMES_OPENAI_CODEX_API_KEY"]);
    let ImageGenRuntimeBackend::OpenAICodex(unconfigured) = runtime else {
        panic!("the selected image provider must survive missing credentials");
    };
    assert!(unconfigured.config().access_token.is_none());

    std::fs::write(
        home.join(AUTH_FILE),
        r#"{"providers":{"openai-codex":{"tokens":{"access_token":"fixture-image-session"},
                                      "base_url":"https://responses.fixture.invalid/"}}}"#,
    )
    .unwrap();
    let ImageGenRuntimeBackend::OpenAICodex(configured) =
        ImageGenRuntimeBackend::from_env_or_managed()
    else {
        panic!("expected the configured Codex image provider");
    };
    assert_eq!(
        configured.config().access_token.as_deref(),
        Some("fixture-image-session")
    );
    assert_eq!(
        configured.config().base_url,
        "https://responses.fixture.invalid"
    );
}

fn assert_unconfigured_image_providers(home: &Path) {
    let path = home.join("config.yaml");
    std::fs::write(&path, "image_gen:\n  provider: open-router\n").unwrap();
    let runtime = ImageGenRuntimeBackend::from_env_or_managed();
    assert_eq!(runtime.provider_label(), "openrouter");
    assert_eq!(runtime.required_env_vars(), ["OPENROUTER_API_KEY"]);
    let ImageGenRuntimeBackend::OpenRouterCompat(backend) = runtime else {
        panic!("expected the selected compatible image provider");
    };
    assert_eq!(
        backend.config().provider(),
        OpenRouterCompatImageProviderKind::OpenRouter
    );
    assert!(backend.config().api_key.is_none());

    std::fs::write(&path, "image_gen:\n  provider: krea\n").unwrap();
    let ImageGenRuntimeBackend::Krea(backend) = ImageGenRuntimeBackend::from_env_or_managed()
    else {
        panic!("expected the selected Krea image provider");
    };
    assert!(matches!(
        &backend.config().transport,
        KreaTransport::Direct { api_key, .. } if api_key.is_empty()
    ));

    std::fs::write(&path, "image_gen:\n  provider: unknown-fixture\n").unwrap();
    let runtime = ImageGenRuntimeBackend::from_env_or_managed();
    assert_eq!(runtime.provider_label(), "fal");
    assert_eq!(runtime.required_env_vars(), ["FAL_KEY"]);
}

fn assert_remaining_image_config_edges(home: &Path) {
    let config_path = home.join("config.yaml");
    let auth_path = home.join(AUTH_FILE);
    std::fs::write(&config_path, "").unwrap();
    let _ = std::fs::remove_file(&auth_path);
    std::env::remove_var("OPENAI_API_KEY");
    std::env::remove_var("HERMES_OPENAI_API_KEY");

    assert!(FalImageGenBackend::from_env().is_err());
    let _ = OpenAICodexImageGenBackend::new("tok".into());
    let _ = OpenAiImageGenBackend::new("k".into());
    assert!(OpenAiImageGenBackend::unconfigured()
        .config()
        .api_key
        .is_none());
    assert!(OpenAiImageGenConfig::from_env_or_config().is_err());
    assert_eq!(
        XaiImageGenConfig::new(Some("k".into()), "t")
            .with_base_url("http://127.0.0.1:1/")
            .base_url,
        "http://127.0.0.1:1"
    );
    assert_eq!(resolve_env_ref_or_literal("   "), None);
    let _ = ImageGenRuntimeBackend::OpenAICodex(OpenAICodexImageGenBackend::new("tok".into()))
        .capabilities();

    // Unconfigured nous provider selection.
    std::fs::write(&config_path, "image_gen:\n  provider: nous\n").unwrap();
    let runtime = ImageGenRuntimeBackend::from_env_or_managed();
    assert_eq!(runtime.provider_label(), "nous");

    // configured_image_provider returns None when image_gen has no provider/backend key.
    std::fs::write(&config_path, "image_gen:\n  other: 1\n").unwrap();
    assert_eq!(configured_image_provider(), None);

    // Invalid auth JSON is skipped; HERMES_NOUS_OAUTH_FILE is added to candidate paths.
    std::fs::write(&auth_path, "{bad-json").unwrap();
    assert!(provider_auth_values("xai").is_empty());
    let oauth_file = home.join("custom-nous-oauth.json");
    std::env::set_var("HERMES_NOUS_OAUTH_FILE", &oauth_file);
    assert!(provider_auth_candidate_paths("nous").contains(&oauth_file));
    std::env::remove_var("HERMES_NOUS_OAUTH_FILE");

    // Auth store fallbacks for openai, xai, and nous inference_base_url.
    std::fs::write(
        &auth_path,
        json!({
            "providers": {
                "openai": {"api_key": "oa-store-key"},
                "xai": {"api_key": "xai-store-key"},
                "nous": {"inference_base_url": "https://inference-api.nousresearch.com/v1"}
            }
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        resolve_named_image_api_key("openai", &[]),
        Some("oa-store-key".into())
    );
    let xai_cfg = resolve_xai_image_config();
    assert_eq!(xai_cfg.api_key.as_deref(), Some("xai-store-key"));
    assert_eq!(
        resolve_openrouter_compat_base_url(OpenRouterCompatImageProviderKind::Nous),
        "https://inference-api.nousresearch.com/v1"
    );

    // TOOL_GATEWAY_USER_TOKEN, XAI_IMAGE_MODEL, OPENAI_IMAGE_MODEL env paths.
    std::env::set_var("TOOL_GATEWAY_USER_TOKEN", "gw-tok");
    assert_eq!(
        resolve_openrouter_compat_api_key(OpenRouterCompatImageProviderKind::Nous),
        Some("gw-tok".into())
    );
    std::env::remove_var("TOOL_GATEWAY_USER_TOKEN");

    std::env::set_var("XAI_IMAGE_MODEL", "custom-model");
    assert_eq!(resolve_xai_image_model(), DEFAULT_XAI_IMAGE_MODEL);
    std::env::remove_var("XAI_IMAGE_MODEL");

    std::env::set_var("OPENAI_IMAGE_MODEL", "gpt-image-2-high");
    assert_eq!(resolve_openai_image_tier().id, "gpt-image-2-high");
    std::env::remove_var("OPENAI_IMAGE_MODEL");

    // Krea from_env_or_managed: unconfigured, gateway-preferred fallback to direct key, and managed.
    assert!(KreaImageGenBackend::from_env_or_managed().is_err());
    std::env::set_var("KREA_USE_GATEWAY", "1");
    std::env::set_var("KREA_API_KEY", "krea-direct");
    assert!(KreaImageGenBackend::from_env_or_managed().is_ok());
    std::env::set_var("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1");
    std::env::set_var("TOOL_GATEWAY_USER_TOKEN", "nous-tok");
    std::env::set_var("KREA_GATEWAY_URL", "http://127.0.0.1:3011/");
    let managed_krea = KreaImageGenBackend::from_env_or_managed().unwrap();
    assert_eq!(managed_krea.config().transport_label(), "managed");
    std::env::remove_var("KREA_USE_GATEWAY");
    std::env::remove_var("KREA_API_KEY");
    std::env::remove_var("HERMES_ENABLE_NOUS_MANAGED_TOOLS");
    std::env::remove_var("TOOL_GATEWAY_USER_TOKEN");
    std::env::remove_var("KREA_GATEWAY_URL");
}

#[tokio::test]
async fn image_gen_transport_save_and_krea_poll_edges() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let req = ImageGenerateRequest {
        prompt: "a cat".into(),
        size: None,
        style: None,
        n: None,
        image_url: None,
        reference_image_urls: Vec::new(),
    };

    // Save fallback extension ("png") + deterministic write errors (filename > NAME_MAX, root-safe).
    let tmp = tempfile::tempdir().unwrap();
    let saved = write_openrouter_compat_image_bytes(tmp.path(), "nous", "!!!", b"png").unwrap();
    assert_eq!(saved.extension().and_then(|e| e.to_str()), Some("png"));
    let overlong = "a".repeat(300);
    assert!(
        write_openrouter_compat_image_bytes(tmp.path(), &overlong, "png", b"x")
            .unwrap_err()
            .to_string()
            .contains("Could not save image")
    );
    assert!(save_codex_image_b64("AQID", tmp.path(), &overlong)
        .unwrap_err()
        .to_string()
        .contains("Could not save Codex image"));

    // Keep the port bound without listening so other tests cannot accept FAL or Krea requests.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket
        .bind((std::net::Ipv4Addr::LOCALHOST, 0).into())
        .unwrap();
    let closed_addr = socket.local_addr().unwrap();

    let fal_closed = FalImageGenBackend {
        client: Client::new(),
        transport: FalTransport::Managed {
            gateway_origin: format!("http://{closed_addr}"),
            nous_token: "tok".into(),
        },
        model_path: DEFAULT_FAL_MODEL_PATH.into(),
    };
    assert!(fal_closed
        .generate(req.clone())
        .await
        .unwrap_err()
        .to_string()
        .contains("fal.ai API request failed"));

    let mut or_cfg = OpenRouterCompatImageGenConfig::new(
        OpenRouterCompatImageProviderKind::OpenRouter,
        Some("k".into()),
    );
    or_cfg.base_url = "ftp://127.0.0.1:1".into();
    assert!(OpenRouterCompatImageGenBackend::from_config(or_cfg)
        .generate(req.clone())
        .await
        .unwrap_err()
        .to_string()
        .contains("image generation request failed"));

    // Non-timeout, non-connect errors for xAI and Krea (invalid scheme) + unknown Krea model fallback.
    let xai_bad = XaiImageGenBackend::new(
        XaiImageGenConfig::new(Some("k".into()), "test").with_base_url("ftp://127.0.0.1:1/v1"),
    );
    assert!(xai_bad
        .generate(req.clone())
        .await
        .unwrap_err()
        .to_string()
        .contains("xAI image generation failed"));

    let mut krea_bad_cfg =
        KreaImageGenConfig::direct("k".into()).with_base_url("ftp://127.0.0.1:1");
    krea_bad_cfg.model = "unknown-krea-model".into();
    assert!(KreaImageGenBackend::from_config(krea_bad_cfg)
        .generate(req.clone())
        .await
        .unwrap_err()
        .to_string()
        .contains("Krea image generation request failed"));

    // Truncated HTTP responses for FAL and load_image_source_bytes.
    let server_timeout = Duration::from_secs(5);
    let trunc = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trunc_addr = trunc.local_addr().unwrap();
    let mut trunc_task = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok(Ok((mut sock, _))) = tokio::time::timeout(server_timeout, trunc.accept()).await
            else {
                break;
            };
            let mut buf = [0u8; 2048];
            let _ = tokio::time::timeout(server_timeout, sock.read(&mut buf)).await;
            let _ = tokio::time::timeout(
                server_timeout,
                sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nhi",
                ),
            )
            .await;
        }
    });
    let fal_trunc = FalImageGenBackend {
        client: Client::new(),
        transport: FalTransport::Managed {
            gateway_origin: format!("http://{trunc_addr}"),
            nous_token: "tok".into(),
        },
        model_path: DEFAULT_FAL_MODEL_PATH.into(),
    };
    assert!(fal_trunc
        .generate(req.clone())
        .await
        .unwrap_err()
        .to_string()
        .contains("Failed to read fal.ai response"));
    assert!(
        load_image_source_bytes(&Client::new(), &format!("http://{trunc_addr}/a.png"))
            .await
            .err()
            .expect("expected read error")
            .to_string()
            .contains("Could not read source image")
    );
    match tokio::time::timeout(server_timeout, &mut trunc_task).await {
        Ok(res) => res.unwrap(),
        Err(_) => {
            trunc_task.abort();
            panic!("trunc_task timed out");
        }
    }

    // Krea poll: non-zero sleep + transient connect retry before deadline.
    let krea_retry_cfg = KreaImageGenConfig::direct("k".into())
        .with_base_url(format!("http://{closed_addr}"))
        .with_poll_timing(
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(25),
        );
    assert!(KreaImageGenBackend::from_config(krea_retry_cfg)
        .poll_krea_job("job-retry")
        .await
        .is_err());

    // Krea poll: pending status loops past deadline check, then completes on second poll.
    let poll_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let poll_addr = poll_listener.local_addr().unwrap();
    let mut poll_task = tokio::spawn(async move {
        for body in [
            r#"{"status":"running"}"#,
            r#"{"status":"completed","result":{"urls":[]}}"#,
        ] {
            let Ok(Ok((mut sock, _))) =
                tokio::time::timeout(server_timeout, poll_listener.accept()).await
            else {
                break;
            };
            let mut buf = [0u8; 2048];
            let _ = tokio::time::timeout(server_timeout, sock.read(&mut buf)).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = tokio::time::timeout(server_timeout, sock.write_all(resp.as_bytes())).await;
        }
    });
    let krea_poll_cfg = KreaImageGenConfig::direct("k".into())
        .with_base_url(format!("http://{poll_addr}"))
        .with_poll_timing(Duration::ZERO, Duration::ZERO, Duration::from_secs(2));
    let job = KreaImageGenBackend::from_config(krea_poll_cfg)
        .poll_krea_job("job-ok")
        .await
        .unwrap();
    assert_eq!(job["status"], "completed");
    match tokio::time::timeout(server_timeout, &mut poll_task).await {
        Ok(res) => res.unwrap(),
        Err(_) => {
            poll_task.abort();
            panic!("poll_task timed out");
        }
    }
}
