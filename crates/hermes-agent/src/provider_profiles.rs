//! Rust-native request-profile contracts for OpenAI-compatible providers.
//!
//! Upstream Python keeps this behavior in provider plugin profiles. Reformed Agent
//! runs the loop in Rust, so the request-shaping contracts live here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use hmac::{Hmac, Mac};
use serde_json::{Map, Value};
use sha2::Sha256;

use crate::local_backends;

static HYDRATED_OAUTH_ENV_TOKENS: Mutex<BTreeMap<String, [u8; 32]>> = Mutex::new(BTreeMap::new());
static OAUTH_FINGERPRINT_KEY: OnceLock<[u8; 32]> = OnceLock::new();
/// Reka models whose latest listing in this process declared no reasoning
/// level Reka recognises; upstream's Reka plugin sends them no
/// `reasoning_effort`.
static REKA_MODELS_WITHOUT_REASONING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Records the reasoning levels a Reka listing row declared for `model`. Only
/// rows that carry a `reasoning_efforts` list are recorded; a model never
/// recorded keeps the default.
pub fn record_reka_reasoning_levels(model: &str, levels: &[&str]) {
    let mut models = REKA_MODELS_WITHOUT_REASONING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if levels
        .iter()
        .any(|level| OPENAI_COMPAT_WIRE_EFFORTS.contains(level))
    {
        models.remove(model);
    } else {
        models.insert(model.to_string());
    }
}

/// Whether `model`'s latest Reka listing declared no recognised reasoning level.
pub fn reka_model_declares_no_reasoning(model: &str) -> bool {
    REKA_MODELS_WITHOUT_REASONING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(model)
}

/// Computes an ephemeral per-process keyed HMAC-SHA256 fingerprint for an
/// OAuth token so provenance maps never retain plaintext tokens or unsalted
/// hashes in memory.
pub(crate) fn oauth_token_fingerprint(token: &str) -> [u8; 32] {
    let key = OAUTH_FINGERPRINT_KEY.get_or_init(|| {
        let mut bytes = [0u8; 32];
        bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        bytes
    });
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts 32-byte key");
    mac.update(token.as_bytes());
    mac.finalize().into_bytes().into()
}

/// Records that `env_var` was hydrated in-process from the OAuth token store
/// with `token` (storing only its keyed HMAC-SHA256 fingerprint), so
/// provenance keeps `from_oauth_store = true` whilst externally set env vars
/// stay `false`.
pub fn record_hydrated_oauth_env_token(env_var: &str, token: &str) {
    let trimmed = token.trim();
    let mut map = HYDRATED_OAUTH_ENV_TOKENS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if trimmed.is_empty() {
        map.remove(env_var);
        return;
    }
    map.insert(env_var.to_string(), oauth_token_fingerprint(trimmed));
}

/// Records that `env_var` was hydrated in-process from the OAuth token store
/// at `store_path` for `provider`, preserving both env provenance and
/// store-issued token membership if another process rotates `store_path`
/// before the agent first reads it.
pub fn record_hydrated_oauth_env_token_for_store(
    env_var: &str,
    store_path: &Path,
    provider: &str,
    token: &str,
) {
    record_hydrated_oauth_env_token(env_var, token);
    if let Ok(canonical) = std::fs::canonicalize(store_path) {
        crate::agent_loop::AgentLoop::record_store_issued_oauth_token_for_provider(
            &canonical, provider, token,
        );
    }
}

pub(crate) fn is_hydrated_oauth_env_token(env_var: &str, token: &str) -> bool {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return false;
    }
    let fingerprint = oauth_token_fingerprint(trimmed);
    HYDRATED_OAUTH_ENV_TOKENS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(env_var)
        .is_some_and(|recorded| *recorded == fingerprint)
}

pub const NOUS_PRODUCT_TAG: &str = "product=hermes-agent";
pub const NOUS_CLIENT_TAG_PREFIX: &str = "client=hermes-client-v";
pub const KIMI_CODE_BASE_URL: &str = "https://api.kimi.com/coding/v1";
pub const KIMI_LEGACY_BASE_URL: &str = "https://api.moonshot.ai/v1";
pub const KIMI_CN_BASE_URL: &str = "https://api.moonshot.cn/v1";
pub const KIMI_CODE_USER_AGENT: &str = "KimiCLI/1.0";
pub const GEMINI_NATIVE_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const GEMINI_OPENAI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
pub const DEFAULT_NOUS_INFERENCE_URL: &str = "https://inference-api.nousresearch.com/v1";
pub const STEPFUN_BASE_URL: &str = "https://api.stepfun.ai/step_plan/v1";
pub const QWEN_BASE_URL: &str = "https://dashscope-intl.aliyuncs.com/compatible-mode/v1";
pub const ALIBABA_CODING_PLAN_BASE_URL: &str = "https://coding-intl.dashscope.aliyuncs.com/v1";
pub const GOOGLE_GEMINI_CLI_BASE_URL: &str = "cloudcode-pa://google";
pub const AI_GATEWAY_BASE_URL: &str = "https://ai-gateway.vercel.sh/v1";
pub const MINIMAX_CN_BASE_URL: &str = "https://api.minimaxi.com/anthropic";
pub const NOVITA_BASE_URL: &str = "https://api.novita.ai/openai/v1";
pub const XAI_BASE_URL: &str = "https://api.x.ai/v1";
pub const NVIDIA_BASE_URL: &str = "https://integrate.api.nvidia.com/v1";
pub const COPILOT_BASE_URL: &str = "https://api.githubcopilot.com";
pub const OPENCODE_GO_BASE_URL: &str = "https://opencode.ai/zen/go/v1";
pub const OPENCODE_ZEN_BASE_URL: &str = "https://opencode.ai/zen/v1";
pub const KILOCODE_BASE_URL: &str = "https://api.kilo.ai/api/gateway";
pub const HUGGINGFACE_BASE_URL: &str = "https://router.huggingface.co/v1";
pub const GMI_BASE_URL: &str = "https://api.gmi-serving.com/v1";
pub const XIAOMI_BASE_URL: &str = "https://api.xiaomimimo.com/v1";
pub const ZAI_BASE_URL: &str = "https://api.z.ai/api/paas/v4";
pub const ARCEE_BASE_URL: &str = "https://api.arcee.ai/api/v1";
pub const TENCENT_TOKENHUB_BASE_URL: &str = "https://tokenhub.tencentmaas.com/v1";
pub const OLLAMA_CLOUD_BASE_URL: &str = "https://ollama.com/v1";
pub const DEEPSEEK_BASE_URL: &str = "https://api.deepseek.com/v1";
pub const DEEPINFRA_BASE_URL: &str = "https://api.deepinfra.com/v1/openai";
pub const FIREWORKS_BASE_URL: &str = "https://api.fireworks.ai/inference/v1";
pub const UPSTAGE_BASE_URL: &str = "https://api.upstage.ai/v1";
pub const COREWEAVE_BASE_URL: &str = "https://api.inference.wandb.ai/v1";
pub const TOGETHER_BASE_URL: &str = "https://api.together.ai/v1";
pub const REKA_BASE_URL: &str = "https://api.reka.ai/v1";
pub const BF16_BASE_URL: &str = "https://api.bf16.ai/v1";
/// The User-Agent the upstream Together provider plugin sends.
pub const TOGETHER_USER_AGENT: &str = "HermesAgent (hermes-together-provider)";

pub fn is_kimi_code_base_url(base_url: &str) -> bool {
    base_url
        .trim()
        .to_ascii_lowercase()
        .contains("api.kimi.com")
}

pub fn is_native_gemini_base_url(base_url: &str) -> bool {
    let normalized = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    normalized.contains("generativelanguage.googleapis.com") && !normalized.contains("/openai")
}

pub fn gemini_openai_compatible_base_url(base_url: &str) -> String {
    if is_native_gemini_base_url(base_url) {
        format!("{}/openai", base_url.trim().trim_end_matches('/'))
    } else {
        base_url.trim().trim_end_matches('/').to_string()
    }
}

