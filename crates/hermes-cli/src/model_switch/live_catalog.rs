fn is_local_openai_compatible_provider(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "ollama-local"
            | "llama-cpp"
            | "vllm"
            | "mlx"
            | "apple-ane"
            | "sglang"
            | "tgi"
            | "lmstudio"
            | "lmdeploy"
            | "localai"
            | "koboldcpp"
            | "text-generation-webui"
            | "tabbyapi"
    )
}

fn local_provider_default_base_url(provider: &str) -> Option<&'static str> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "ollama-local" => Some(OLLAMA_LOCAL_DEFAULT_BASE_URL),
        "llama-cpp" => Some(LLAMA_CPP_DEFAULT_BASE_URL),
        "vllm" => Some(VLLM_DEFAULT_BASE_URL),
        "mlx" => Some(MLX_DEFAULT_BASE_URL),
        "apple-ane" => Some(APPLE_ANE_DEFAULT_BASE_URL),
        "sglang" => Some(SGLANG_DEFAULT_BASE_URL),
        "tgi" => Some(TGI_DEFAULT_BASE_URL),
        "lmstudio" => Some(LMSTUDIO_DEFAULT_BASE_URL),
        "lmdeploy" => Some(LMDEPLOY_DEFAULT_BASE_URL),
        "localai" => Some(LOCALAI_DEFAULT_BASE_URL),
        "koboldcpp" => Some(KOBOLDCPP_DEFAULT_BASE_URL),
        "text-generation-webui" => Some(TEXT_GENERATION_WEBUI_DEFAULT_BASE_URL),
        "tabbyapi" => Some(TABBYAPI_DEFAULT_BASE_URL),
        _ => None,
    }
}

fn local_provider_base_url_env_var(provider: &str) -> Option<&'static str> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "ollama-local" => Some("OLLAMA_BASE_URL"),
        "llama-cpp" => Some("LLAMA_CPP_BASE_URL"),
        "vllm" => Some("VLLM_BASE_URL"),
        "mlx" => Some("MLX_BASE_URL"),
        "apple-ane" => Some("APPLE_ANE_BASE_URL"),
        "sglang" => Some("SGLANG_BASE_URL"),
        "tgi" => Some("TGI_BASE_URL"),
        "lmstudio" => Some("LMSTUDIO_BASE_URL"),
        "lmdeploy" => Some("LMDEPLOY_BASE_URL"),
        "localai" => Some("LOCALAI_BASE_URL"),
        "koboldcpp" => Some("KOBOLDCPP_BASE_URL"),
        "text-generation-webui" => Some("TEXT_GENERATION_WEBUI_BASE_URL"),
        "tabbyapi" => Some("TABBYAPI_BASE_URL"),
        _ => None,
    }
}

