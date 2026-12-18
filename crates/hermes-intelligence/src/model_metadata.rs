//! Model metadata, context lengths, and token estimation utilities.
//!
//! Pure utility functions with no agent dependency. Used by context
//! compression and run_agent for pre-flight context checks.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context_engine::{count_content_tokens, is_image_content_block};
use crate::media_input::is_audio_content_block;
use crate::usage_pricing::format_token_count_compact;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Descending tiers for context length probing when the model is unknown.
pub const CONTEXT_PROBE_TIERS: &[u64] = &[256_000, 128_000, 64_000, 32_000, 16_000, 8_000];

/// Default context length when no detection method succeeds.
pub const DEFAULT_FALLBACK_CONTEXT: u64 = 256_000;

/// Fixed rough budget charged for a single image block in multimodal content.
pub const IMAGE_TOKEN_ESTIMATE: u64 = 1_500;

/// Minimum context length for Hermes Agent tool-calling workflows.
pub const MINIMUM_CONTEXT_LENGTH: u64 = 64_000;

// ---------------------------------------------------------------------------
// ModelMetadataEntry
// ---------------------------------------------------------------------------

/// Metadata about a model from a provider catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelMetadataEntry {
    pub context_length: u64,
    #[serde(default)]
    pub max_completion_tokens: Option<u64>,
    pub name: String,
    #[serde(default)]
    pub pricing: Option<HashMap<String, f64>>,
    #[serde(default)]
    pub supports_vision: bool,
    #[serde(default)]
    pub supports_audio: bool,
    #[serde(default)]
    pub supports_video: bool,
    #[serde(default)]
    pub supports_tools: bool,
    #[serde(default)]
    pub supports_streaming: bool,
}

// ---------------------------------------------------------------------------
// Static default context lengths (thin fallback)
// ---------------------------------------------------------------------------

/// Known model context lengths — broad family patterns only.
/// Provider-specific resolution should use live APIs first.
static DEFAULT_CONTEXT_LENGTHS: &[(&str, u64)] = &[
    // Claude 4.6 (1M context)
    ("claude-opus-4-6", 1_000_000),
    ("claude-sonnet-4-6", 1_000_000),
    ("claude-opus-4.6", 1_000_000),
    ("claude-sonnet-4.6", 1_000_000),
    ("global.anthropic.claude-opus-4-7", 1_000_000),
    ("anthropic.claude-sonnet-4-6", 1_000_000),
    ("global.anthropic.claude-sonnet-4-6", 1_000_000),
    ("us.anthropic.claude-sonnet-4-6", 1_000_000),
    ("eu.anthropic.claude-sonnet-4-6", 1_000_000),
    ("au.anthropic.claude-sonnet-4-6", 1_000_000),
    ("jp.anthropic.claude-sonnet-4-6", 1_000_000),
    ("anthropic.claude-haiku-4-5", 200_000),
    ("global.anthropic.claude-haiku-4-5", 200_000),
    ("us.anthropic.claude-haiku-4-5", 200_000),
    ("eu.anthropic.claude-haiku-4-5", 200_000),
    ("au.anthropic.claude-haiku-4-5", 200_000),
    ("jp.anthropic.claude-haiku-4-5", 200_000),
    ("anthropic.claude-3-5-sonnet", 200_000),
    ("amazon.nova", 300_000),
    // Older Claude
    ("claude", 200_000),
    // OpenAI
    ("gpt-6.3-astra", 1_000_000),
    ("gpt-6.3", 1_000_000),
    ("gpt-4.1", 1_047_576),
    ("gpt-5", 128_000),
    ("gpt-4", 128_000),
    // Google
    ("gemini", 1_048_576),
    ("gemma-4", 256_000),
    ("gemma4", 256_000),
    ("gemma-4-31b", 256_000),
    ("gemma-3", 131_072),
    ("gemma", 8_192),
    // DeepSeek
    ("deepseek", 128_000),
    // Meta
    ("llama", 131_072),
    // Qwen
    ("qwen3-coder-plus", 1_000_000),
    ("qwen3-coder", 262_144),
    ("qwen", 131_072),
    // MiniMax: M4 and M3 are 1M (M3.1-Flash matches "minimax-m3"); M2.x is 204,800.
    ("minimax-m4", 1_000_000),
    ("minimax-m3", 1_000_000),
    ("minimax", 204_800),
    // Amazon Ergo
    ("ergo-1", 1_048_576),
    // GLM
    ("glm-5.2", 1_000_000),
    ("glm", 202_752),
    // xAI Grok
    ("grok-4-1-fast", 2_000_000),
    ("grok-4-fast", 2_000_000),
    ("grok-4.20", 2_000_000),
    ("grok-code-fast", 256_000),
    ("grok-4", 256_000),
    ("grok-3", 131_072),
    ("grok-2", 131_072),
    ("grok", 131_072),
    // Kimi
    ("kimi", 262_144),
    // Xiaomi MIMO
    ("mimo-v2.5-pro", 1_000_000),
    ("mimo-v2.5", 1_000_000),
    // Tencent Hy3 (TokenHub's hy3-preview, OpenRouter's tencent/hy3 and
    // tencent/hy3-preview): 262,144, as upstream v0.23.1 and OpenRouter list it.
    ("hy3", 262_144),
    // NVIDIA Nemotron 3.5 Lightning: OpenRouter serves the free variant with a
    // 1M window and the paid one with 262,144 (its model list, 17 November 2026).
    ("nemotron-3.5-lightning:free", 1_000_000),
    ("nemotron-3.5-lightning", 262_144),
    // Reka's agent models, as the upstream Reka provider plugin bundles them
    // (its /v1/models listing of 2 December 2026). Full ids, so the shorter
    // `qwen`, `glm` and `deepseek` family rows do not win.
    ("qwen3.8-27b", 262_144),
    ("glm5.3-flash", 1_048_576),
    ("deepseek41-flash", 1_048_576),
    ("qwen3.6-27b", 262_144),
    // bf16.ai's uncensored models and smart routers (1M context window).
    // Full ids, so the shorter `deepseek`, `qwen`, `glm` and `kimi` family rows do not win.
    ("deepseek/deepseek-v4.1-flash-uncensored", 1_048_576),
    ("deepseek/deepseek-v4.1-flash-uncensored-fast", 1_048_576),
    ("qwen/qwen4-35b-a3b-uncensored", 1_048_576),
    ("zai-org/glm-5.3-flash-uncensored", 1_048_576),
    ("zai-org/glm-5.3-uncensored", 1_048_576),
    ("moonshotai/kimi-k3.1-pro-uncensored", 1_048_576),
    ("bf16/auto", 1_048_576),
];

