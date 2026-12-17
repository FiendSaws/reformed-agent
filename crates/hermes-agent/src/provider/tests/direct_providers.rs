fn direct_provider_body(profile: &str, model: &str, extra_body: Option<&Value>) -> Value {
    let provider = GenericProvider::new("https://example.invalid/v1", "key", model)
        .with_provider_profile(profile);
    let messages = vec![Message::user("hello")];
    provider.chat_request_body(ChatRequestParams {
        messages: &messages,
        tools: &[],
        max_tokens: None,
        temperature: None,
        effective_model: model,
        extra_body,
        stream: false,
    })
}

#[test]
fn deepinfra_fireworks_and_upstage_resolve_to_their_own_endpoints() {
    use crate::provider_profiles::{normalize_runtime_provider_name, provider_default_base_url};
    const DEEPINFRA_BASE_URL: &str = "https://api.deepinfra.com/v1/openai";
    const FIREWORKS_BASE_URL: &str = "https://api.fireworks.ai/inference/v1";
    const UPSTAGE_BASE_URL: &str = "https://api.upstage.ai/v1";
    let cases = [
        ("deepinfra", "deepinfra", DEEPINFRA_BASE_URL, "DEEPINFRA_API_KEY"),
        ("deep-infra", "deepinfra", DEEPINFRA_BASE_URL, "DEEPINFRA_API_KEY"),
        ("fireworks", "fireworks", FIREWORKS_BASE_URL, "FIREWORKS_API_KEY"),
        ("fw", "fireworks", FIREWORKS_BASE_URL, "FIREWORKS_API_KEY"),
        ("upstage", "upstage", UPSTAGE_BASE_URL, "UPSTAGE_API_KEY"),
        ("solar", "upstage", UPSTAGE_BASE_URL, "UPSTAGE_API_KEY"),
    ];
    for (alias, canonical, base_url, key_var) in cases {
        assert_eq!(normalize_runtime_provider_name(alias), canonical, "{alias}");
        assert_eq!(hermes_core::providers::canonical_provider_id(alias), canonical);
        assert_eq!(provider_default_base_url(alias), Some(base_url), "{alias}");
        assert_eq!(
            hermes_core::providers::provider_api_key_env_vars(alias, canonical),
            &[key_var],
            "{alias}"
        );
    }
    assert_eq!(
        crate::provider_profiles::canonical_provider_profile_id("fireworks-ai"),
        Some("fireworks")
    );
}

#[test]
fn deepinfra_sends_top_level_effort_and_none_to_switch_off() {
    let body = direct_provider_body(
        "deepinfra",
        "deepseek-ai/DeepSeek-V4-Flash",
        Some(&serde_json::json!({"reasoning": {"effort": "ultra"}})),
    );
    assert_eq!(body["reasoning_effort"], "max");
    assert!(body.get("reasoning").is_none());

    let off = direct_provider_body(
        "deepinfra",
        "zai-org/GLM-5.2",
        Some(&serde_json::json!({"reasoning_config": {"enabled": false}})),
    );
    assert_eq!(off["reasoning_effort"], "none");

    let unset = direct_provider_body("deepinfra", "zai-org/GLM-5.2", None);
    assert!(unset.get("reasoning_effort").is_none());
    assert!(unset.get("reasoning").is_none());
}