fn local_provider_api_key(provider: &str) -> Option<String> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "ollama-local" => std::env::var("OLLAMA_LOCAL_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("OLLAMA_API_KEY").ok())
            .filter(|v| !v.trim().is_empty()),
        "llama-cpp" => std::env::var("LLAMA_CPP_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "vllm" => std::env::var("VLLM_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "mlx" => std::env::var("MLX_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "apple-ane" => std::env::var("APPLE_ANE_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "sglang" => std::env::var("SGLANG_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "tgi" => std::env::var("TGI_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "lmstudio" => std::env::var("LMSTUDIO_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "lmdeploy" => std::env::var("LMDEPLOY_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "localai" => std::env::var("LOCALAI_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "koboldcpp" => std::env::var("KOBOLDCPP_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "text-generation-webui" => std::env::var("TEXT_GENERATION_WEBUI_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "tabbyapi" => std::env::var("TABBYAPI_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        _ => None,
    }
}

fn local_provider_resolved_base_url(provider: &str) -> Option<String> {
    local_provider_base_url_env_var(provider)
        .and_then(|name| std::env::var(name).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| local_provider_default_base_url(provider).map(ToString::to_string))
}

fn parse_boolish_env(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_ascii_lowercase())
        .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "yes" | "on"))
}

fn huggingface_live_catalog_disabled() -> bool {
    parse_boolish_env("HERMES_HF_CATALOG_DISABLE_LIVE")
}

fn huggingface_catalog_limit() -> usize {
    std::env::var("HERMES_HF_CATALOG_LIMIT")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .map(|v| v.clamp(10, 500))
        .unwrap_or(120)
}

fn resolve_huggingface_catalog_endpoint_and_token() -> (String, Option<String>) {
    let base_url = std::env::var("HF_BASE_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("HUGGINGFACE_BASE_URL").ok())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| HUGGINGFACE_ROUTER_DEFAULT_BASE_URL.to_string());
    let token = std::env::var("HF_TOKEN")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("HUGGINGFACE_API_KEY").ok())
        .filter(|v| !v.trim().is_empty());
    (base_url, token)
}

/// A direct provider's catalogue endpoint: its base URL variable, default base
/// URL and API key variables. Upstream's CoreWeave profile declares no base URL
/// variable.
type CatalogEndpoint = (Option<&'static str>, &'static str, &'static [&'static str]);

fn openai_compatible_catalog_endpoint(provider: &str) -> Option<CatalogEndpoint> {
    let endpoint: CatalogEndpoint = match provider {
        "gmi" => (
            Some("GMI_BASE_URL"),
            "https://api.gmi-serving.com/v1",
            &["GMI_API_KEY"],
        ),
        "arcee" => (
            Some("ARCEE_BASE_URL"),
            "https://api.arcee.ai/api/v1",
            &["ARCEEAI_API_KEY", "ARCEE_API_KEY"],
        ),
        "deepinfra" => (
            Some("DEEPINFRA_BASE_URL"),
            "https://api.deepinfra.com/v1/openai",
            &["DEEPINFRA_API_KEY"],
        ),
        "upstage" => (
            Some("UPSTAGE_BASE_URL"),
            "https://api.upstage.ai/v1",
            &["UPSTAGE_API_KEY"],
        ),
        "coreweave" => (
            None,
            "https://api.inference.wandb.ai/v1",
            &["COREWEAVE_API_KEY"],
        ),
        "together" => (
            Some("TOGETHER_BASE_URL"),
            "https://api.together.ai/v1",
            &["TOGETHER_API_KEY"],
        ),
        "reka" => (
            Some("REKA_BASE_URL"),
            "https://api.reka.ai/v1",
            &["REKA_API_KEY"],
        ),
        "bf16" => (
            Some("BF16_BASE_URL"),
            "https://api.bf16.ai/v1",
            &["BF16_API_KEY"],
        ),
        "xiaomi" => (
            Some("XIAOMI_BASE_URL"),
            "https://api.xiaomimimo.com/v1",
            &["XIAOMI_API_KEY"],
        ),
        "tencent-tokenhub" => (
            Some("TOKENHUB_BASE_URL"),
            "https://tokenhub.tencentmaas.com/v1",
            &["TOKENHUB_API_KEY"],
        ),
        _ => return None,
    };
    Some(endpoint)
}

const CATALOG_HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const CATALOG_HTTP_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const METADATA_IPV6: [std::net::Ipv6Addr; 3] = [
    std::net::Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254),
    std::net::Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0023),
    std::net::Ipv6Addr::new(0xfd20, 0x00ce, 0, 0, 0, 0, 0, 0x0254),
];

fn build_catalog_http_client(timeout: std::time::Duration) -> reqwest::Result<reqwest::Client> {
    let builder = reqwest::Client::builder()
        .connect_timeout(CATALOG_HTTP_CONNECT_TIMEOUT.min(timeout))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none());
    #[cfg(test)]
    let builder = builder.no_proxy();
    builder.build()
}

fn catalog_http_client() -> Option<&'static reqwest::Client> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::Client>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| build_catalog_http_client(CATALOG_HTTP_TIMEOUT).ok())
        .as_ref()
}

fn is_safe_remote_catalog_base_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|parsed| parsed.scheme() == "https")
        && hermes_tools::tools::url_safety::is_safe_url(url)
}

fn is_loopback_catalog_base_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") || host.eq_ignore_ascii_case("localhost.") {
        return true;
    }
    let bare_host = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    match bare_host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback(),
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.to_ipv4().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

fn is_private_lan_catalog_base_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let bare_host = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    match bare_host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_private(),
        Ok(std::net::IpAddr::V6(ip)) => {
            (ip.segments()[0] & 0xfe00) == 0xfc00 && !METADATA_IPV6.contains(&ip)
        }
        Err(_) => false,
    }
}

