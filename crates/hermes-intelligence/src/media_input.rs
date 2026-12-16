//! Native audio and video input capability, wire-mode selection, and duration-based
//! context token pricing (GPT-6.3 Astra and peers).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Audio file extensions recognised for native audio input.
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "wav", "mp3", "m4a", "aac", "ogg", "oga", "opus", "flac", "weba", "aiff", "aif", "amr",
];

/// Video file extensions recognised for native video input (sampled frames + audio).
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "m4v", "mkv", "avi", "mpeg", "mpg", "3gp", "wmv", "flv", "webm",
];

/// Approximate context tokens charged per second of native audio (~10 tok/s).
pub const AUDIO_TOKENS_PER_SECOND: f64 = 10.0;

/// Fallback token estimate for an `input_audio` block whose duration is unknown.
pub const DEFAULT_AUDIO_TOKEN_ESTIMATE: u64 = 100;

/// Maximum duration in seconds accepted for inline native audio (20 minutes).
pub const MAX_AUDIO_DURATION_SECS: f64 = 1_200.0;

/// Maximum inline payload size in bytes (50 MiB).
pub const MAX_INLINE_MEDIA_BYTES: usize = 50 * 1024 * 1024;

/// Media attachment category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Audio,
    Video,
}

/// Configured media input mode (`agent.audio_input_mode` / `agent.video_input_mode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaInputMode {
    #[default]
    Auto,
    Native,
    Text,
}

impl MediaInputMode {
    /// Parse a case-insensitive mode name (`auto`, `native`, `text`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "native" => Some(Self::Native),
            "text" => Some(Self::Text),
            _ => None,
        }
    }
}

/// Resolved delivery mode for a media attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedMediaMode {
    Native,
    Text,
}

/// Wire protocol family carrying the turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaWireFormat {
    ChatCompletions,
    CodexResponses,
    AnthropicMessages,
    CodexAppServer,
    Other,
}

impl MediaWireFormat {
    /// True when the wire protocol carries inline `input_audio` / sampled-video parts.
    pub fn supports_native_media(self) -> bool {
        matches!(self, Self::ChatCompletions | Self::CodexResponses)
    }
}

/// Strip optional `provider/` or `provider:` prefix to inspect the canonical model name.
fn canonical_model_leaf(model: &str) -> String {
    let trimmed = model.trim().to_ascii_lowercase();
    let after_slash = trimmed.rsplit('/').next().unwrap_or(&trimmed);
    after_slash
        .rsplit(':')
        .next()
        .unwrap_or(after_slash)
        .to_string()
}

/// True when `model` natively accepts inline audio input (GPT-6.3 Astra and peers).
pub fn model_supports_native_audio(model: &str) -> bool {
    let leaf = canonical_model_leaf(model);
    matches!(leaf.as_str(), "gpt-6.3" | "gpt-4o-audio" | "gemini-3")
        || leaf.starts_with("gpt-6.3-")
        || leaf.starts_with("gpt-4o-audio-")
        || leaf.starts_with("gemini-2.")
        || leaf.starts_with("gemini-3-")
        || leaf.starts_with("gemini-3.")
}

/// Decide whether a media attachment should be sent natively or as a text path note.
pub fn decide_media_input_mode(
    _kind: MediaKind,
    mode: MediaInputMode,
    model_supports_media: bool,
    wire: MediaWireFormat,
) -> ResolvedMediaMode {
    if !wire.supports_native_media() {
        return ResolvedMediaMode::Text;
    }
    match mode {
        MediaInputMode::Text => ResolvedMediaMode::Text,
        MediaInputMode::Native => ResolvedMediaMode::Native,
        MediaInputMode::Auto => {
            if model_supports_media {
                ResolvedMediaMode::Native
            } else {
                ResolvedMediaMode::Text
            }
        }
    }
}

/// Estimate context tokens for an audio clip by duration rather than base64 length.
pub fn audio_context_tokens(duration_secs: f64) -> u64 {
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return DEFAULT_AUDIO_TOKEN_ESTIMATE;
    }
    let clamped = duration_secs.min(MAX_AUDIO_DURATION_SECS);
    ((clamped * AUDIO_TOKENS_PER_SECOND).ceil() as u64).max(1)
}

/// True when a content block represents native audio (`input_audio` / `audio`).
pub fn is_audio_content_block(block: &Value) -> bool {
    matches!(
        block.get("type").and_then(|t| t.as_str()),
        Some("input_audio") | Some("audio")
    ) || block.get("input_audio").is_some()
}