pub fn kimi_base_url_for_api_key(api_key: &str, legacy_default: &str) -> &'static str {
    if api_key.trim().starts_with("sk-kimi-") {
        KIMI_CODE_BASE_URL
    } else if legacy_default.trim().is_empty() {
        KIMI_LEGACY_BASE_URL
    } else if legacy_default.trim() == KIMI_CN_BASE_URL {
        KIMI_CN_BASE_URL
    } else {
        KIMI_LEGACY_BASE_URL
    }
}

pub fn canonical_provider_profile_id(provider: &str) -> Option<&'static str> {
    let normalized = provider.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }
    match normalized.as_str() {
        "nvidia" | "nvidia-nim" | "nim" | "build-nvidia" | "nemotron" => Some("nvidia"),
        "gmi" | "gmi-cloud" | "gmicloud" => Some("gmi"),
        "xai" | "grok" | "x-ai" | "x.ai" => Some("xai"),
        "kimi" | "moonshot" | "moonshot-ai" | "kimi-coding" => Some("kimi-coding"),
        "kimi-coding-cn" | "kimi-cn" | "moonshot-cn" => Some("kimi-coding-cn"),
        "openrouter" | "or" => Some("openrouter"),
        "minimax" | "mini-max" | "minimax-cn" | "minimax_cn" | "minimax-china"
        | "minimax-oauth" | "minimax_oauth" => Some("minimax"),
        "nous" | "nous-portal" | "nous-api" | "nous_api" | "nousapi" | "nous-portal-api" => {
            Some("nous")
        }
        "qwen" | "qwen-oauth" | "qwen-portal" | "qwen-cli" => Some("qwen-oauth"),
        "xiaomi" | "mimo" | "xiaomi-mimo" => Some("xiaomi"),
        "deepseek" => Some("deepseek"),
        "deepinfra" | "deep-infra" | "deepinfra-ai" => Some("deepinfra"),
        "fireworks" | "fireworks-ai" | "fw" => Some("fireworks"),
        "upstage" | "solar" => Some("upstage"),
        "coreweave" => Some("coreweave"),
        "together" | "together-ai" | "togetherai" => Some("together"),
        "reka" | "reka-ai" => Some("reka"),
        "bf16" | "bf16.ai" | "bf16-ai" => Some("bf16"),
        "custom"
        | "ollama"
        | "ollama-local"
        | "llama-cpp"
        | "llamafile"
        | "vllm"
        | "mlx"
        | "mlx-lm"
        | "apple-mlx"
        | "vmlx"
        | "omlx"
        | "mlx-vlm"
        | "mlxvlm"
        | "mlx-openai-server"
        | "apple-ane"
        | "sglang"
        | "tgi"
        | "lmstudio"
        | "lm-studio"
        | "lm_studio"
        | "lmdeploy"
        | "lm-deploy"
        | "localai"
        | "local-ai"
        | "koboldcpp"
        | "kobold-cpp"
        | "text-generation-webui"
        | "text-generation-web-ui"
        | "oobabooga"
        | "textgen-webui"
        | "tabbyapi"
        | "tabby-api"
        | "exllama"
        | "exllamav2" => Some("custom"),
        _ => None,
    }
}

pub fn default_max_tokens(profile: &str) -> Option<u32> {
    match canonical_provider_profile_id(profile)? {
        "nvidia" => Some(16_384),
        "kimi-coding" | "kimi-coding-cn" => Some(32_000),
        "qwen-oauth" => Some(65_536),
        "custom" => Some(65_536),
        _ => None,
    }
}

pub fn omit_temperature(profile: &str) -> bool {
    matches!(
        canonical_provider_profile_id(profile),
        Some("kimi-coding" | "kimi-coding-cn")
    )
}

pub fn supports_vision(profile: &str) -> bool {
    matches!(
        canonical_provider_profile_id(profile),
        Some("anthropic" | "nous" | "openrouter" | "qwen-oauth" | "xiaomi")
    )
}

pub fn supports_vision_tool_messages(profile: &str) -> bool {
    !matches!(
        canonical_provider_profile_id(profile),
        Some("xiaomi" | "reka")
    )
}

pub fn profile_auth_type(profile: &str) -> Option<&'static str> {
    match canonical_provider_profile_id(profile)? {
        "nous" => Some("oauth_device_code"),
        "qwen-oauth" => Some("oauth_external"),
        "nvidia" | "kimi-coding" | "kimi-coding-cn" | "openrouter" | "minimax" | "xiaomi"
        | "deepinfra" | "fireworks" | "upstage" | "coreweave" | "together" | "reka" | "bf16"
        | "custom" => Some("api_key"),
        _ => None,
    }
}

pub fn profile_base_url(profile: &str) -> Option<&'static str> {
    match canonical_provider_profile_id(profile)? {
        "nvidia" => Some("https://integrate.api.nvidia.com/v1"),
        "kimi-coding" => Some(KIMI_CODE_BASE_URL),
        "kimi-coding-cn" => Some(KIMI_CN_BASE_URL),
        "openrouter" => Some("https://openrouter.ai/api/v1"),
        "minimax" => Some("https://api.minimax.io/anthropic"),
        "nous" => Some("https://inference-api.nousresearch.com/v1"),
        "qwen-oauth" => Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1"),
        "xiaomi" => Some("https://api.xiaomimimo.com/v1"),
        "deepinfra" => Some(DEEPINFRA_BASE_URL),
        "fireworks" => Some(FIREWORKS_BASE_URL),
        "upstage" => Some(UPSTAGE_BASE_URL),
        "coreweave" => Some(COREWEAVE_BASE_URL),
        "together" => Some(TOGETHER_BASE_URL),
        "reka" => Some(REKA_BASE_URL),
        "bf16" => Some(BF16_BASE_URL),
        _ => None,
    }
}

pub(crate) const CANONICAL_STORE_PROVIDER_IDS: &[&str] = &[
    "openai",
    "anthropic",
    "nous",
    "openai-codex",
    "qwen-oauth",
    "google-gemini-cli",
];

fn canonical_store_provider_id_normalized(normalized: &str) -> Option<&'static str> {
    if !matches!(
        normalized,
        "openai"
            | "openai-codex"
            | "codex"
            | "nous"
            | "qwen-oauth"
            | "qwen-cli"
            | "qwen-portal"
            | "anthropic"
            | "claude"
            | "claude-code"
            | "google-gemini-cli"
            | "gemini-cli"
            | "gemini-oauth"
    ) {
        return None;
    }
    let canonical = hermes_core::providers::canonical_provider_id(normalized);
    CANONICAL_STORE_PROVIDER_IDS
        .iter()
        .copied()
        .find(|id| *id == canonical.as_str())
}

/// Canonical provider identifier for the local credential store, shared by
/// runtime provider normalization and store lookup/refresh.
pub fn canonical_store_provider_id(provider: &str) -> Option<&'static str> {
    let normalized = provider.trim().to_ascii_lowercase();
    canonical_store_provider_id_normalized(&normalized)
}