#[test]
fn fireworks_never_sends_a_nested_reasoning_object() {
    let body = direct_provider_body(
        "fireworks",
        "accounts/fireworks/models/kimi-k2p6",
        Some(&serde_json::json!({"reasoning": {"effort": "high"}})),
    );
    assert_eq!(body["reasoning_effort"], "high");
    assert!(body.get("reasoning").is_none());

    let off = direct_provider_body(
        "fireworks",
        "accounts/fireworks/models/glm-5p2",
        Some(&serde_json::json!({"reasoning": {"enabled": false, "effort": "high"}})),
    );
    assert_eq!(off["reasoning_effort"], "none");
    assert!(off.get("reasoning_config").is_none());

    // Upstream passes Fireworks the effort as written.
    let verbatim = direct_provider_body(
        "fireworks",
        "accounts/fireworks/models/kimi-k2p6",
        Some(&serde_json::json!({"reasoning_config": {"effort": " Future "}})),
    );
    assert_eq!(verbatim["reasoning_effort"], " Future ");
    assert!(verbatim.get("reasoning_config").is_none());

    let empty = direct_provider_body(
        "fireworks",
        "accounts/fireworks/models/kimi-k2p6",
        Some(&serde_json::json!({"reasoning_config": {"effort": ""}})),
    );
    assert!(empty.get("reasoning_effort").is_none());

    // The port-level `reasoning_effort` extra still applies when the
    // nested config sets no effort.
    let top_level = direct_provider_body(
        "fireworks",
        "accounts/fireworks/models/kimi-k2p6",
        Some(&serde_json::json!({"reasoning_config": {}, "reasoning_effort": "high"})),
    );
    assert_eq!(top_level["reasoning_effort"], "high");
    assert!(top_level.get("reasoning_config").is_none());
}

#[test]
fn upstage_defaults_reasoning_on_and_skips_models_without_it() {
    let unset = direct_provider_body("upstage", "solar-pro3", None);
    assert_eq!(unset["reasoning_effort"], "medium");

    let strongest = direct_provider_body(
        "solar",
        "solar-pro3",
        Some(&serde_json::json!({"reasoning": {"effort": "xhigh"}})),
    );
    assert_eq!(strongest["reasoning_effort"], "high");
    assert!(strongest.get("reasoning").is_none());

    let unknown = direct_provider_body(
        "upstage",
        "solar-pro3",
        Some(&serde_json::json!({"reasoning_effort": "turbo"})),
    );
    assert_eq!(unknown["reasoning_effort"], "high");

    for extra in [
        serde_json::json!({"reasoning": {"effort": "minimal"}}),
        serde_json::json!({"reasoning_config": {"enabled": false}}),
    ] {
        let body = direct_provider_body("upstage", "solar-pro3", Some(&extra));
        assert!(body.get("reasoning_effort").is_none(), "{extra}");
    }
    for model in ["solar-mini", "solar-mini-250127", "SYN-PRO"] {
        let body = direct_provider_body("upstage", model, None);
        assert!(body.get("reasoning_effort").is_none(), "{model}");
    }
    let not_mini = direct_provider_body("upstage", "solar-minix", None);
    assert_eq!(not_mini["reasoning_effort"], "medium");
}

#[test]
fn fireworks_requests_carry_upstreams_attribution_headers() {
    let header_of = |profile: &str, name: &str| {
        let provider = GenericProvider::new("https://example.invalid/v1", "key", "m")
            .with_provider_profile(profile);
        let request = provider
            .build_request(
                &Client::new(),
                "https://example.invalid/v1/chat/completions",
                "key",
                &serde_json::json!({}),
            )
            .build()
            .expect("request");
        request
            .headers()
            .get(name)
            .map(|value| value.to_str().unwrap().to_string())
    };
    for profile in ["fireworks", "fw"] {
        assert_eq!(
            header_of(profile, "HTTP-Referer").as_deref(),
            Some("https://hermes-agent.nousresearch.com")
        );
        assert_eq!(header_of(profile, "X-Title").as_deref(), Some("Hermes Agent"));
        assert_eq!(
            header_of(profile, "User-Agent"),
            Some(format!("HermesAgent/{}", env!("CARGO_PKG_VERSION")))
        );
    }
    for profile in ["deepinfra", "upstage", "openrouter"] {
        assert_eq!(header_of(profile, "X-Title"), None, "{profile}");
    }
}