// ---------------------------------------------------------------------------
// Model info (enriched)
// ---------------------------------------------------------------------------

/// Comprehensive model information including capabilities and pricing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub name: String,
    pub provider: String,
    pub context_window: u64,
    pub max_output_tokens: Option<u64>,
    pub supports_vision: bool,
    pub supports_tools: bool,
    pub supports_streaming: bool,
    pub supports_reasoning: bool,
    pub input_cost_per_million: Option<f64>,
    pub output_cost_per_million: Option<f64>,
}

/// Curated bf16.ai models and their vision capability, aligned with
/// `GET https://api.bf16.ai/v1/models` (1M context, 131K max output, tools + reasoning).
const BF16_KNOWN_MODELS: &[(&str, bool)] = &[
    ("deepseek/deepseek-v4.1-flash-uncensored", true),
    ("deepseek/deepseek-v4.1-flash-uncensored-fast", true),
    ("qwen/qwen4-35b-a3b-uncensored", true),
    ("zai-org/glm-5.3-flash-uncensored", true),
    ("zai-org/glm-5.3-uncensored", false),
    ("moonshotai/kimi-k3.1-pro-uncensored", true),
    ("bf16/auto", true),
    ("bf16/auto:fast", true),
    ("bf16/auto:coding", true),
    ("bf16/auto:reasoning", true),
];