/// Canonical runtime name for a provider alias, shared by the primary provider
/// builder and the agent loop's runtime routes.
pub fn normalize_runtime_provider_name(provider: &str) -> String {
    let normalized = provider.trim().to_ascii_lowercase();
    if let Some(canonical) = canonical_store_provider_id_normalized(&normalized) {
        return canonical.to_string();
    }
    match normalized.as_str() {
        "mixture" | "mixture-of-agents" | "mixture_of_agents" => "moa".to_string(),
        "nous_api" | "nousapi" | "nous-portal-api" => "nous-api".to_string(),
        "google" | "google-gemini" | "google-ai-studio" => "gemini".to_string(),
        "google-vertex" | "vertex-ai" | "gcp-vertex" | "vertexai" => {
            crate::vertex::VERTEX_PROVIDER_ID.to_string()
        }
        "azure" | "azure-ai-foundry" | "azure_ai_foundry" => "azure-foundry".to_string(),
        "step" | "step-plan" => "stepfun".to_string(),
        "moonshot" | "kimi-coding" | "kimi-coding-cn" => "kimi".to_string(),
        "alibaba" | "alibaba-coding-plan" => "qwen".to_string(),
        "minimax-cn" => "minimax".to_string(),
        "novita-ai" | "novitaai" => "novita".to_string(),
        "glm" | "z-ai" | "z_ai" | "zhipu" => "zai".to_string(),
        "aigateway" | "vercel" => "ai-gateway".to_string(),
        "github-copilot" | "github-models" => "copilot".to_string(),
        "github-copilot-acp" | "copilot-acp-agent" => "copilot-acp".to_string(),
        "hf" | "hugging-face" | "huggingface-hub" => "huggingface".to_string(),
        "gmi-cloud" | "gmicloud" => "gmi".to_string(),
        "arcee-ai" | "arceeai" => "arcee".to_string(),
        "mimo" | "xiaomi-mimo" => "xiaomi".to_string(),
        "tencent" | "tokenhub" | "tencent-cloud" | "tencentmaas" => "tencent-tokenhub".to_string(),
        "aws" | "aws-bedrock" | "amazon-bedrock" | "amazon" => "bedrock".to_string(),
        "kilo" | "kilo-code" | "kilo-gateway" => "kilocode".to_string(),
        "opencode" | "opencode-zen" | "zen" => "opencode-zen".to_string(),
        "go" => "opencode-go".to_string(),
        local if local_backends::local_backend_spec(local).is_some() => {
            local_backends::local_backend_spec(local)
                .expect("local backend spec checked")
                .provider
                .to_string()
        }
        _ => hermes_core::providers::provider_for_alias(&normalized)
            .map_or(normalized, str::to_string),
    }
}

/// Base URL that the provider's environment variable selects, if set. The
/// primary provider builder and the agent loop's runtime routes both read it,
/// so a rerouted turn addresses the same endpoint as the primary.
pub fn provider_base_url_from_env(provider: &str) -> Option<String> {
    let raw_provider = provider.trim().to_ascii_lowercase();
    let normalized_provider = normalize_runtime_provider_name(raw_provider.as_str());
    if let Some(url) = local_backends::local_backend_base_url_from_env(raw_provider.as_str())
        .or_else(|| local_backends::local_backend_base_url_from_env(normalized_provider.as_str()))
    {
        return Some(url);
    }
    let env_var = match raw_provider.as_str() {
        "minimax-cn" | "minimax_cn" => "MINIMAX_CN_BASE_URL",
        _ => match normalized_provider.as_str() {
            "openai" => "OPENAI_BASE_URL",
            "openai-codex" | "codex" => "HERMES_OPENAI_CODEX_BASE_URL",
            "nous-api" => "NOUS_BASE_URL",
            "anthropic" => "ANTHROPIC_BASE_URL",
            "bedrock" => "BEDROCK_BASE_URL",
            "google-gemini-cli" => "HERMES_GEMINI_BASE_URL",
            "gemini" | "google" => "GEMINI_BASE_URL",
            "qwen" => "DASHSCOPE_BASE_URL",
            "qwen-oauth" => "HERMES_QWEN_BASE_URL",
            "stepfun" => "STEPFUN_BASE_URL",
            "ai-gateway" => "AI_GATEWAY_BASE_URL",
            "kimi" => "KIMI_BASE_URL",
            "minimax" => "MINIMAX_BASE_URL",
            "novita" => "NOVITA_BASE_URL",
            "xai" => "XAI_BASE_URL",
            "nvidia" => "NVIDIA_BASE_URL",
            "copilot" => "COPILOT_API_BASE_URL",
            "opencode-go" => "OPENCODE_GO_BASE_URL",
            "opencode-zen" => "OPENCODE_ZEN_BASE_URL",
            "kilocode" => "KILOCODE_BASE_URL",
            "huggingface" => "HF_BASE_URL",
            "gmi" => "GMI_BASE_URL",
            "xiaomi" => "XIAOMI_BASE_URL",
            "zai" => "GLM_BASE_URL",
            "arcee" => "ARCEE_BASE_URL",
            "deepinfra" => "DEEPINFRA_BASE_URL",
            "upstage" => "UPSTAGE_BASE_URL",
            "together" => "TOGETHER_BASE_URL",
            "reka" => "REKA_BASE_URL",
            "bf16" => "BF16_BASE_URL",
            "tencent-tokenhub" => "TOKENHUB_BASE_URL",
            "deepseek" => "DEEPSEEK_BASE_URL",
            _ => return None,
        },
    };
    std::env::var(env_var)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Default base URL for a provider with no configured or environment URL.
/// The primary provider builder and the agent loop's runtime routes share it,
/// so a route never falls back to another provider's host.
pub fn provider_default_base_url(provider: &str) -> Option<&'static str> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "openai-codex" | "codex" => Some(crate::provider::OPENAI_CODEX_BASE_URL),
        "nous-api" | "nous_api" | "nousapi" | "nous-portal-api" => Some(DEFAULT_NOUS_INFERENCE_URL),
        "google-gemini-cli" | "gemini-cli" | "gemini-oauth" => Some(GOOGLE_GEMINI_CLI_BASE_URL),
        "gemini" | "google" | "google-gemini" | "google-ai-studio" => Some(GEMINI_OPENAI_BASE_URL),
        "qwen" | "alibaba" => Some(QWEN_BASE_URL),
        "alibaba-coding-plan" => Some(ALIBABA_CODING_PLAN_BASE_URL),
        "stepfun" | "step" | "step-plan" => Some(STEPFUN_BASE_URL),
        "ai-gateway" | "aigateway" | "vercel" => Some(AI_GATEWAY_BASE_URL),
        "kimi-coding" => Some(KIMI_CODE_BASE_URL),
        "kimi" | "moonshot" => Some(KIMI_LEGACY_BASE_URL),
        "kimi-coding-cn" => Some(KIMI_CN_BASE_URL),
        "minimax-cn" | "minimax_cn" => Some(MINIMAX_CN_BASE_URL),
        "novita" | "novita-ai" | "novitaai" => Some(NOVITA_BASE_URL),
        "xai" => Some(XAI_BASE_URL),
        "nvidia" => Some(NVIDIA_BASE_URL),
        "copilot" | "github-copilot" | "github-models" => Some(COPILOT_BASE_URL),
        "opencode-go" => Some(OPENCODE_GO_BASE_URL),
        "opencode-zen" | "opencode" => Some(OPENCODE_ZEN_BASE_URL),
        "kilocode" | "kilo" => Some(KILOCODE_BASE_URL),
        "huggingface" | "hf" | "hugging-face" | "huggingface-hub" => Some(HUGGINGFACE_BASE_URL),
        "gmi" | "gmi-cloud" | "gmicloud" => Some(GMI_BASE_URL),
        "xiaomi" | "mimo" | "xiaomi-mimo" => Some(XIAOMI_BASE_URL),
        "zai" | "glm" | "z-ai" | "z_ai" | "zhipu" => Some(ZAI_BASE_URL),
        "arcee" | "arcee-ai" | "arceeai" => Some(ARCEE_BASE_URL),
        "deepinfra" | "deep-infra" | "deepinfra-ai" => Some(DEEPINFRA_BASE_URL),
        "fireworks" | "fireworks-ai" | "fw" => Some(FIREWORKS_BASE_URL),
        "upstage" | "solar" => Some(UPSTAGE_BASE_URL),
        "coreweave" => Some(COREWEAVE_BASE_URL),
        "together" | "together-ai" | "togetherai" => Some(TOGETHER_BASE_URL),
        "reka" | "reka-ai" => Some(REKA_BASE_URL),
        "bf16" | "bf16.ai" | "bf16-ai" => Some(BF16_BASE_URL),
        "tencent-tokenhub" | "tencent" | "tokenhub" | "tencent-cloud" | "tencentmaas" => {
            Some(TENCENT_TOKENHUB_BASE_URL)
        }
        "ollama-cloud" => Some(OLLAMA_CLOUD_BASE_URL),
        "deepseek" => Some(DEEPSEEK_BASE_URL),
        local if local_backends::local_backend_spec(local).is_some() => {
            local_backends::local_backend_default_base_url(local)
        }
        _ => None,
    }
}