fn is_safe_configured_catalog_base_url(catalog_provider: &str, base_url: &str) -> bool {
    if is_safe_remote_catalog_base_url(base_url) {
        return true;
    }
    if is_local_openai_compatible_provider(catalog_provider) {
        return is_loopback_catalog_base_url(base_url)
            || is_private_lan_catalog_base_url(base_url);
    }
    let is_remote_builtin = curated_provider_slugs()
        .iter()
        .any(|slug| slug.eq_ignore_ascii_case(catalog_provider));
    !is_remote_builtin && is_loopback_catalog_base_url(base_url)
}

fn openai_compatible_catalog_credentials(provider: &str) -> Option<(String, String)> {
    let (base_env, default_base, key_envs) = openai_compatible_catalog_endpoint(provider)?;
    let token = key_envs.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })?;
    let base_url = match base_env
        .and_then(|name| std::env::var(name).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        Some(override_url) => {
            if !is_safe_remote_catalog_base_url(&override_url) {
                return None;
            }
            override_url
        }
        None => default_base.to_string(),
    };
    Some((base_url, token))
}

/// Providers ported from upstream catalogue plugins. Their listings send no
/// query, keep model ids exactly as listed, and Together's carries its
/// plugin's User-Agent.
fn is_catalogue_plugin_provider(provider: &str) -> bool {
    matches!(provider, "coreweave" | "together" | "reka" | "bf16")
}

fn openai_compatible_models_url(provider: &str, base_url: &str) -> String {
    let base_url = base_url.trim_end_matches('/');
    if is_catalogue_plugin_provider(provider) {
        format!("{base_url}/models")
    } else {
        format!("{base_url}/models?output_modalities=all")
    }
}

fn openai_compatible_catalog_request_with_client(
    client: &reqwest::Client,
    provider: &str,
    base_url: &str,
    api_key: Option<&str>,
) -> reqwest::RequestBuilder {
    let mut request = client.get(openai_compatible_models_url(provider, base_url));
    if provider == "together" {
        request = request.header(
            "User-Agent",
            hermes_agent::provider_profiles::TOGETHER_USER_AGENT,
        );
    }
    if let Some(key) = api_key.map(str::trim).filter(|v| !v.is_empty()) {
        request = request.bearer_auth(key);
    }
    request
}

/// The `/models` request for `provider`'s catalogue.
fn openai_compatible_catalog_request(
    provider: &str,
    base_url: &str,
    api_key: Option<&str>,
) -> Option<reqwest::RequestBuilder> {
    catalog_http_client().map(|client| {
        openai_compatible_catalog_request_with_client(client, provider, base_url, api_key)
    })
}

/// `provider` selects the rows its picker keeps (see [`catalog_model_ids`]).
async fn fetch_openai_compatible_live_models(
    provider: &str,
    base_url: &str,
    api_key: Option<&str>,
) -> Vec<String> {
    if cfg!(test) {
        return Vec::new();
    }
    let Some(request) = openai_compatible_catalog_request(provider, base_url, api_key) else {
        return Vec::new();
    };
    fetch_model_catalog_ids(provider, request).await
}