/// Static database of well-known models.
pub fn known_models() -> Vec<ModelInfo> {
    let mut models = vec![
        ModelInfo {
            name: "gpt-4o".into(),
            provider: "openai".into(),
            context_window: 128_000,
            max_output_tokens: Some(16_384),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(2.50),
            output_cost_per_million: Some(10.00),
        },
        ModelInfo {
            name: "gpt-4o-mini".into(),
            provider: "openai".into(),
            context_window: 128_000,
            max_output_tokens: Some(16_384),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: Some(0.15),
            output_cost_per_million: Some(0.60),
        },
        ModelInfo {
            name: "gpt-4.1".into(),
            provider: "openai".into(),
            context_window: 1_047_576,
            max_output_tokens: Some(32_768),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(2.00),
            output_cost_per_million: Some(8.00),
        },
        ModelInfo {
            name: "gpt-4.1-mini".into(),
            provider: "openai".into(),
            context_window: 1_047_576,
            max_output_tokens: Some(32_768),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: Some(0.40),
            output_cost_per_million: Some(1.60),
        },
        ModelInfo {
            name: "gpt-4.1-nano".into(),
            provider: "openai".into(),
            context_window: 1_047_576,
            max_output_tokens: Some(32_768),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: Some(0.10),
            output_cost_per_million: Some(0.40),
        },
        ModelInfo {
            name: "o3".into(),
            provider: "openai".into(),
            context_window: 200_000,
            max_output_tokens: Some(100_000),
            supports_vision: false,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(10.00),
            output_cost_per_million: Some(40.00),
        },
        ModelInfo {
            name: "o3-mini".into(),
            provider: "openai".into(),
            context_window: 200_000,
            max_output_tokens: Some(100_000),
            supports_vision: false,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(1.10),
            output_cost_per_million: Some(4.40),
        },
        ModelInfo {
            name: "claude-opus-4-6".into(),
            provider: "anthropic".into(),
            context_window: 1_000_000,
            max_output_tokens: Some(128_000),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(15.00),
            output_cost_per_million: Some(75.00),
        },
        ModelInfo {
            name: "claude-sonnet-4-6".into(),
            provider: "anthropic".into(),
            context_window: 1_000_000,
            max_output_tokens: Some(64_000),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(3.00),
            output_cost_per_million: Some(15.00),
        },
        ModelInfo {
            name: "claude-sonnet-4".into(),
            provider: "anthropic".into(),
            context_window: 200_000,
            max_output_tokens: Some(64_000),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(3.00),
            output_cost_per_million: Some(15.00),
        },
        ModelInfo {
            name: "claude-3-5-haiku".into(),
            provider: "anthropic".into(),
            context_window: 200_000,
            max_output_tokens: Some(8_192),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: Some(0.80),
            output_cost_per_million: Some(4.00),
        },
        ModelInfo {
            name: "gemini-2.5-pro".into(),
            provider: "google".into(),
            context_window: 1_048_576,
            max_output_tokens: Some(65_536),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(1.25),
            output_cost_per_million: Some(10.00),
        },
        ModelInfo {
            name: "gemini-2.5-flash".into(),
            provider: "google".into(),
            context_window: 1_048_576,
            max_output_tokens: Some(65_536),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(0.15),
            output_cost_per_million: Some(0.60),
        },
        ModelInfo {
            name: "gemini-2.0-flash".into(),
            provider: "google".into(),
            context_window: 1_048_576,
            max_output_tokens: Some(8_192),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: Some(0.10),
            output_cost_per_million: Some(0.40),
        },
        ModelInfo {
            name: "mimo-v2.5-pro".into(),
            provider: "xiaomi".into(),
            context_window: 1_000_000,
            max_output_tokens: None,
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: None,
            output_cost_per_million: None,
        },
        ModelInfo {
            name: "mimo-v2.5".into(),
            provider: "xiaomi".into(),
            context_window: 1_000_000,
            max_output_tokens: None,
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: None,
            output_cost_per_million: None,
        },
        ModelInfo {
            name: "glm-5.2".into(),
            provider: "zai".into(),
            context_window: 1_000_000,
            max_output_tokens: None,
            supports_vision: false,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: None,
            output_cost_per_million: None,
        },
        ModelInfo {
            name: "deepseek-chat".into(),
            provider: "deepseek".into(),
            context_window: 128_000,
            max_output_tokens: Some(8_192),
            supports_vision: false,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: Some(0.14),
            output_cost_per_million: Some(0.28),
        },
        ModelInfo {
            name: "deepseek-reasoner".into(),
            provider: "deepseek".into(),
            context_window: 128_000,
            max_output_tokens: Some(8_192),
            supports_vision: false,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(0.55),
            output_cost_per_million: Some(2.19),
        },
    ];
    models.extend(
        BF16_KNOWN_MODELS
            .iter()
            .map(|&(name, supports_vision)| ModelInfo {
                name: name.into(),
                provider: "bf16".into(),
                context_window: 1_048_576,
                max_output_tokens: Some(131_072),
                supports_vision,
                supports_tools: true,
                supports_streaming: true,
                supports_reasoning: true,
                input_cost_per_million: None,
                output_cost_per_million: None,
            }),
    );
    models
}

// ---------------------------------------------------------------------------
// Lookup functions
// ---------------------------------------------------------------------------

/// Look up model info by name (substring match, longest wins).
pub fn get_model_info(model_name: &str) -> Option<ModelInfo> {
    let lower = model_name.to_lowercase();
    let models = known_models();
    let mut best: Option<&ModelInfo> = None;
    let mut best_len = 0;

    for info in &models {
        let key = info.name.to_lowercase();
        if lower.contains(&key) && key.len() > best_len {
            best = Some(info);
            best_len = key.len();
        }
    }

    best.cloned()
}

/// Check if a model supports vision.
pub fn supports_vision(model: &str) -> bool {
    get_model_info(model)
        .map(|m| m.supports_vision)
        .unwrap_or(false)
}

/// Check if a model supports tool/function calling.
pub fn supports_tools(model: &str) -> bool {
    get_model_info(model)
        .map(|m| m.supports_tools)
        .unwrap_or(true)
}

/// Get the maximum output tokens for a model.
pub fn max_output_tokens(model: &str) -> Option<u64> {
    get_model_info(model).and_then(|m| m.max_output_tokens)
}

/// Get the context window for a model using the hardcoded fallback table.
pub fn get_model_context_length(model: &str) -> u64 {
    let model_lower = model.to_lowercase();

    // Check known models first
    if let Some(info) = get_model_info(model) {
        return info.context_window;
    }

    // Hardcoded defaults (fuzzy match, longest key first)
    let mut entries: Vec<_> = DEFAULT_CONTEXT_LENGTHS.to_vec();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.0.len()));
    for (key, length) in entries {
        if model_lower.contains(key) {
            return length;
        }
    }

    DEFAULT_FALLBACK_CONTEXT
}

/// Get the next lower probe tier for context length probing.
pub fn get_next_probe_tier(current: u64) -> Option<u64> {
    CONTEXT_PROBE_TIERS
        .iter()
        .copied()
        .find(|&tier| tier < current)
}

// ---------------------------------------------------------------------------
// Token estimation
// ---------------------------------------------------------------------------

/// Rough token estimate (~4 chars/token) for pre-flight checks.
/// Uses ceiling division so short texts never estimate as 0.
pub fn estimate_tokens_rough(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    (text.chars().count() as u64).div_ceil(4)
}

/// Rough token estimate for a serialized message list.
pub fn estimate_messages_tokens_rough(messages: &[serde_json::Value]) -> u64 {
    messages
        .iter()
        .map(|message| {
            let (envelope, tokens) = message_parts(message, |_| true);
            estimate_tokens_rough(&envelope) + tokens
        })
        .sum()
}