/// A configured key: a literal, or a `${ENV}` reference to an environment variable.
fn resolve_api_key_literal_or_env_ref_with_source(
    value: &str,
    env_source: Option<&str>,
) -> Option<(String, bool)> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(env_ref) = trimmed.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        let val = std::env::var(env_ref)
            .ok()
            .filter(|v| !v.trim().is_empty())?;
        let hydrated = is_hydrated_oauth_env_token(env_ref, &val);
        return Some((val, hydrated));
    }
    let hydrated = env_source.is_some_and(|env_var| is_hydrated_oauth_env_token(env_var, trimmed));
    Some((trimmed.to_string(), hydrated))
}

pub fn resolve_api_key_literal_or_env_ref(value: &str) -> Option<String> {
    resolve_api_key_literal_or_env_ref_with_source(value, None).map(|(key, _)| key)
}

/// Resolve API key / token for a named LLM provider from well-known environment variables.
pub fn provider_api_key_from_env(provider: &str) -> Option<String> {
    provider_api_key_from_env_with_source(provider).map(|(key, _)| key)
}

fn provider_api_key_from_env_with_source(provider: &str) -> Option<(String, bool)> {
    let raw_provider = provider.trim().to_ascii_lowercase();
    let provider = normalize_runtime_provider_name(raw_provider.as_str());
    if let Some(api_key) = local_backends::local_backend_api_key_from_env(raw_provider.as_str())
        .or_else(|| local_backends::local_backend_api_key_from_env(provider.as_str()))
    {
        return Some((api_key, false));
    }
    if provider == "bedrock" {
        return Some((crate::bedrock::BEDROCK_AUTH_MARKER.to_string(), false));
    }
    hermes_core::providers::provider_api_key_env_vars(&raw_provider, &provider)
        .iter()
        .find_map(|env_var| {
            std::env::var(env_var)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(|val| {
                    let hydrated = is_hydrated_oauth_env_token(env_var, &val);
                    (val, hydrated)
                })
        })
}

/// Credential order shared by the primary provider builder and the agent
/// loop's runtime routes, so a route sends the credential the primary would:
/// the configured key, the configured key variable, the provider's environment
/// variables, then a stored OAuth token. Each step tries every name in
/// `provider_names` (the configured name, then its canonical runtime name).
pub fn resolve_provider_api_key(
    provider_names: &[&str],
    configured_api_key: Option<&str>,
    configured_api_key_env: Option<&str>,
    oauth_token: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    resolve_provider_api_key_with_source(
        provider_names,
        configured_api_key,
        configured_api_key_env,
        oauth_token,
    )
    .map(|(key, _)| key)
}

/// Same resolution order as [`resolve_provider_api_key`], also reporting
/// whether the credential came from the OAuth token store (`true`) or from an
/// explicit config/environment key (`false`).
pub fn resolve_provider_api_key_with_source(
    provider_names: &[&str],
    configured_api_key: Option<&str>,
    configured_api_key_env: Option<&str>,
    oauth_token: impl Fn(&str) -> Option<String>,
) -> Option<(String, bool)> {
    resolve_provider_api_key_with_env_source(
        provider_names,
        configured_api_key,
        None,
        configured_api_key_env,
        oauth_token,
    )
}

/// Same resolution order as [`resolve_provider_api_key_with_source`], also
/// consulting `configured_api_key_env_source` when config loading or env
/// bridges already expanded an environment variable into `configured_api_key`.
pub fn resolve_provider_api_key_with_env_source(
    provider_names: &[&str],
    configured_api_key: Option<&str>,
    configured_api_key_env_source: Option<&str>,
    configured_api_key_env: Option<&str>,
    oauth_token: impl Fn(&str) -> Option<String>,
) -> Option<(String, bool)> {
    configured_api_key
        .and_then(|key| {
            resolve_api_key_literal_or_env_ref_with_source(key, configured_api_key_env_source)
        })
        .or_else(|| {
            let env_name = configured_api_key_env
                .map(str::trim)
                .filter(|name| !name.is_empty())?;
            let val = std::env::var(env_name)
                .ok()
                .filter(|v| !v.trim().is_empty())?;
            let hydrated = is_hydrated_oauth_env_token(env_name, &val);
            Some((val, hydrated))
        })
        .or_else(|| {
            provider_names
                .iter()
                .find_map(|name| provider_api_key_from_env_with_source(name))
        })
        .or_else(|| {
            provider_names
                .iter()
                .find_map(|name| oauth_token(name))
                .map(|key| (key, true))
        })
}

pub fn hermes_client_tag() -> String {
    format!("{NOUS_CLIENT_TAG_PREFIX}{}", env!("CARGO_PKG_VERSION"))
}

pub fn nous_portal_tags() -> Value {
    Value::Array(vec![
        Value::String(NOUS_PRODUCT_TAG.to_string()),
        Value::String(hermes_client_tag()),
    ])
}

pub fn local_control_key_for_profile(profile: Option<&str>, key: &str) -> bool {
    if matches!(
        key,
        "provider_profile"
            | "supports_reasoning"
            | "reasoning_config"
            | "provider_preferences"
            | "openrouter_min_coding_score"
            | "supports_vision"
            | "session_id"
            | "qwen_session_metadata"
            | "ollama_num_ctx"
    ) {
        return true;
    }

    match profile.and_then(canonical_provider_profile_id) {
        Some(
            "kimi-coding" | "kimi-coding-cn" | "nous" | "openrouter" | "deepseek" | "deepinfra"
            | "fireworks" | "upstage" | "reka",
        ) => {
            matches!(key, "reasoning" | "reasoning_effort")
        }
        _ => false,
    }
}

pub fn clean_extra_body_for_profile(
    profile: Option<&str>,
    extra_body: Option<&Value>,
) -> Option<Value> {
    let Some(Value::Object(map)) = extra_body else {
        return extra_body.cloned();
    };
    let mut cleaned = Map::new();
    for (key, value) in map {
        if !local_control_key_for_profile(profile, key) {
            cleaned.insert(key.clone(), value.clone());
        }
    }
    Some(Value::Object(cleaned))
}

pub fn clean_extra_body_for_native_gemini(extra_body: Option<&Value>) -> Option<Value> {
    let Some(Value::Object(map)) = extra_body else {
        return None;
    };
    let mut cleaned = Map::new();
    for key in ["thinking_config", "thinkingConfig"] {
        if let Some(value) = map.get(key) {
            cleaned.insert(key.to_string(), value.clone());
        }
    }
    if cleaned.is_empty() {
        None
    } else {
        Some(Value::Object(cleaned))
    }
}

pub fn normalize_messages_for_profile(profile: Option<&str>, messages: &mut Value) {
    match profile.and_then(canonical_provider_profile_id) {
        Some("qwen-oauth") => normalize_qwen_messages(messages),
        Some("nvidia") => strip_nvidia_tool_message_fields(messages),
        _ => {}
    }
}

/// NVIDIA NIM refuses `name` and `tool_name` on tool messages (upstream `NvidiaProviderProfile`).
fn strip_nvidia_tool_message_fields(messages: &mut Value) {
    let Some(items) = messages.as_array_mut() else {
        return;
    };
    for obj in items.iter_mut().filter_map(Value::as_object_mut) {
        if obj.get("role").and_then(Value::as_str) == Some("tool") {
            obj.remove("name");
            obj.remove("tool_name");
        }
    }
}