#[test]
fn gmi_and_xai_requests_carry_upstreams_user_agents() {
    let user_agent = |profile: &str| {
        let provider = GenericProvider::new("https://example.invalid/v1", "key", "m")
            .with_provider_profile(profile);
        let request = provider
            .build_request(
                &Client::new(),
                "https://example.invalid/v1/chat/completions",
                "key",
                &serde_json::json!({}),
            )
            .build()
            .expect("request");
        request
            .headers()
            .get("User-Agent")
            .map(|value| value.to_str().unwrap().to_string())
    };
    for profile in ["gmi", "gmi-cloud", "gmicloud"] {
        assert_eq!(
            user_agent(profile),
            Some(format!("HermesAgent/{}", env!("CARGO_PKG_VERSION"))),
            "{profile}"
        );
    }
    for profile in ["xai", "grok", "x-ai", "x.ai"] {
        assert_eq!(
            user_agent(profile),
            Some(format!("Hermes-Agent/{}", env!("CARGO_PKG_VERSION"))),
            "{profile}"
        );
    }
    for profile in ["together", "together-ai", "togetherai"] {
        assert_eq!(
            user_agent(profile).as_deref(),
            Some("HermesAgent (hermes-together-provider)"),
            "{profile}"
        );
    }
    assert_eq!(user_agent("deepinfra"), None);
    assert_eq!(user_agent("coreweave"), None);
    assert_eq!(user_agent("reka"), None);
    assert_eq!(user_agent("bf16"), None);
    assert_eq!(user_agent("bf16.ai"), None);
}

#[test]
fn auxiliary_gmi_and_xai_requests_carry_upstreams_user_agents() {
    let user_agent = |label: &str| {
        let provider = crate::auxiliary_builder::direct_key_provider(
            label,
            "https://example.invalid/v1",
            "key",
            "m",
        );
        let request = provider
            .build_request(
                &Client::new(),
                "https://example.invalid/v1/chat/completions",
                "key",
                &serde_json::json!({}),
            )
            .build()
            .expect("request");
        request
            .headers()
            .get("User-Agent")
            .map(|value| value.to_str().unwrap().to_string())
    };
    assert_eq!(
        user_agent("gmi"),
        Some(format!("HermesAgent/{}", env!("CARGO_PKG_VERSION")))
    );
    assert_eq!(
        user_agent("xai"),
        Some(format!("Hermes-Agent/{}", env!("CARGO_PKG_VERSION")))
    );
    assert_eq!(
        user_agent("together").as_deref(),
        Some("HermesAgent (hermes-together-provider)")
    );
    // Other profiles' request shaping stays off in the auxiliary chain.
    assert_eq!(user_agent("fireworks"), None);
}

#[test]
fn nvidia_tool_messages_drop_name_and_tool_name() {
    let tool_result = Message {
        name: Some("terminal".to_string()),
        ..Message::tool_result("call-1", "done")
    };
    let messages = vec![
        Message {
            name: Some("ryan".to_string()),
            ..Message::user("hello")
        },
        tool_result,
    ];
    let body_for = |profile: &str| {
        GenericProvider::new("https://example.invalid/v1", "key", "m")
            .with_provider_profile(profile)
            .chat_request_body(ChatRequestParams {
                messages: &messages,
                tools: &[],
                max_tokens: None,
                temperature: None,
                effective_model: "nvidia/llama-3.3-70b-instruct",
                extra_body: None,
                stream: false,
            })
    };
    for profile in ["nvidia", "nvidia-nim", "nim", "build-nvidia", "nemotron"] {
        let body = body_for(profile);
        let tool = &body["messages"][1];
        assert_eq!(tool["role"], "tool", "{profile}");
        assert_eq!(tool["tool_call_id"], "call-1", "{profile}");
        assert!(tool.get("name").is_none(), "{profile}: {tool}");
        assert!(tool.get("tool_name").is_none(), "{profile}: {tool}");
        assert_eq!(body["messages"][0]["name"], "ryan", "{profile}");
    }
    assert_eq!(body_for("openrouter")["messages"][1]["name"], "terminal");
}