/// Rough token estimate for a full request (messages + system + tools).
pub fn estimate_request_tokens_rough(
    messages: &[serde_json::Value],
    system_prompt: &str,
    tools: Option<&[serde_json::Value]>,
) -> u64 {
    let mut bytes = system_prompt.len();
    let mut block_tokens = 0;
    for message in messages {
        // Retain byte accounting for ordinary text requests and tool definitions.
        let (envelope, tokens) = message_parts(message, |parts| {
            parts
                .iter()
                .any(|p| is_image_content_block(p) || is_audio_content_block(p))
        });
        bytes += envelope.len();
        block_tokens += tokens;
    }
    if let Some(tools) = tools {
        bytes += tools.iter().map(|t| t.to_string().len()).sum::<usize>();
    }
    (bytes as u64).div_ceil(4) + block_tokens
}

/// Build a user-facing warning when a model switch will likely require
/// preflight context compression on the next request.
pub fn build_model_switch_preflight_warning(
    current_model: Option<&str>,
    new_model: &str,
    estimated_tokens: u64,
) -> Option<String> {
    if estimated_tokens == 0 {
        return None;
    }

    let new_model = new_model.trim();
    if new_model.is_empty() {
        return None;
    }

    let new_context = get_model_context_length(new_model);
    let threshold = (((new_context as f64) * 0.5) as u64).max(MINIMUM_CONTEXT_LENGTH);
    if estimated_tokens < threshold {
        return None;
    }

    let shrink = current_model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(|old_model| (old_model, get_model_context_length(old_model)))
        .filter(|(_, old_context)| *old_context > new_context)
        .map(|(old_model, old_context)| {
            format!(
                " Context window shrinks from {} ({}) to {} ({}).",
                old_model,
                format_token_count_compact(old_context),
                new_model,
                format_token_count_compact(new_context)
            )
        })
        .unwrap_or_default();

    Some(format!(
        "Context warning:{} Current session is about {} tokens; {} auto-compresses at about {} tokens. The next message may run preflight compression before the model replies.",
        shrink,
        format_token_count_compact(estimated_tokens),
        new_model,
        format_token_count_compact(threshold)
    ))
}

// Serialise other fields normally, but never clone or serialise encoded media.
fn message_parts(message: &Value, split: impl FnOnce(&[Value]) -> bool) -> (String, u64) {
    let (Some(fields), Some(content @ Value::Array(parts))) =
        (message.as_object(), message.get("content"))
    else {
        return (message.to_string(), 0);
    };
    if !split(parts) {
        return (message.to_string(), 0);
    }
    let mut envelope = serde_json::Map::new();
    for (key, value) in fields {
        let field = if key == "content" {
            Value::from("")
        } else {
            value.clone()
        };
        envelope.insert(key.clone(), field);
    }
    (
        Value::Object(envelope).to_string(),
        count_content_tokens(content),
    )
}

// ---------------------------------------------------------------------------
// Error parsing
// ---------------------------------------------------------------------------

/// Try to extract the actual context limit from an API error message.
pub fn parse_context_limit_from_error(error_msg: &str) -> Option<u64> {
    static PATTERNS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [
            r"(?:max(?:imum)?|limit)\s*(?:context\s*)?(?:length|size|window)?\s*(?:is|of|:)?\s*(\d{4,})",
            r"context\s*(?:length|size|window)\s*(?:is|of|:)?\s*(\d{4,})",
            r"(\d{4,})\s*(?:token)?\s*(?:context|limit)",
        ]
        .map(|pattern| Regex::new(pattern).expect("valid context limit pattern"))
    });
    let lower = error_msg.to_lowercase();
    PATTERNS
        .iter()
        .filter_map(|pattern| pattern.captures(&lower))
        .filter_map(|captures| captures.get(1))
        .filter_map(|value| value.as_str().parse::<u64>().ok())
        .find(|limit| (1024..=10_000_000).contains(limit))
}

/// Detect "max_tokens too large" errors and return available output tokens.
pub fn parse_available_output_tokens_from_error(error_msg: &str) -> Option<u64> {
    static PATTERNS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [
            r"available_tokens[:\s]+(\d+)",
            r"available\s+tokens[:\s]+(\d+)",
            r"=\s*(\d+)\s*$",
        ]
        .map(|pattern| Regex::new(pattern).expect("valid output token count pattern"))
    });
    let lower = error_msg.to_lowercase();
    if !lower.contains("max_tokens") || !lower.contains("available") {
        return None;
    }
    PATTERNS
        .iter()
        .filter_map(|pattern| pattern.captures(&lower))
        .filter_map(|captures| captures.get(1))
        .filter_map(|value| value.as_str().parse::<u64>().ok())
        .find(|&tokens| tokens >= 1)
}

// ---------------------------------------------------------------------------
// Provider inference
// ---------------------------------------------------------------------------