fn normalize_qwen_messages(messages: &mut Value) {
    let Some(items) = messages.as_array_mut() else {
        return;
    };
    for item in items {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let is_system = obj
            .get("role")
            .and_then(Value::as_str)
            .is_some_and(|role| role.eq_ignore_ascii_case("system"));
        match obj.get_mut("content") {
            Some(Value::String(text)) => {
                let mut part = Map::new();
                part.insert("type".to_string(), Value::String("text".to_string()));
                part.insert("text".to_string(), Value::String(text.clone()));
                if is_system {
                    part.insert(
                        "cache_control".to_string(),
                        serde_json::json!({"type": "ephemeral"}),
                    );
                }
                *obj.get_mut("content").expect("content exists") =
                    Value::Array(vec![Value::Object(part)]);
            }
            Some(Value::Array(parts)) if is_system => {
                if let Some(last) = parts.last_mut().and_then(Value::as_object_mut) {
                    last.entry("cache_control".to_string())
                        .or_insert_with(|| serde_json::json!({"type": "ephemeral"}));
                }
            }
            _ => {}
        }
    }
}

pub fn apply_profile_to_body(
    profile: Option<&str>,
    body: &mut Value,
    effective_model: &str,
    base_url: &str,
    extra_body: Option<&Value>,
) {
    let Some(profile) = profile.and_then(canonical_provider_profile_id) else {
        return;
    };
    match profile {
        "kimi-coding" | "kimi-coding-cn" => apply_kimi_profile(body, extra_body),
        "minimax" => apply_minimax_profile(body, effective_model, base_url, extra_body),
        "openrouter" => apply_openrouter_profile(body, effective_model, extra_body),
        "nous" => apply_nous_profile(body, extra_body),
        "qwen-oauth" => apply_qwen_profile(body, extra_body),
        "deepseek" => apply_deepseek_profile(body, effective_model, extra_body),
        "custom" => apply_custom_profile(body, extra_body),
        // A Reka model that declares no reasoning levels is sent none.
        "reka" if reka_model_declares_no_reasoning(effective_model) => {}
        // Otherwise Reka's top-level `reasoning_effort` follows DeepInfra's rules.
        "deepinfra" | "reka" => apply_deepinfra_profile(body, extra_body),
        "fireworks" => apply_fireworks_profile(body, extra_body),
        "upstage" => apply_upstage_profile(body, effective_model, extra_body),
        "nvidia" => {}
        _ => {}
    }
}

pub fn extra_headers_for_profile(
    profile: Option<&str>,
    effective_model: &str,
    extra_body: Option<&Value>,
) -> Vec<(String, String)> {
    let Some("openrouter") = profile.and_then(canonical_provider_profile_id) else {
        return Vec::new();
    };
    let Some(session_id) = string_field(extra_body, "session_id") else {
        return Vec::new();
    };
    if is_grok_model(effective_model) {
        vec![("x-grok-conv-id".to_string(), session_id.to_string())]
    } else {
        Vec::new()
    }
}

fn apply_kimi_profile(body: &mut Value, extra_body: Option<&Value>) {
    remove_key(body, "temperature");
    remove_key(body, "reasoning");
    let reasoning = reasoning_config(extra_body);
    let enabled = reasoning
        .and_then(|cfg| cfg.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    body["thinking"] = serde_json::json!({
        "type": if enabled { "enabled" } else { "disabled" },
    });
    if enabled {
        let effort = reasoning
            .and_then(|cfg| cfg.get("effort"))
            .and_then(Value::as_str)
            .or_else(|| string_field(extra_body, "reasoning_effort"))
            .unwrap_or("medium");
        body["reasoning_effort"] = Value::String(effort.to_string());
    } else {
        remove_key(body, "reasoning_effort");
    }
}

/// Whether requests should keep an empty `reasoning_content` on assistant
/// messages: Kimi and DeepSeek thinking models expect it on every earlier
/// tool call, and other providers may refuse the field.
pub(crate) fn echoes_empty_reasoning(profile: Option<&str>, model: &str) -> bool {
    let kimi_profile = matches!(
        profile.and_then(canonical_provider_profile_id),
        Some("kimi-coding" | "kimi-coding-cn")
    );
    let id = model.rsplit('/').next().unwrap_or(model);
    kimi_profile || id.to_ascii_lowercase().starts_with("kimi") || is_deepseek_thinking_model(id)
}

/// DeepSeek V4 and later, and the legacy `deepseek-reasoner`, think unless a
/// request turns it off; V3 (`deepseek-chat`) has no thinking mode. The
/// model id is DeepSeek's own, as upstream matches it: a relay strips its
/// vendor prefix first.
pub(crate) fn is_deepseek_thinking_model(model: &str) -> bool {
    let model = model.trim().to_ascii_lowercase();
    (model.starts_with("deepseek-v") && !model.starts_with("deepseek-v3"))
        || model == "deepseek-reasoner"
}

/// DeepSeek's effort scale is low, medium, high and max: the levels above
/// high all become max, and any other level is left to the server default.
pub(crate) fn deepseek_reasoning_effort(effort: Option<&str>) -> Option<&'static str> {
    match effort?.trim().to_ascii_lowercase().as_str() {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "max" | "ultra" => Some("max"),
        _ => None,
    }
}