/// Estimate context tokens for a single audio content block without counting raw base64 bytes.
pub fn audio_block_token_estimate(block: &Value) -> u64 {
    let duration = block
        .get("duration_secs")
        .and_then(Value::as_f64)
        .or_else(|| {
            block
                .get("input_audio")
                .and_then(|inner| inner.get("duration_secs"))
                .and_then(Value::as_f64)
        });
    duration.map_or(DEFAULT_AUDIO_TOKEN_ESTIMATE, audio_context_tokens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn media_input_mode_parses_and_decides_wire_and_catalog_gates() {
        assert_eq!(MediaInputMode::parse("AUTO"), Some(MediaInputMode::Auto));
        assert_eq!(
            MediaInputMode::parse(" native "),
            Some(MediaInputMode::Native)
        );
        assert_eq!(MediaInputMode::parse("text"), Some(MediaInputMode::Text));
        assert_eq!(MediaInputMode::parse("bogus"), None);

        assert_eq!(MAX_INLINE_MEDIA_BYTES, 52_428_800);
        assert!(model_supports_native_audio("gpt-6.3"));
        assert!(model_supports_native_audio("gpt-6.3-astra"));
        assert!(model_supports_native_audio("openai/gpt-6.3-astra"));
        assert!(model_supports_native_audio("openai:gpt-6.3-astra-preview"));
        assert!(model_supports_native_audio("gpt-4o-audio"));
        assert!(model_supports_native_audio("gpt-4o-audio-preview"));
        assert!(model_supports_native_audio("gemini-2.5-pro"));
        assert!(model_supports_native_audio("gemini-3"));
        assert!(model_supports_native_audio("gemini-3-flash"));
        assert!(model_supports_native_audio("gemini-3.5-pro"));
        assert!(!model_supports_native_audio("not-gpt-6.3"));
        assert!(!model_supports_native_audio("my-gpt-6.3-astra-clone"));
        assert!(!model_supports_native_audio("plain-model"));

        assert_eq!(
            decide_media_input_mode(
                MediaKind::Audio,
                MediaInputMode::Auto,
                true,
                MediaWireFormat::CodexResponses,
            ),
            ResolvedMediaMode::Native
        );
        assert_eq!(
            decide_media_input_mode(
                MediaKind::Audio,
                MediaInputMode::Auto,
                false,
                MediaWireFormat::CodexResponses,
            ),
            ResolvedMediaMode::Text
        );
        assert_eq!(
            decide_media_input_mode(
                MediaKind::Audio,
                MediaInputMode::Native,
                false,
                MediaWireFormat::ChatCompletions,
            ),
            ResolvedMediaMode::Native
        );
        assert_eq!(
            decide_media_input_mode(
                MediaKind::Audio,
                MediaInputMode::Text,
                true,
                MediaWireFormat::CodexResponses,
            ),
            ResolvedMediaMode::Text
        );
        assert_eq!(
            decide_media_input_mode(
                MediaKind::Audio,
                MediaInputMode::Native,
                true,
                MediaWireFormat::AnthropicMessages,
            ),
            ResolvedMediaMode::Text
        );
        assert_eq!(
            decide_media_input_mode(
                MediaKind::Video,
                MediaInputMode::Native,
                true,
                MediaWireFormat::CodexAppServer,
            ),
            ResolvedMediaMode::Text
        );
    }

    #[test]
    fn audio_is_priced_by_duration_not_base64_payload() {
        assert_eq!(audio_context_tokens(3.0), 30);
        assert_eq!(audio_context_tokens(0.0), DEFAULT_AUDIO_TOKEN_ESTIMATE);
        assert_eq!(audio_context_tokens(f64::NAN), DEFAULT_AUDIO_TOKEN_ESTIMATE);
        assert_eq!(audio_context_tokens(9_999.0), 12_000);

        let big_b64 = "A".repeat(40_000);
        let with_duration = json!({
            "type": "input_audio",
            "input_audio": { "data": big_b64, "format": "mp3", "duration_secs": 3.0 }
        });
        assert!(is_audio_content_block(&with_duration));
        assert!(is_audio_content_block(&json!({ "type": "audio" })));
        assert!(is_audio_content_block(
            &json!({ "input_audio": { "data": "AA" } })
        ));
        assert!(!is_audio_content_block(
            &json!({ "type": "text", "text": "hi" })
        ));
        assert_eq!(audio_block_token_estimate(&with_duration), 30);

        let without_duration = json!({
            "type": "input_audio",
            "input_audio": { "data": big_b64, "format": "wav" }
        });
        assert_eq!(
            audio_block_token_estimate(&without_duration),
            DEFAULT_AUDIO_TOKEN_ESTIMATE
        );
    }
}