/// Infer the provider name from a base URL.
pub fn infer_provider_from_url(base_url: &str) -> Option<&'static str> {
    let lower = base_url.to_lowercase();
    let mappings: &[(&str, &str)] = &[
        ("api.openai.com", "openai"),
        ("chatgpt.com", "openai"),
        ("api.anthropic.com", "anthropic"),
        ("bedrock-runtime.", "bedrock"),
        ("api.z.ai", "zai"),
        ("open.bigmodel.cn", "zai"),
        ("api.kimi.com", "kimi-coding"),
        ("api.moonshot.ai", "kimi-coding"),
        ("api.minimax", "minimax"),
        ("dashscope.aliyuncs.com", "alibaba"),
        ("openrouter.ai", "openrouter"),
        ("generativelanguage.googleapis.com", "gemini"),
        ("api.deepseek.com", "deepseek"),
        ("api.githubcopilot.com", "copilot"),
        ("api.x.ai", "xai"),
        ("api.gmi-serving.com", "gmi"),
        ("api.arcee.ai", "arcee"),
        ("api.xiaomimimo.com", "xiaomi"),
        ("token-plan-ams.xiaomimimo.com", "xiaomi"),
        ("token-plan-cn.xiaomimimo.com", "xiaomi"),
        ("token-plan-sgp.xiaomimimo.com", "xiaomi"),
        ("tokenhub.tencentmaas.com", "tencent-tokenhub"),
        ("api.deepinfra.com", "deepinfra"),
        ("api.fireworks.ai", "fireworks"),
        ("api.upstage.ai", "upstage"),
        ("api.inference.wandb.ai", "coreweave"),
        ("api.together.ai", "together"),
        ("api.reka.ai", "reka"),
        ("api.bf16.ai", "bf16"),
    ];

    for (pattern, provider) in mappings {
        if lower.contains(pattern) {
            return Some(provider);
        }
    }
    None
}

/// Check if a base URL points to a local machine.
pub fn is_local_endpoint(base_url: &str) -> bool {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return false;
    }

    let parse_target = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let host = reqwest::Url::parse(&parse_target)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| trimmed.to_string());
    let host_lower = host.to_lowercase();

    if host_lower == "localhost"
        || host_lower == "0.0.0.0"
        || host_lower == "::1"
        || host_lower.ends_with(".docker.internal")
        || host_lower.ends_with(".containers.internal")
    {
        return true;
    }

    if !host_lower.is_empty() && !host_lower.contains('.') {
        return true;
    }

    if let Ok(addr) = host.parse::<IpAddr>() {
        return match addr {
            IpAddr::V4(v4) => {
                v4.is_private() || v4.is_loopback() || v4.is_link_local() || is_tailscale_cgnat(v4)
            }
            IpAddr::V6(v6) => {
                v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local()
            }
        };
    }

    // Fallback for dotted IPv4-like strings that fail Url/IP parsing.
    let parts: Vec<_> = host_lower.split('.').collect();
    if parts.len() == 4 {
        if let (Ok(first), Ok(second)) = (parts[0].parse::<u8>(), parts[1].parse::<u8>()) {
            return first == 10
                || (first == 172 && (16..=31).contains(&second))
                || (first == 192 && second == 168)
                || (first == 100 && (64..=127).contains(&second));
        }
    }

    false
}