/// The native DeepSeek API (upstream's DeepSeek provider profile): thinking
/// models get `thinking` set explicitly, as the API's default of thinking on
/// otherwise starts the `reasoning_content` echo contract, and a mapped
/// top-level `reasoning_effort`. Other models keep the plain wire format.
fn apply_deepseek_profile(body: &mut Value, effective_model: &str, extra_body: Option<&Value>) {
    remove_key(body, "reasoning");
    remove_key(body, "reasoning_effort");
    if !is_deepseek_thinking_model(effective_model) {
        return;
    }
    let reasoning = reasoning_config(extra_body);
    let enabled = reasoning
        .and_then(|cfg| cfg.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    body["thinking"] = serde_json::json!({
        "type": if enabled { "enabled" } else { "disabled" },
    });
    if !enabled {
        return;
    }
    let effort = reasoning
        .and_then(|cfg| cfg.get("effort"))
        .and_then(Value::as_str)
        .or_else(|| string_field(extra_body, "reasoning_effort"));
    if let Some(mapped) = deepseek_reasoning_effort(effort) {
        body["reasoning_effort"] = Value::String(mapped.to_string());
    }
}

fn apply_minimax_profile(
    body: &mut Value,
    effective_model: &str,
    base_url: &str,
    extra_body: Option<&Value>,
) {
    if !is_minimax_global_openai_base_url(base_url)
        || !is_minimax_reasoning_split_model(effective_model)
    {
        return;
    }

    remove_key(body, "reasoning");
    body["reasoning_split"] = Value::Bool(true);
    let reasoning = reasoning_config(extra_body);
    let enabled = reasoning
        .and_then(|cfg| cfg.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    // M4 and M3.1-Flash always think and reject `disabled` with a 400.
    let disabled = !enabled && is_minimax_m3(effective_model);
    body["thinking"] = serde_json::json!({
        "type": if disabled { "disabled" } else { "adaptive" },
    });
}

fn apply_openrouter_profile(body: &mut Value, effective_model: &str, extra_body: Option<&Value>) {
    if let Some(preferences) = extra_body.and_then(|v| v.get("provider_preferences")) {
        body["provider"] = preferences.clone();
    }
    if let Some(session_id) = string_field(extra_body, "session_id") {
        body["session_id"] = Value::String(session_id.to_string());
    }
    if is_pareto_code_model(effective_model) {
        if let Some(score) = extra_body
            .and_then(|v| v.get("openrouter_min_coding_score"))
            .and_then(parse_score)
        {
            body["plugins"] =
                serde_json::json!([{"id": "pareto-router", "min_coding_score": score}]);
        }
    }

    let supports_reasoning = bool_field(extra_body, "supports_reasoning").unwrap_or(false);
    if openrouter_anthropic_reasoning_is_mandatory(effective_model) {
        remove_key(body, "reasoning");
        let reasoning = reasoning_config(extra_body);
        let enabled = reasoning
            .and_then(|cfg| cfg.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let effort = reasoning
            .and_then(|cfg| cfg.get("effort"))
            .and_then(Value::as_str)
            .or_else(|| string_field(extra_body, "reasoning_effort"))
            .map(str::trim)
            .filter(|v| !v.is_empty() && *v != "none");
        if enabled {
            if let Some(effort) = effort {
                body["verbosity"] = Value::String(effort.to_string());
            }
        }
    } else if let Some(reasoning) = reasoning_config(extra_body) {
        body["reasoning"] = reasoning.clone();
    } else if let Some(effort) = string_field(extra_body, "reasoning_effort") {
        body["reasoning"] = serde_json::json!({"enabled": true, "effort": effort});
    } else if supports_reasoning {
        body["reasoning"] = serde_json::json!({"enabled": true, "effort": "medium"});
    }
}

fn apply_nous_profile(body: &mut Value, extra_body: Option<&Value>) {
    body["tags"] = nous_portal_tags();

    let supports_reasoning = bool_field(extra_body, "supports_reasoning").unwrap_or(false);
    let reasoning = reasoning_config(extra_body);
    let enabled = reasoning
        .and_then(|cfg| cfg.get("enabled"))
        .and_then(Value::as_bool);

    match (supports_reasoning, reasoning, enabled) {
        (_, Some(_), Some(false)) => remove_key(body, "reasoning"),
        (true, Some(cfg), _) => body["reasoning"] = cfg.clone(),
        (true, None, _) => {
            if let Some(effort) = string_field(extra_body, "reasoning_effort") {
                body["reasoning"] = serde_json::json!({"effort": effort});
            }
        }
        _ => remove_key(body, "reasoning"),
    }
}

fn apply_qwen_profile(body: &mut Value, extra_body: Option<&Value>) {
    body["vl_high_resolution_images"] = Value::Bool(true);
    if let Some(metadata) = extra_body.and_then(|v| v.get("qwen_session_metadata")) {
        body["metadata"] = metadata.clone();
    }
}

fn apply_custom_profile(body: &mut Value, extra_body: Option<&Value>) {
    let Some(num_ctx) = extra_body
        .and_then(|v| v.get("ollama_num_ctx"))
        .and_then(|v| v.as_u64())
    else {
        return;
    };
    let options = body
        .as_object_mut()
        .expect("request body should be an object")
        .entry("options".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !options.is_object() {
        *options = Value::Object(Map::new());
    }
    options["num_ctx"] = Value::Number(num_ctx.into());
}

/// Hermes's effort ladder, weakest first (upstream `agent/reasoning_effort.py`).
const EFFORT_LADDER: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];
/// The widest OpenAI-compatible wire vocabulary.
const OPENAI_COMPAT_WIRE_EFFORTS: &[&str] =
    &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
const SOLAR_EFFORTS: &[&str] = &["low", "medium", "high"];

/// Upstream `clamp_effort`: a supported or unrecognised level passes through; a
/// recognised level the wire lacks becomes the nearest weaker supported level
/// other than `none`, or the weakest one when nothing is weaker.
pub(crate) fn clamp_effort(effort: &str, supported: &[&str]) -> String {
    let requested = effort.trim().to_ascii_lowercase();
    let Some(requested_idx) = EFFORT_LADDER.iter().position(|l| *l == requested) else {
        return requested;
    };
    if supported.contains(&requested.as_str()) {
        return requested;
    }
    let rank = |level: &&str| EFFORT_LADDER.iter().position(|l| l == level);
    let candidates = supported.iter().filter(|level| **level != "none");
    candidates
        .clone()
        .filter(|level| rank(level).is_some_and(|idx| idx < requested_idx))
        .max_by_key(|level| rank(level))
        .or_else(|| candidates.min_by_key(|level| rank(level)))
        .map_or(requested, |level| (*level).to_string())
}

/// The user's reasoning choice from the request's extra body: `Some(false)` when
/// reasoning is switched off, and the requested effort when one is set.
fn requested_reasoning(extra_body: Option<&Value>) -> (Option<bool>, Option<String>) {
    let config = reasoning_config(extra_body);
    let enabled = config
        .and_then(|cfg| cfg.get("enabled"))
        .and_then(Value::as_bool);
    let effort = config
        .and_then(|cfg| cfg.get("effort"))
        .and_then(Value::as_str)
        .or_else(|| string_field(extra_body, "reasoning_effort"))
        .map(|effort| effort.trim().to_ascii_lowercase())
        .filter(|effort| !effort.is_empty());
    (enabled, effort)
}

/// DeepInfra and Reka take a top-level `reasoning_effort`; `none` is the only off
/// switch, and an unset effort is omitted so each model keeps its own default.
fn apply_deepinfra_profile(body: &mut Value, extra_body: Option<&Value>) {
    remove_key(body, "reasoning");
    remove_key(body, "reasoning_effort");
    match requested_reasoning(extra_body) {
        (Some(false), _) => body["reasoning_effort"] = Value::String("none".to_string()),
        (_, Some(effort)) => {
            let clamped = clamp_effort(&effort, OPENAI_COMPAT_WIRE_EFFORTS);
            if OPENAI_COMPAT_WIRE_EFFORTS.contains(&clamped.as_str()) {
                body["reasoning_effort"] = Value::String(clamped);
            }
        }
        _ => {}
    }
}

/// Fireworks rejects a nested `reasoning` object; its control is a top-level
/// `reasoning_effort`, with `none` switching thinking off.
fn apply_fireworks_profile(body: &mut Value, extra_body: Option<&Value>) {
    remove_key(body, "reasoning");
    remove_key(body, "reasoning_effort");
    let config = reasoning_config(extra_body);
    if config
        .and_then(|cfg| cfg.get("enabled"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        body["reasoning_effort"] = Value::String("none".to_string());
        return;
    }
    // Upstream passes the effort through as written, with no clamping or case change.
    let effort = config
        .and_then(|cfg| cfg.get("effort"))
        .or_else(|| extra_body.and_then(|v| v.get("reasoning_effort")));
    if let Some(effort) = effort.filter(|effort| python_truthy(effort)) {
        body["reasoning_effort"] = effort.clone();
    }
}

/// Python's truth test for a JSON value, as upstream's `if effort` applies it.
fn python_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Upstage Solar defaults to reasoning off, which is wrong for an agent, so an
/// unset effort sends `medium`. `solar-mini` and `syn-pro` take no effort at all;
/// switching reasoning off, or `minimal`, leaves Solar's own default.
fn apply_upstage_profile(body: &mut Value, effective_model: &str, extra_body: Option<&Value>) {
    remove_key(body, "reasoning");
    remove_key(body, "reasoning_effort");
    let model = effective_model.trim().to_ascii_lowercase();
    if model.contains("syn-pro") || is_solar_mini(&model) {
        return;
    }
    let effort = match requested_reasoning(extra_body) {
        (Some(false), _) => return,
        (_, None) => "medium".to_string(),
        (_, Some(effort)) if effort == "minimal" => return,
        (_, Some(effort)) => {
            let clamped = clamp_effort(&effort, SOLAR_EFFORTS);
            if SOLAR_EFFORTS.contains(&clamped.as_str()) {
                clamped
            } else {
                "high".to_string()
            }
        }
    };
    body["reasoning_effort"] = Value::String(effort);
}

/// `solar-mini` alone or followed by a version separator (upstream's
/// `solar-mini(?:[-:.@]|$)`), so `solar-mini-250127` matches.
fn is_solar_mini(model: &str) -> bool {
    model.match_indices("solar-mini").any(|(idx, needle)| {
        model[idx + needle.len()..]
            .chars()
            .next()
            .is_none_or(|c| matches!(c, '-' | ':' | '.' | '@'))
    })
}

fn reasoning_config(extra_body: Option<&Value>) -> Option<&Value> {
    extra_body
        .and_then(|v| v.get("reasoning_config"))
        .or_else(|| extra_body.and_then(|v| v.get("reasoning")))
}

fn string_field<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a str> {
    value
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

fn bool_field(value: Option<&Value>, key: &str) -> Option<bool> {
    value.and_then(|v| v.get(key)).and_then(Value::as_bool)
}

fn parse_score(value: &Value) -> Option<f64> {
    let score = value
        .as_f64()
        .or_else(|| value.as_str().and_then(|v| v.trim().parse::<f64>().ok()))?;
    if (0.0..=1.0).contains(&score) {
        Some(score)
    } else {
        None
    }
}

fn is_grok_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower.starts_with("x-ai/grok")
        || lower.starts_with("xai/grok")
        || lower.starts_with("grok")
        || lower.contains("/grok")
}

fn is_minimax_global_openai_base_url(base_url: &str) -> bool {
    let normalized = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    normalized == "https://api.minimax.io/v1"
}

fn minimax_model_name(model: &str) -> String {
    let lower = model.trim().to_ascii_lowercase();
    lower.strip_prefix("minimax/").unwrap_or(&lower).to_string()
}

fn is_minimax_m3(model: &str) -> bool {
    minimax_model_name(model) == "minimax-m3"
}

fn is_minimax_reasoning_split_model(model: &str) -> bool {
    matches!(
        minimax_model_name(model).as_str(),
        "minimax-m3" | "minimax-m4" | "minimax-m3.1-flash"
    )
}

fn openrouter_anthropic_reasoning_is_mandatory(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    if !m.starts_with("anthropic/") && !m.starts_with("claude") && !m.contains("claude") {
        return false;
    }
    const OPTIONAL_SUBSTRINGS: &[&str] = &[
        "claude-3",
        "claude-opus-4-0",
        "claude-opus-4.0",
        "claude-opus-4-1",
        "claude-opus-4.1",
        "claude-sonnet-4-0",
        "claude-sonnet-4.0",
        "claude-opus-4-2025",
        "claude-sonnet-4-2025",
        "claude-opus-4-5",
        "claude-opus-4.5",
        "claude-sonnet-4-5",
        "claude-sonnet-4.5",
        "claude-haiku-4-5",
        "claude-haiku-4.5",
    ];
    !OPTIONAL_SUBSTRINGS.iter().any(|needle| m.contains(needle))
}

fn is_pareto_code_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower == "openrouter/pareto-code" || lower.ends_with("/pareto-code")
}

fn remove_key(body: &mut Value, key: &str) {
    if let Some(obj) = body.as_object_mut() {
        obj.remove(key);
    }
}

#[cfg(test)]
#[path = "provider_profiles_alias_tests.rs"]
mod alias_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_match_upstream_provider_profiles() {
        assert_eq!(canonical_provider_profile_id("kimi"), Some("kimi-coding"));
        assert_eq!(
            canonical_provider_profile_id("moonshot"),
            Some("kimi-coding")
        );
        assert_eq!(
            canonical_provider_profile_id("kimi-coding-cn"),
            Some("kimi-coding-cn")
        );
        assert_eq!(canonical_provider_profile_id("or"), Some("openrouter"));
        assert_eq!(canonical_provider_profile_id("mini-max"), Some("minimax"));
        assert_eq!(canonical_provider_profile_id("nous-portal"), Some("nous"));
        assert_eq!(canonical_provider_profile_id("nous-api"), Some("nous"));
        assert_eq!(canonical_provider_profile_id("nousapi"), Some("nous"));
        assert_eq!(canonical_provider_profile_id("qwen"), Some("qwen-oauth"));
        assert_eq!(canonical_provider_profile_id("mimo"), Some("xiaomi"));
        assert_eq!(canonical_provider_profile_id("xiaomi-mimo"), Some("xiaomi"));
        assert_eq!(canonical_provider_profile_id("lm-studio"), Some("custom"));
        assert_eq!(canonical_provider_profile_id("llamafile"), Some("custom"));
        assert_eq!(canonical_provider_profile_id("vmlx"), Some("custom"));
        assert_eq!(canonical_provider_profile_id("omlx"), Some("custom"));
        assert_eq!(canonical_provider_profile_id("kobold-cpp"), Some("custom"));
        assert_eq!(canonical_provider_profile_id("oobabooga"), Some("custom"));
        assert_eq!(canonical_provider_profile_id("exllamav2"), Some("custom"));
        assert_eq!(
            canonical_provider_profile_id("qwen-portal"),
            Some("qwen-oauth")
        );
        assert_eq!(canonical_provider_profile_id("missing"), None);
    }

    #[test]
    fn profile_static_metadata_matches_runtime_contracts() {
        assert_eq!(canonical_provider_profile_id(" \t"), None);
        assert_eq!(default_max_tokens("nvidia"), Some(16_384));
        assert_eq!(default_max_tokens("kimi"), Some(32_000));
        assert_eq!(default_max_tokens("qwen-oauth"), Some(65_536));
        assert_eq!(default_max_tokens("ollama-local"), Some(65_536));
        assert!(omit_temperature("kimi"));
        assert_eq!(profile_auth_type("nous"), Some("oauth_device_code"));
        assert_eq!(profile_auth_type("qwen-oauth"), Some("oauth_external"));
        assert_eq!(profile_auth_type("gmi"), None);
        for (profile, url) in [
            ("deepinfra", DEEPINFRA_BASE_URL),
            ("fireworks", FIREWORKS_BASE_URL),
            ("upstage", UPSTAGE_BASE_URL),
            ("coreweave", COREWEAVE_BASE_URL),
            ("together", TOGETHER_BASE_URL),
            ("togetherai", TOGETHER_BASE_URL),
            ("reka-ai", REKA_BASE_URL),
            ("bf16", BF16_BASE_URL),
            ("bf16.ai", BF16_BASE_URL),
            ("bf16-ai", BF16_BASE_URL),
        ] {
            assert_eq!(profile_auth_type(profile), Some("api_key"));
            assert_eq!(profile_base_url(profile), Some(url));
        }
        assert_eq!(profile_base_url("custom"), None);
        assert!(profile_base_url("nvidia").unwrap().contains("nvidia.com"));
        assert_eq!(profile_base_url("kimi-coding"), Some(KIMI_CODE_BASE_URL));
        assert!(profile_base_url("kimi-coding-cn")
            .unwrap()
            .contains("moonshot.cn"));
        assert!(profile_base_url("mimo").unwrap().contains("xiaomimimo.com"));
        assert!(supports_vision("xiaomi"));
        assert!(!supports_vision_tool_messages("xiaomi"));
        // Upstream's Reka profile sends images in tool results as text.
        assert!(!supports_vision_tool_messages("reka-ai"));
        assert!(supports_vision_tool_messages("together"));
        assert!(supports_vision_tool_messages("bf16"));
        assert!(!supports_vision("kimi"));
        assert!(is_kimi_code_base_url(KIMI_CODE_BASE_URL));
        assert_eq!(
            gemini_openai_compatible_base_url(GEMINI_NATIVE_BASE_URL),
            GEMINI_OPENAI_BASE_URL
        );
        assert_eq!(
            gemini_openai_compatible_base_url(GEMINI_OPENAI_BASE_URL),
            GEMINI_OPENAI_BASE_URL
        );
        assert!(is_native_gemini_base_url(GEMINI_NATIVE_BASE_URL));
        assert!(!is_native_gemini_base_url(GEMINI_OPENAI_BASE_URL));
        assert_eq!(
            kimi_base_url_for_api_key("sk-kimi-test", KIMI_LEGACY_BASE_URL),
            KIMI_CODE_BASE_URL
        );
        assert_eq!(
            kimi_base_url_for_api_key("sk-legacy-test", KIMI_LEGACY_BASE_URL),
            KIMI_LEGACY_BASE_URL
        );
        assert_eq!(kimi_base_url_for_api_key("", " "), KIMI_LEGACY_BASE_URL);
        assert_eq!(
            kimi_base_url_for_api_key("", KIMI_CN_BASE_URL),
            KIMI_CN_BASE_URL
        );
    }

    #[test]
    fn empty_configured_keys_and_empty_environment_references_are_absent() {
        assert_eq!(resolve_api_key_literal_or_env_ref(" \t"), None);
        assert_eq!(resolve_api_key_literal_or_env_ref("${}"), None);
    }

    #[test]
    fn nous_portal_tags_include_product_and_versioned_client() {
        assert_eq!(
            hermes_client_tag(),
            format!("{NOUS_CLIENT_TAG_PREFIX}{}", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(
            nous_portal_tags(),
            serde_json::json!([NOUS_PRODUCT_TAG, hermes_client_tag()])
        );
        let mut mutated = nous_portal_tags();
        mutated
            .as_array_mut()
            .expect("portal tags array")
            .push(Value::String("caller=mutated".to_string()));
        assert_eq!(
            nous_portal_tags(),
            serde_json::json!([NOUS_PRODUCT_TAG, hermes_client_tag()])
        );
    }

    #[test]
    fn qwen_message_normalization_adds_parts_and_cache_control() {
        let mut messages = serde_json::json!([
            {"role": "system", "content": "Be helpful"},
            {"role": "user", "content": "hello"}
        ]);
        normalize_messages_for_profile(Some("qwen-oauth"), &mut messages);
        assert!(messages[0]["content"].is_array());
        assert_eq!(messages[0]["content"][0]["text"], "Be helpful");
        assert_eq!(
            messages[0]["content"][0]["cache_control"],
            serde_json::json!({"type": "ephemeral"})
        );
        assert_eq!(
            messages[1]["content"][0],
            serde_json::json!({"type": "text", "text": "hello"})
        );
    }

    #[test]
    fn native_gemini_extra_body_requires_a_thinking_setting() {
        let unrelated = serde_json::json!({"temperature": 0.5});
        for extra in [None, Some(&Value::Null), Some(&unrelated)] {
            assert_eq!(clean_extra_body_for_native_gemini(extra), None);
        }
    }

    #[test]
    fn message_normalization_preserves_a_non_array_payload() {
        let payload = serde_json::json!({"content": "Legacy format"});
        for profile in ["qwen-oauth", "nvidia"] {
            let mut messages = payload.clone();
            normalize_messages_for_profile(Some(profile), &mut messages);
            assert_eq!(messages, payload);
        }
    }

    #[test]
    fn qwen_system_parts_cache_only_the_tail_and_keep_an_explicit_policy() {
        let explicit = serde_json::json!({"type": "ephemeral", "ttl": "1h"});
        let mut messages = serde_json::json!([
            null,
            {"role": "system", "content": [
                {"type": "text", "text": "First"},
                {"type": "text", "text": "Last"}
            ]},
            {"role": "system", "content": [
                {"type": "text", "text": "Explicit", "cache_control": explicit}
            ]},
            {"role": "assistant", "content": null},
            {"role": "system", "content": []}
        ]);

        normalize_messages_for_profile(Some("qwen-oauth"), &mut messages);

        assert!(messages[0].is_null());
        assert!(messages[1]["content"][0].get("cache_control").is_none());
        assert_eq!(
            messages[1]["content"][1]["cache_control"],
            serde_json::json!({"type": "ephemeral"})
        );
        assert_eq!(messages[2]["content"][0]["cache_control"], explicit);
        assert!(messages[3]["content"].is_null());
        assert_eq!(messages[4]["content"], serde_json::json!([]));
    }

    #[test]
    fn fireworks_filters_falsy_reasoning_effort_values() {
        for effort in [
            Value::Null,
            serde_json::json!(false),
            serde_json::json!(0),
            serde_json::json!(""),
            serde_json::json!([]),
            serde_json::json!({}),
        ] {
            let extra = serde_json::json!({"reasoning_effort": effort});
            let mut body = extra.clone();
            apply_profile_to_body(Some("fireworks"), &mut body, "fixture", "", Some(&extra));
            assert!(body.get("reasoning_effort").is_none(), "effort {effort}");
        }
    }

    #[test]
    fn nous_profile_honours_the_legacy_reasoning_effort_setting() {
        let extra = serde_json::json!({"supports_reasoning": true, "reasoning_effort": "medium"});
        let mut body = serde_json::json!({});

        apply_profile_to_body(Some("nous"), &mut body, "fixture", "", Some(&extra));

        assert_eq!(body["reasoning"], serde_json::json!({"effort": "medium"}));
    }

    #[test]
    fn openrouter_forwards_legacy_effort_and_ignores_an_out_of_range_score() {
        let extra = serde_json::json!({
            "reasoning_effort": "low",
            "openrouter_min_coding_score": "1.1"
        });
        let mut body = serde_json::json!({});
        apply_profile_to_body(
            Some("openrouter"),
            &mut body,
            "openrouter/pareto-code",
            "",
            Some(&extra),
        );
        assert_eq!(
            body,
            serde_json::json!({"reasoning": {"enabled": true, "effort": "low"}})
        );
    }

    #[test]
    fn custom_profile_replaces_scalar_options_with_context_options() {
        let extra = serde_json::json!({"ollama_num_ctx": 4096});
        let mut body = serde_json::json!({"options": "legacy", "temperature": 0.2});
        apply_profile_to_body(Some("custom"), &mut body, "fixture", "", Some(&extra));
        assert_eq!(
            body,
            serde_json::json!({"options": {"num_ctx": 4096}, "temperature": 0.2})
        );
    }

    #[test]
    fn openrouter_grok_session_affinity_header_is_profile_scoped() {
        let extra = serde_json::json!({"session_id": "sess-abc"});
        assert_eq!(
            extra_headers_for_profile(Some("openrouter"), "x-ai/grok-4", Some(&extra)),
            vec![("x-grok-conv-id".to_string(), "sess-abc".to_string())]
        );
        assert!(extra_headers_for_profile(Some("openrouter"), "x-ai/grok-4", None).is_empty());
        assert!(extra_headers_for_profile(
            Some("openrouter"),
            "anthropic/claude-sonnet-4.6",
            Some(&extra)
        )
        .is_empty());
        assert!(extra_headers_for_profile(Some("openai"), "x-ai/grok-4", Some(&extra)).is_empty());
        assert!(extra_headers_for_profile(None, "x-ai/grok-4", Some(&extra)).is_empty());
    }

    fn minimax_thinking(model: &str, base_url: &str, enabled: bool) -> Option<Value> {
        let extra = serde_json::json!({"reasoning": {"enabled": enabled}});
        let mut body = serde_json::json!({});
        apply_profile_to_body(Some("minimax"), &mut body, model, base_url, Some(&extra));
        body.get("thinking").cloned()
    }

    #[test]
    fn minimax_openai_route_disables_thinking_only_for_m3() {
        let url = "https://api.minimax.io/v1";
        let disabled = Some(serde_json::json!({"type": "disabled"}));
        let adaptive = Some(serde_json::json!({"type": "adaptive"}));
        assert_eq!(minimax_thinking("MiniMax-M3", url, false), disabled);
        assert_eq!(minimax_thinking("minimax/minimax-m3", url, false), disabled);
        assert_eq!(minimax_thinking("MiniMax-M3", url, true), adaptive);
        for model in ["MiniMax-M4", "minimax/minimax-m4", "MiniMax-M3.1-Flash"] {
            assert_eq!(minimax_thinking(model, url, false), adaptive, "{model}");
            assert_eq!(minimax_thinking(model, url, true), adaptive, "{model}");
        }
    }

    #[test]
    fn minimax_profile_ignores_other_models_and_routes() {
        let url = "https://api.minimax.io/v1";
        assert_eq!(minimax_thinking("MiniMax-M2.7", url, false), None);
        assert_eq!(
            minimax_thinking("MiniMax-M4", "https://api.minimax.io/anthropic", false),
            None
        );
    }

    #[test]
    fn local_control_key_for_profile_strips_reasoning_for_reasoning_profiles() {
        for profile in [
            "kimi-coding",
            "kimi-coding-cn",
            "nous",
            "openrouter",
            "deepseek",
            "deepinfra",
            "fireworks",
            "upstage",
            "reka",
        ] {
            assert!(local_control_key_for_profile(Some(profile), "reasoning"));
            assert!(local_control_key_for_profile(
                Some(profile),
                "reasoning_effort"
            ));
            assert!(!local_control_key_for_profile(Some(profile), "temperature"));
        }
        assert!(!local_control_key_for_profile(Some("openai"), "reasoning"));
        assert!(!local_control_key_for_profile(None, "reasoning_effort"));
    }
}