async fn fetch_model_catalog_ids(provider: &str, request: reqwest::RequestBuilder) -> Vec<String> {
    let response = match request.send().await {
        Ok(resp) => resp,
        Err(_) => return Vec::new(),
    };
    if !response.status().is_success() {
        return Vec::new();
    }
    let payload: Value = match response.json().await {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    catalog_model_ids(provider, &payload)
}

/// The model ids a `/models` payload (`{"data": [...]}` or a bare array) offers
/// `provider`'s picker, without repeats. Together keeps only chat models (a row
/// without a `type` counts as chat) and Reka only models that can run an agent
/// turn, with its preferred models first. The catalogue plugin providers keep
/// ids exactly as listed; other providers' ids are trimmed and de-duplicated
/// ignoring case. A Reka listing also records each model's declared reasoning
/// levels for its requests.
fn catalog_model_ids(provider: &str, payload: &Value) -> Vec<String> {
    let rows = match payload {
        Value::Array(rows) => rows.as_slice(),
        _ => payload
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default(),
    };
    let exact = is_catalogue_plugin_provider(provider);
    let keep = |row: &&Value| match provider {
        "together" => match row.get("type") {
            None | Some(Value::Null) => true,
            Some(kind) => matches!(kind.as_str(), Some("chat" | "")),
        },
        "reka" => reka_agent_capable(row),
        _ => true,
    };
    let mut models: Vec<String> = rows
        .iter()
        .filter(keep)
        .filter_map(|row| row.get("id").and_then(Value::as_str))
        .map(|id| if exact { id } else { id.trim() })
        .filter(|id| !id.is_empty())
        .map(ToString::to_string)
        .collect();
    if provider == "reka" {
        // Requests read each model's declared reasoning levels; reversed, so
        // a repeated id keeps its first row's levels, as upstream.
        for row in rows.iter().rev().filter(|row| reka_agent_capable(row)) {
            if let (Some(id), Some(levels)) = (
                row.get("id").and_then(Value::as_str),
                row.get("reasoning_efforts").and_then(Value::as_array),
            ) {
                let levels: Vec<&str> = levels.iter().filter_map(Value::as_str).collect();
                hermes_agent::provider_profiles::record_reka_reasoning_levels(id, &levels);
            }
        }
        // Reka's bundled models lead in their own order (upstream's picker
        // order); a stable sort keeps the listing's order for the rest.
        let preferred = provider_curated_models("reka");
        models.sort_by_key(|id| {
            preferred
                .iter()
                .position(|model| *model == id.as_str())
                .unwrap_or(preferred.len())
        });
    }
    let mut seen = HashSet::new();
    models.retain(|model| {
        seen.insert(if exact {
            model.clone()
        } else {
            model.to_ascii_lowercase()
        })
    });
    models
}

/// Upstream Reka plugin's `agent_capable`: an exact, well-formed id, not marked
/// unready, text output when outputs are listed, a whole-number context of at
/// least 64,000 tokens and declared tool support. A field the row leaves out
/// counts as undeclared, never as support.
fn reka_agent_capable(row: &Value) -> bool {
    const MINIMUM_CONTEXT: u64 = 64_000;
    let strings = |field: &str| -> Vec<&str> {
        row.get(field)
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    };
    let well_formed_id = row.get("id").and_then(Value::as_str).is_some_and(|id| {
        (1..=128).contains(&id.chars().count())
            && id
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
    });
    let outputs = strings("output_modalities");
    well_formed_id
        && row.get("is_ready") != Some(&Value::Bool(false))
        && (outputs.is_empty() || outputs.contains(&"text"))
        && row
            .get("context_length")
            .and_then(Value::as_u64)
            .is_some_and(|context| context >= MINIMUM_CONTEXT)
        && strings("supported_features").contains(&"tools")
}

async fn resolve_nous_catalog_endpoint_and_token() -> Option<(String, String)> {
    if let Some(creds) = crate::auth::resolve_nous_runtime_credentials(
        false,
        true,
        crate::auth::NOUS_ACCESS_TOKEN_REFRESH_SKEW_SECONDS,
        crate::auth::DEFAULT_NOUS_AGENT_KEY_MIN_TTL_SECONDS,
    )
    .await
    .ok()
    .filter(|creds| !creds.api_key.trim().is_empty())
    {
        return Some((creds.base_url, creds.api_key));
    }
    let auth_state = crate::auth::read_provider_auth_state("nous").ok().flatten();
    let token = std::env::var("NOUS_API_KEY")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            auth_state.as_ref().and_then(|state| {
                state
                    .get("agent_key")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
        })
        .or_else(|| {
            auth_state.as_ref().and_then(|state| {
                state
                    .get("access_token")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
        })?;

    let base_url = std::env::var("NOUS_INFERENCE_BASE_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            auth_state.as_ref().and_then(|state| {
                state
                    .get("inference_base_url")
                    .and_then(Value::as_str)
                    .and_then(hermes_core::nous_urls::trusted_nous_inference_url)
            })
        })
        .unwrap_or_else(|| NOUS_DEFAULT_INFERENCE_BASE_URL.to_string());
    Some((base_url, token))
}

async fn fetch_nous_live_models() -> Vec<String> {
    if cfg!(test) {
        return Vec::new();
    }
    let Some((base_url, token)) = resolve_nous_catalog_endpoint_and_token().await else {
        return Vec::new();
    };
    let Some(client) = catalog_http_client() else {
        return Vec::new();
    };
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    fetch_model_catalog_ids("nous", client.get(url).bearer_auth(token)).await
}

#[cfg(test)]
#[path = "live_catalog_tests.rs"]
mod live_catalog_tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "live_catalog_coverage_gen.rs"]
mod coverage_gen_model_switch_live_catalog;