fn is_tailscale_cgnat(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_limits_accept_provider_formats_and_reject_impossible_values() {
        for (error, expected) in [
            ("Maximum context length is 128000 tokens", Some(128_000)),
            ("CONTEXT WINDOW: 65536", Some(65_536)),
            ("exceeded the 32768 token context", Some(32_768)),
            ("limit: 1024", Some(1_024)),
            ("limit: 10000000", Some(10_000_000)),
            ("limit: 1023", None),
            ("limit: 10000001", None),
            ("limit: 1023, context length is 4096", Some(4_096)),
            ("context window 18446744073709551616", None),
            ("unexpected response", None),
        ] {
            assert_eq!(parse_context_limit_from_error(error), expected, "{error:?}");
        }
    }

    #[test]
    fn available_output_tokens_require_the_max_tokens_error_and_a_positive_count() {
        for (error, expected) in [
            ("MAX_TOKENS too large: AVAILABLE_TOKENS: 812", Some(812)),
            ("max_tokens too large: available tokens 439", Some(439)),
            ("max_tokens exceeds available amount = 17", Some(17)),
            ("max_tokens exceeds available_tokens: 0", None),
            (
                "max_tokens exceeds available_tokens: 0, available tokens 42",
                Some(42),
            ),
            (
                "max_tokens exceeds available_tokens: 18446744073709551616",
                None,
            ),
            ("max_tokens unavailable", None),
            ("max_tokens too large", None),
            ("available_tokens: 439", None),
        ] {
            assert_eq!(
                parse_available_output_tokens_from_error(error),
                expected,
                "{error:?}"
            );
        }
    }

    #[test]
    fn test_get_model_context_length() {
        assert_eq!(get_model_context_length("gpt-4o"), 128_000);
        assert_eq!(get_model_context_length("claude-opus-4-6"), 1_000_000);
        assert_eq!(
            get_model_context_length("us.anthropic.claude-sonnet-4-6"),
            1_000_000
        );
        assert_eq!(
            get_model_context_length("anthropic.claude-3-5-sonnet-20241022-v2:0"),
            200_000
        );
        assert_eq!(get_model_context_length("gemini-2.0-flash"), 1_048_576);
        assert_eq!(get_model_context_length("gemma4:31b-cloud"), 256_000);
        assert_eq!(get_model_context_length("zai/glm-5.2"), 1_000_000);
        assert_eq!(get_model_context_length("xiaomi/mimo-v2.5-pro"), 1_000_000);
        assert_eq!(get_model_context_length("hy3-preview"), 262_144);
        assert_eq!(get_model_context_length("amazon/ergo-1.0"), 1_048_576);
        assert_eq!(get_model_context_length("MiniMax-M4"), 1_000_000);
        assert_eq!(get_model_context_length("MiniMax-M3"), 1_000_000);
        assert_eq!(get_model_context_length("MiniMax-M3.1-Flash"), 1_000_000);
        assert_eq!(get_model_context_length("MiniMax-M2.7"), 204_800);
        assert_eq!(get_model_context_length("tencent/hy3-preview"), 262_144);
        assert_eq!(
            get_model_context_length("unknown-model"),
            CONTEXT_PROBE_TIERS[0]
        );
    }

    #[test]
    fn reka_models_take_their_own_context_lengths() {
        for (model, context) in [
            ("qwen3.8-27b", 262_144),
            ("glm5.3-flash", 1_048_576),
            ("deepseek41-flash", 1_048_576),
            ("qwen3.6-27b", 262_144),
        ] {
            assert_eq!(get_model_context_length(model), context, "{model}");
        }
    }

    #[test]
    fn bf16_models_take_their_own_context_lengths() {
        for model in [
            "deepseek/deepseek-v4.1-flash-uncensored",
            "deepseek/deepseek-v4.1-flash-uncensored-fast",
            "qwen/qwen4-35b-a3b-uncensored",
            "zai-org/glm-5.3-flash-uncensored",
            "zai-org/glm-5.3-uncensored",
            "moonshotai/kimi-k3.1-pro-uncensored",
            "bf16/auto",
            "bf16/auto:fast",
            "bf16/auto:coding",
            "bf16/auto:reasoning",
        ] {
            assert_eq!(get_model_context_length(model), 1_048_576, "{model}");
        }
    }

    #[test]
    fn free_nemotron_lightning_has_its_own_context_length() {
        assert_eq!(
            get_model_context_length("nvidia/nemotron-3.5-lightning:free"),
            1_000_000
        );
        // The paid variant has a 262K window, so it must not take the free entry.
        assert_eq!(
            get_model_context_length("nvidia/nemotron-3.5-lightning"),
            262_144
        );
    }

    #[test]
    fn test_estimate_tokens_rough() {
        assert_eq!(estimate_tokens_rough(""), 0);
        assert_eq!(estimate_tokens_rough("hello world"), 3); // 11 chars -> 3
        assert_eq!(estimate_tokens_rough("hi"), 1); // 2 chars -> ceiling(5/4) = 1
        assert_eq!(estimate_tokens_rough("你好世界"), 1); // 4 Unicode chars -> 1
    }

    #[test]
    fn media_estimates_ignore_encoded_payloads_and_keep_message_metadata() {
        use serde_json::json;
        let envelope = json!({"role":"user", "name":"fixture", "content":""});
        let expected =
            estimate_tokens_rough(&envelope.to_string()) + IMAGE_TOKEN_ESTIMATE + 125 + 1;
        for data in ["YQ==".to_owned(), "AAAA".repeat(16_384)] {
            let messages = [json!({"role":"user","name":"fixture","content":[
                {"type":"input_audio", "input_audio":{"data":data, "duration_secs":12.5}},
                {"type":"image_url","image_url":{"url":"data:fixture"}},
                {"text":"note"}
            ]})];
            assert_eq!(estimate_messages_tokens_rough(&messages), expected);
        }
    }

    #[test]
    fn request_usage_counts_media_with_prompt_and_tool_bytes() {
        use serde_json::json;
        let messages = [json!({"role":"user","content":[
            {"type":"audio", "duration_secs":3.5, "data":"AAAA".repeat(16_384)},
            {"type":"input_audio","input_audio":{"data":"YQ=="}}
        ]})];
        let tools = [json!({"name": "search"})];
        let overhead = json!({"role":"user","content":""}).to_string().len()
            + "note".len()
            + tools[0].to_string().len();
        assert_eq!(
            estimate_request_tokens_rough(&messages, "note", Some(&tools)),
            (overhead as u64).div_ceil(4) + 35 + 100
        );
    }

    #[test]
    fn text_requests_keep_combined_byte_rounding() {
        use serde_json::json;
        let messages = [
            json!({"role":"user", "content":["éééé", {"text":"unit"}]}),
            json!("end"),
        ];
        let bytes = messages.iter().map(|m| m.to_string().len()).sum::<usize>();
        assert_eq!(
            estimate_request_tokens_rough(&messages, "a", None),
            (bytes as u64 + 1).div_ceil(4)
        );
    }

    #[test]
    fn estimates_text_and_unknown_blocks_in_mixed_content() {
        let message = serde_json::json!({
            "role": "user",
            "content": ["plain", {"text": "abcdefgh"}, {"note": true}, {"type": "input_image"}]
        });
        let envelope = serde_json::json!({"role": "user", "content": ""});
        assert_eq!(
            estimate_messages_tokens_rough(&[message]),
            estimate_tokens_rough(&envelope.to_string()) + 8 + IMAGE_TOKEN_ESTIMATE
        );
    }

    #[test]
    fn estimates_whole_messages_for_non_array_content() {
        for message in [
            serde_json::json!({"role": "user", "content": "a\nb\nc\nd"}),
            serde_json::json!({"role": "user", "content": null}),
            serde_json::json!({"role": "user"}),
        ] {
            let serialised = message.to_string();
            assert_eq!(
                estimate_messages_tokens_rough(&[message]),
                estimate_tokens_rough(&serialised)
            );
        }
    }

    #[test]
    fn test_estimate_messages_tokens_counts_image_blocks_without_base64_payload() {
        let huge = "A".repeat(1024 * 1024);
        let messages = vec![serde_json::json!({
            "role": "user",
            "content": [
                {"type": "text", "text": "describe"},
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{huge}")}}
            ]
        })];
        let estimate = estimate_messages_tokens_rough(&messages);
        assert_eq!(estimate_request_tokens_rough(&messages, "", None), estimate);
        assert!(estimate >= IMAGE_TOKEN_ESTIMATE);
        assert!(
            estimate < 5_000,
            "image payload bytes should not dominate token estimate"
        );
    }

    #[test]
    fn test_model_switch_preflight_warning_reports_shrink_and_threshold() {
        let warning = build_model_switch_preflight_warning(
            Some("anthropic:claude-sonnet-4-6"),
            "deepseek-chat",
            100_000,
        )
        .expect("warning");

        assert!(warning.contains("Context warning"));
        assert!(warning.contains("Context window shrinks"));
        assert!(warning.contains("100"));
        assert!(warning.contains("tokens"));
        assert!(warning.contains("preflight compression"));
    }

    #[test]
    fn test_model_switch_preflight_warning_ignores_small_contexts() {
        assert!(
            build_model_switch_preflight_warning(Some("dynamic"), "deepseek-chat", 1_000).is_none()
        );
    }

    #[test]
    fn test_get_model_info() {
        let info = get_model_info("gpt-4o").unwrap();
        assert_eq!(info.context_window, 128_000);
        assert!(info.supports_vision);
        let mimo = get_model_info("xiaomi/mimo-v2.5-pro").unwrap();
        assert_eq!(mimo.provider, "xiaomi");
        assert_eq!(mimo.context_window, 1_000_000);
        assert!(mimo.supports_vision);
    }

    #[test]
    fn bf16_known_models_report_accurate_capabilities() {
        for (model, expect_vision) in [
            ("deepseek/deepseek-v4.1-flash-uncensored", true),
            ("deepseek/deepseek-v4.1-flash-uncensored-fast", true),
            ("qwen/qwen4-35b-a3b-uncensored", true),
            ("zai-org/glm-5.3-flash-uncensored", true),
            ("zai-org/glm-5.3-uncensored", false),
            ("moonshotai/kimi-k3.1-pro-uncensored", true),
            ("bf16/auto", true),
            ("bf16/auto:fast", true),
            ("bf16/auto:coding", true),
            ("bf16/auto:reasoning", true),
        ] {
            let qualified = format!("bf16:{model}");
            for lookup in [model, qualified.as_str()] {
                let info = get_model_info(lookup).expect(lookup);
                assert_eq!(info.name, model, "{lookup}");
                assert_eq!(info.provider, "bf16", "{lookup}");
                assert_eq!(info.context_window, 1_048_576, "{lookup}");
                assert_eq!(info.max_output_tokens, Some(131_072), "{lookup}");
                assert_eq!(info.supports_vision, expect_vision, "{lookup}");
                assert!(info.supports_tools, "{lookup}");
                assert!(info.supports_streaming, "{lookup}");
                assert!(info.supports_reasoning, "{lookup}");
                assert_eq!(supports_vision(lookup), expect_vision, "{lookup}");
                assert_eq!(max_output_tokens(lookup), Some(131_072), "{lookup}");
            }
        }
    }

    #[test]
    fn metadata_falls_back_for_unlisted_models() {
        assert!(supports_tools("gpt-4o-mini"));
        assert_eq!(max_output_tokens("openai/gpt-4o-mini"), Some(16_384));
        assert!(supports_tools("custom/fixture-engine"));
        assert_eq!(max_output_tokens("custom/fixture-engine"), None);
    }

    #[test]
    fn estimates_include_message_envelopes_and_optional_tool_definitions() {
        let role_only = serde_json::json!({"role": "user"});
        let messages = [
            role_only.clone(),
            serde_json::json!({"role": "user", "content": "abcd"}),
            serde_json::json!({"role": "user", "content": ["éééé", {"count": 2}]}),
        ];
        // The envelope estimates are 4, 8 and 7. The array contributes 1 + 3.
        assert_eq!(estimate_messages_tokens_rough(&messages), 23);

        let tools = [serde_json::json!({"name": "search"})];
        let messages = [role_only];
        // The system prompt and message take 4 + 15 bytes. The tool adds 17.
        assert_eq!(estimate_request_tokens_rough(&messages, "note", None), 5);
        assert_eq!(
            estimate_request_tokens_rough(&messages, "note", Some(&tools)),
            9,
        );
    }

    #[test]
    fn model_switch_preflight_requires_a_target_and_an_estimate() {
        assert!(build_model_switch_preflight_warning(None, "gpt-4o-mini", 0).is_none());
        assert!(build_model_switch_preflight_warning(None, "  ", 300_000).is_none());
        let warning = build_model_switch_preflight_warning(Some("  "), " gpt-4o-mini ", 64_000)
            .expect("the threshold is inclusive");
        assert!(warning.contains("gpt-4o-mini auto-compresses"));
        assert!(!warning.contains("Context window shrinks"));
    }

    #[test]
    fn test_supports_vision() {
        assert!(supports_vision("gpt-4o"));
        assert!(supports_vision("claude-opus-4-6"));
        assert!(supports_vision("xiaomi/mimo-v2.5-pro"));
        assert!(supports_vision("mimo-v2.5"));
        assert!(!supports_vision("deepseek-chat"));
    }

    #[test]
    fn test_get_next_probe_tier() {
        assert_eq!(CONTEXT_PROBE_TIERS[0], 256_000);
        assert_eq!(DEFAULT_FALLBACK_CONTEXT, 256_000);
        assert_eq!(get_next_probe_tier(500_000), Some(256_000));
        assert_eq!(get_next_probe_tier(256_000), Some(128_000));
        assert_eq!(get_next_probe_tier(128_000), Some(64_000));
        assert_eq!(get_next_probe_tier(64_000), Some(32_000));
        assert_eq!(get_next_probe_tier(8_000), None);
    }

    #[test]
    fn test_infer_provider() {
        assert_eq!(
            infer_provider_from_url("https://api.openai.com/v1"),
            Some("openai")
        );
        assert_eq!(
            infer_provider_from_url("https://api.anthropic.com"),
            Some("anthropic")
        );
        assert_eq!(
            infer_provider_from_url("https://bedrock-runtime.us-east-1.amazonaws.com"),
            Some("bedrock")
        );
        assert_eq!(
            infer_provider_from_url("https://open.bigmodel.cn/api/paas/v4"),
            Some("zai")
        );
        assert_eq!(
            infer_provider_from_url("https://api.kimi.com/coding/v1"),
            Some("kimi-coding")
        );
        assert_eq!(
            infer_provider_from_url("https://api.gmi-serving.com/v1"),
            Some("gmi")
        );
        assert_eq!(
            infer_provider_from_url("https://api.arcee.ai/api/v1"),
            Some("arcee")
        );
        assert_eq!(
            infer_provider_from_url("https://api.xiaomimimo.com/v1"),
            Some("xiaomi")
        );
        assert_eq!(
            infer_provider_from_url("https://token-plan-ams.xiaomimimo.com/v1"),
            Some("xiaomi")
        );
        assert_eq!(
            infer_provider_from_url("https://tokenhub.tencentmaas.com/v1"),
            Some("tencent-tokenhub")
        );
        for (url, provider) in [
            ("https://api.inference.wandb.ai/v1", "coreweave"),
            ("https://api.together.ai/v1", "together"),
            ("https://api.reka.ai/v1", "reka"),
            ("https://api.bf16.ai/v1", "bf16"),
        ] {
            assert_eq!(infer_provider_from_url(url), Some(provider), "{url}");
        }
        assert_eq!(infer_provider_from_url("http://localhost:8080"), None);
    }

    #[test]
    fn is_local_endpoint_handles_blank_ipv6_and_invalid_dotted_hosts() {
        assert!(!is_local_endpoint("   "));
        // Bare IPv6 text with a dotted tail fails URL parsing and reaches the IP checks.
        assert!(is_local_endpoint("fe80::1.2.3.4"));
        assert!(is_local_endpoint("fd00::1.2.3.4"));
        assert!(!is_local_endpoint("2001:db8::1.2.3.4"));
        // Dotted IPv4-like hosts that are not valid addresses.
        assert!(is_local_endpoint("10.0.0.999"));
        assert!(is_local_endpoint("172.20.0.999"));
        assert!(is_local_endpoint("192.168.1.999"));
        assert!(is_local_endpoint("100.64.0.999"));
        assert!(!is_local_endpoint("8.8.8.999"));
        assert!(!is_local_endpoint("a.b.c.d"));
    }

    #[test]
    fn test_is_local_endpoint() {
        assert!(is_local_endpoint("http://localhost:8080"));
        assert!(is_local_endpoint("http://127.0.0.1:11434"));
        assert!(is_local_endpoint("ollama"));
        assert!(is_local_endpoint("ollama:11434"));
        assert!(is_local_endpoint("hermes-litellm/v1"));
        assert!(is_local_endpoint("http://gateway:4000/v1"));
        assert!(is_local_endpoint("http://100.64.0.0:11434"));
        assert!(is_local_endpoint("http://100.64.0.1:11434/v1"));
        assert!(is_local_endpoint("http://100.77.243.5:11434"));
        assert!(is_local_endpoint("https://100.100.100.100:443"));
        assert!(is_local_endpoint("https://100.127.255.254:443"));
        assert!(is_local_endpoint("http://100.127.255.255:11434"));
        assert!(!is_local_endpoint("http://100.63.255.255:11434"));
        assert!(!is_local_endpoint("http://100.128.0.1:11434"));
        assert!(!is_local_endpoint("http://100.200.0.1:11434"));
        assert!(!is_local_endpoint("http://99.64.0.1:11434"));
        assert!(!is_local_endpoint("https://api.openai.com"));
    }
}