#[test]
fn reka_sends_a_top_level_effort_only_for_hermes_levels() {
    let body = |extra: serde_json::Value| {
        direct_provider_body("reka", "qwen3.8-27b", Some(&extra))
    };
    for (extra, expected) in [
        (serde_json::json!({"reasoning_config": {"effort": " High "}}), "high"),
        (serde_json::json!({"reasoning": {"effort": "minimal"}}), "minimal"),
        (serde_json::json!({"reasoning_config": {"effort": "xhigh"}}), "xhigh"),
        (serde_json::json!({"reasoning_config": {"effort": "max"}}), "max"),
        // Reka has no `ultra`; its strongest level goes instead.
        (serde_json::json!({"reasoning_config": {"effort": "ultra"}}), "max"),
        (serde_json::json!({"reasoning_config": {"effort": "none"}}), "none"),
        (serde_json::json!({"reasoning_config": {"enabled": false, "effort": "high"}}), "none"),
        (serde_json::json!({"reasoning_effort": "low"}), "low"),
    ] {
        let sent = body(extra.clone());
        assert_eq!(sent["reasoning_effort"], expected, "{extra}");
        assert!(sent.get("reasoning").is_none(), "{extra}");
        assert!(sent.get("reasoning_config").is_none(), "{extra}");
    }
    for extra in [
        serde_json::json!({}),
        serde_json::json!({"reasoning_config": {"enabled": true}}),
        serde_json::json!({"reasoning_config": {"effort": "turbo"}}),
        serde_json::json!({"reasoning_config": {"effort": ""}}),
    ] {
        let sent = body(extra.clone());
        assert!(sent.get("reasoning_effort").is_none(), "{extra}");
        assert!(sent.get("reasoning").is_none(), "{extra}");
    }
    let unset = direct_provider_body("reka-ai", "qwen3.8-27b", None);
    assert!(unset.get("reasoning_effort").is_none());
}

#[test]
fn coreweave_and_together_pass_reasoning_through_unchanged() {
    let extra = serde_json::json!({"reasoning_effort": "high"});
    for profile in ["coreweave", "together", "bf16", "bf16.ai", "bf16-ai"] {
        let sent = direct_provider_body(profile, "m", Some(&extra));
        assert_eq!(sent["reasoning_effort"], "high", "{profile}");
    }
}

#[test]
fn reka_sends_no_effort_to_a_model_that_declares_no_levels() {
    use crate::provider_profiles::record_reka_reasoning_levels;
    let extra = serde_json::json!({"reasoning_config": {"effort": "high"}});
    let sent = |model: &str| direct_provider_body("reka", model, Some(&extra));
    // Fixture model ids unique to this test: the record is process-wide.
    record_reka_reasoning_levels("fixture-reka-no-levels", &[]);
    record_reka_reasoning_levels("fixture-reka-unknown-levels", &["turbo"]);
    record_reka_reasoning_levels("fixture-reka-levels", &["low", "high"]);
    assert!(sent("fixture-reka-no-levels").get("reasoning_effort").is_none());
    assert!(sent("fixture-reka-no-levels").get("reasoning").is_none());
    assert!(sent("fixture-reka-unknown-levels")
        .get("reasoning_effort")
        .is_none());
    assert_eq!(sent("fixture-reka-levels")["reasoning_effort"], "high");
    // A later listing that declares levels lifts the rule.
    record_reka_reasoning_levels("fixture-reka-unknown-levels", &["none"]);
    assert_eq!(sent("fixture-reka-unknown-levels")["reasoning_effort"], "high");
    // DeepInfra never consults Reka's record.
    let deepinfra = direct_provider_body("deepinfra", "fixture-reka-no-levels", Some(&extra));
    assert_eq!(deepinfra["reasoning_effort"], "high");
}
