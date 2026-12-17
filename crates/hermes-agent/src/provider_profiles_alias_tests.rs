use super::{
    canonical_store_provider_id, normalize_runtime_provider_name, provider_base_url_from_env,
    CANONICAL_STORE_PROVIDER_IDS,
};
use hermes_core::providers::{canonical_provider_id, OAUTH_CAPABLE_PROVIDERS};

struct ScopedEnv {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl ScopedEnv {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for ScopedEnv {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

#[test]
fn canonical_store_provider_id_matches_admitted_aliases_with_canonical_parity() {
    assert_eq!(CANONICAL_STORE_PROVIDER_IDS, OAUTH_CAPABLE_PROVIDERS);
    let cases = [
        ("openai", "openai"),
        (" OpenAI ", "openai"),
        ("openai-codex", "openai-codex"),
        ("codex", "openai-codex"),
        ("\tCODEX\n", "openai-codex"),
        ("nous", "nous"),
        (" NOUS ", "nous"),
        ("qwen-oauth", "qwen-oauth"),
        ("qwen-cli", "qwen-oauth"),
        (" Qwen-CLI ", "qwen-oauth"),
        ("qwen-portal", "qwen-oauth"),
        ("\tQWEN-PORTAL\n", "qwen-oauth"),
        ("anthropic", "anthropic"),
        ("claude", "anthropic"),
        ("claude-code", "anthropic"),
        (" Claude-Code ", "anthropic"),
        ("google-gemini-cli", "google-gemini-cli"),
        ("gemini-cli", "google-gemini-cli"),
        (" Gemini-CLI ", "google-gemini-cli"),
        ("gemini-oauth", "google-gemini-cli"),
        (" GEMINI-OAUTH ", "google-gemini-cli"),
    ];
    for (raw, expected) in cases {
        assert!(OAUTH_CAPABLE_PROVIDERS.contains(&expected), "{expected}");
        assert_eq!(canonical_store_provider_id(raw), Some(expected), "{raw}");
        assert_eq!(normalize_runtime_provider_name(raw), expected, "{raw}");
        assert_eq!(canonical_provider_id(raw), expected, "{raw}");
    }
}

#[test]
fn canonical_store_provider_id_rejects_non_oauth_and_profile_only_spellings() {
    let cases = [
        ("qwen", "qwen"),
        (" QWEN ", "qwen"),
        ("alibaba", "qwen"),
        ("alibaba-coding-plan", "qwen"),
        ("gemini", "gemini"),
        (" Gemini ", "gemini"),
        ("google", "gemini"),
        ("google-gemini", "gemini"),
        ("google-ai-studio", "gemini"),
        ("nous-api", "nous-api"),
        (" NOUS-API ", "nous-api"),
        ("nous_api", "nous-api"),
        ("nousapi", "nous-api"),
        ("nous-portal-api", "nous-api"),
        ("nous-portal", "nous-portal"),
        ("openrouter", "openrouter"),
        ("unknown-provider", "unknown-provider"),
        ("", ""),
        ("  \t\n ", ""),
    ];
    for (raw, expected_runtime) in cases {
        assert_eq!(canonical_store_provider_id(raw), None, "{raw}");
        assert_eq!(
            normalize_runtime_provider_name(raw),
            expected_runtime,
            "{raw}"
        );
    }
}

#[test]
fn provider_base_url_from_env_separates_qwen_oauth_and_dashscope_aliases() {
    let _lock = crate::agent_loop::tests::env_test_lock();
    let _qwen_oauth = ScopedEnv::set("HERMES_QWEN_BASE_URL", "https://qwen-oauth.example/v1");
    let _dashscope = ScopedEnv::set("DASHSCOPE_BASE_URL", "https://dashscope.example/v1");

    for (raw, expected) in [
        ("qwen-oauth", "https://qwen-oauth.example/v1"),
        ("qwen-cli", "https://qwen-oauth.example/v1"),
        (" Qwen-CLI ", "https://qwen-oauth.example/v1"),
        ("qwen-portal", "https://qwen-oauth.example/v1"),
        ("\tQWEN-PORTAL\n", "https://qwen-oauth.example/v1"),
        ("qwen", "https://dashscope.example/v1"),
        (" QWEN ", "https://dashscope.example/v1"),
        ("alibaba", "https://dashscope.example/v1"),
        ("alibaba-coding-plan", "https://dashscope.example/v1"),
    ] {
        assert_eq!(
            provider_base_url_from_env(raw).as_deref(),
            Some(expected),
            "{raw}"
        );
    }

    let _blank_oauth = ScopedEnv::set("HERMES_QWEN_BASE_URL", "  \t ");
    for raw in ["qwen-oauth", "qwen-cli", "qwen-portal"] {
        assert_eq!(provider_base_url_from_env(raw), None, "{raw}");
    }
    assert_eq!(
        provider_base_url_from_env("qwen").as_deref(),
        Some("https://dashscope.example/v1")
    );
    let _blank_dashscope = ScopedEnv::set("DASHSCOPE_BASE_URL", "");
    for raw in ["qwen", "alibaba"] {
        assert_eq!(provider_base_url_from_env(raw), None, "{raw}");
    }
}

#[test]
fn provider_base_url_from_env_separates_gemini_oauth_and_api_key_aliases() {
    let _lock = crate::agent_loop::tests::env_test_lock();
    let _gemini_oauth = ScopedEnv::set("HERMES_GEMINI_BASE_URL", "https://gemini-oauth.example/v1");
    let _gemini_api = ScopedEnv::set("GEMINI_BASE_URL", "https://gemini-api.example/v1");

    for (raw, expected) in [
        ("google-gemini-cli", "https://gemini-oauth.example/v1"),
        ("gemini-cli", "https://gemini-oauth.example/v1"),
        (" Gemini-CLI ", "https://gemini-oauth.example/v1"),
        ("gemini-oauth", "https://gemini-oauth.example/v1"),
        ("\tGEMINI-OAUTH\n", "https://gemini-oauth.example/v1"),
        ("gemini", "https://gemini-api.example/v1"),
        (" GEMINI ", "https://gemini-api.example/v1"),
        ("google", "https://gemini-api.example/v1"),
        ("google-gemini", "https://gemini-api.example/v1"),
        ("google-ai-studio", "https://gemini-api.example/v1"),
    ] {
        assert_eq!(
            provider_base_url_from_env(raw).as_deref(),
            Some(expected),
            "{raw}"
        );
    }

    let _blank_oauth = ScopedEnv::set("HERMES_GEMINI_BASE_URL", "   ");
    for raw in ["google-gemini-cli", "gemini-cli", "gemini-oauth"] {
        assert_eq!(provider_base_url_from_env(raw), None, "{raw}");
    }
    assert_eq!(
        provider_base_url_from_env("gemini").as_deref(),
        Some("https://gemini-api.example/v1")
    );
    let _blank_api = ScopedEnv::set("GEMINI_BASE_URL", "\t");
    for raw in ["gemini", "google"] {
        assert_eq!(provider_base_url_from_env(raw), None, "{raw}");
    }
}

#[test]
fn catalogue_plugin_providers_resolve_endpoints_and_base_url_overrides() {
    use super::{
        provider_default_base_url, BF16_BASE_URL, COREWEAVE_BASE_URL, REKA_BASE_URL,
        TOGETHER_BASE_URL,
    };
    for (raw, canonical, default_url) in [
        ("coreweave", "coreweave", COREWEAVE_BASE_URL),
        ("together", "together", TOGETHER_BASE_URL),
        ("together-ai", "together", TOGETHER_BASE_URL),
        (" TogetherAI ", "together", TOGETHER_BASE_URL),
        ("reka", "reka", REKA_BASE_URL),
        ("reka-ai", "reka", REKA_BASE_URL),
        ("bf16", "bf16", BF16_BASE_URL),
        ("bf16.ai", "bf16", BF16_BASE_URL),
        (" BF16-AI ", "bf16", BF16_BASE_URL),
    ] {
        assert_eq!(normalize_runtime_provider_name(raw), canonical, "{raw}");
        assert_eq!(provider_default_base_url(raw), Some(default_url), "{raw}");
    }
    // Read under the lock, assert after releasing it, so a failure cannot
    // poison the lock for other tests.
    let raws = [
        "together",
        "togetherai",
        "reka-ai",
        "bf16",
        "bf16.ai",
        "coreweave",
    ];
    let read = {
        let _lock = crate::agent_loop::tests::env_test_lock();
        let _together = ScopedEnv::set("TOGETHER_BASE_URL", " https://together.example/v1 ");
        let _reka = ScopedEnv::set("REKA_BASE_URL", "https://reka.example/v1");
        let _bf16 = ScopedEnv::set("BF16_BASE_URL", " https://bf16.example/v1 ");
        raws.map(provider_base_url_from_env)
    };
    assert_eq!(
        read,
        [
            Some("https://together.example/v1".to_string()),
            Some("https://together.example/v1".to_string()),
            Some("https://reka.example/v1".to_string()),
            Some("https://bf16.example/v1".to_string()),
            Some("https://bf16.example/v1".to_string()),
            // Upstream's CoreWeave profile declares no base URL variable.
            None,
        ]
    );
}
