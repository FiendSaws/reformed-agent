//! Context engine — pluggable context compression for long conversations.
//!
//! Provides a trait-based interface for compressing conversation context when
//! it approaches the model's context window limit.

use async_trait::async_trait;
use serde_json::Value;
use std::time::Duration;

use crate::media_input::{audio_block_token_estimate, is_audio_content_block};
use crate::model_metadata::estimate_tokens_rough;
pub use crate::model_metadata::IMAGE_TOKEN_ESTIMATE;

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ContextError {
    #[error("compression failed: {0}")]
    CompressionFailed(String),

    #[error("context too small to compress ({0} messages)")]
    TooSmall(usize),

    #[error("token estimation error: {0}")]
    TokenEstimation(String),
}

// ---------------------------------------------------------------------------
// ContextEngine trait
// ---------------------------------------------------------------------------

/// Pluggable context compression strategy.
#[async_trait]
pub trait ContextEngine: Send + Sync {
    /// Compress messages to fit within `target_tokens`.
    ///
    /// Returns the compressed messages.  The implementation decides
    /// how to condense — summarization, truncation, importance-based
    /// filtering, or a combination.
    async fn compress(
        &self,
        messages: &[Value],
        target_tokens: u64,
    ) -> Result<Vec<Value>, ContextError>;

    /// Estimate the total token count for a list of messages.
    fn estimate_tokens(&self, messages: &[Value]) -> u64 {
        messages.iter().map(message_payload_tokens).sum()
    }

    /// Name for logging/diagnostics.
    fn name(&self) -> &str;
}

// ---------------------------------------------------------------------------
// DefaultContextEngine — summarization-based compression
// ---------------------------------------------------------------------------

/// Default context engine that compresses by removing older messages
/// and replacing them with a structured summary marker.
pub struct DefaultContextEngine {
    /// Fraction of messages to keep (from the end).
    pub keep_ratio: f64,
    /// Whether to attempt LLM summary generation via optional HTTP endpoint.
    ///
    /// If enabled, the engine reads `HERMES_CONTEXT_SUMMARY_URL` and sends
    /// removed messages to that endpoint. On any failure it falls back to
    /// deterministic heuristic summarization.
    pub use_llm_summary: bool,
}

impl DefaultContextEngine {
    pub fn new() -> Self {
        Self {
            keep_ratio: 0.33,
            use_llm_summary: false,
        }
    }

    pub fn with_keep_ratio(mut self, ratio: f64) -> Self {
        self.keep_ratio = ratio.clamp(0.1, 0.9);
        self
    }

    async fn maybe_generate_summary(
        &self,
        removed_messages: &[Value],
        removed_count: usize,
        removed_tokens: u64,
        keep_count: usize,
    ) -> String {
        if self.use_llm_summary {
            if let Some(summary) = self
                .llm_summary_via_endpoint(removed_messages, removed_count, removed_tokens)
                .await
            {
                return summary;
            }
        }

        self.heuristic_summary(removed_messages, removed_count, removed_tokens, keep_count)
    }

    async fn llm_summary_via_endpoint(
        &self,
        removed_messages: &[Value],
        removed_count: usize,
        removed_tokens: u64,
    ) -> Option<String> {
        let endpoint = std::env::var("HERMES_CONTEXT_SUMMARY_URL").ok()?;
        if endpoint.trim().is_empty() {
            return None;
        }

        let timeout_secs = std::env::var("HERMES_CONTEXT_SUMMARY_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(8)
            .clamp(1, 60);
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout_secs))
            .build()
            .ok()?;
        let payload = serde_json::json!({
            "messages": removed_messages,
            "removed_count": removed_count,
            "removed_tokens": removed_tokens,
            "format": "concise-bullets"
        });
        let response = client.post(endpoint).json(&payload).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let value = response.json::<Value>().await.ok()?;
        let summary = value.get("summary").and_then(|v| v.as_str())?;
        let summary = summary.trim();
        if summary.is_empty() {
            None
        } else {
            Some(summary.to_string())
        }
    }

    fn heuristic_summary(
        &self,
        removed_messages: &[Value],
        removed_count: usize,
        removed_tokens: u64,
        keep_count: usize,
    ) -> String {
        const MAX_SECTION_ITEMS: usize = 4;
        const MAX_ITEM_CHARS: usize = 180;
        const MAX_SUMMARY_CHARS: usize = 1700;

        let mut goals: Vec<String> = Vec::new();
        let mut decisions: Vec<String> = Vec::new();
        let mut tool_outcomes: Vec<String> = Vec::new();

        for msg in removed_messages.iter().rev() {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
            let text = Self::extract_message_text(msg);
            if text.is_empty() {
                continue;
            }
            let concise = Self::truncate_sentence(&text, MAX_ITEM_CHARS);

            match role {
                "user" if goals.len() < MAX_SECTION_ITEMS => {
                    if !goals.contains(&concise) {
                        goals.push(concise);
                    }
                }
                "assistant" if decisions.len() < MAX_SECTION_ITEMS => {
                    if !decisions.contains(&concise) {
                        decisions.push(concise);
                    }
                }
                "tool"
                    if tool_outcomes.len() < MAX_SECTION_ITEMS
                        && !tool_outcomes.contains(&concise) =>
                {
                    tool_outcomes.push(concise);
                }
                _ => {}
            }
        }

        goals.reverse();
        decisions.reverse();
        tool_outcomes.reverse();

        let mut lines: Vec<String> = vec![format!(
            "[Context compressed: {} earlier messages (~{} tokens) summarized. {} messages retained.]",
            removed_count, removed_tokens, keep_count
        )];

        if !goals.is_empty() {
            lines.push("User goals:".to_string());
            for g in &goals {
                lines.push(format!("- {g}"));
            }
        }
        if !decisions.is_empty() {
            lines.push("Assistant trajectory:".to_string());
            for d in &decisions {
                lines.push(format!("- {d}"));
            }
        }
        if !tool_outcomes.is_empty() {
            lines.push("Tool outcomes:".to_string());
            for t in &tool_outcomes {
                lines.push(format!("- {t}"));
            }
        }

        let mut out = lines.join("\n");
        if out.chars().count() > MAX_SUMMARY_CHARS {
            out = out.chars().take(MAX_SUMMARY_CHARS).collect::<String>() + "...";
        }
        out
    }

    fn extract_message_text(msg: &Value) -> String {
        if let Some(s) = msg.get("content").and_then(|c| c.as_str()) {
            return Self::normalize_whitespace(s);
        }
        if let Some(arr) = msg.get("content").and_then(|c| c.as_array()) {
            let text_parts: Vec<String> = arr
                .iter()
                .filter_map(|block| block.get("text").and_then(|t| t.as_str()))
                .map(Self::normalize_whitespace)
                .filter(|s| !s.is_empty())
                .collect();
            return text_parts.join(" ");
        }
        String::new()
    }

    fn normalize_whitespace(input: &str) -> String {
        input.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn truncate_sentence(input: &str, max_chars: usize) -> String {
        if input.is_empty() {
            return String::new();
        }
        let mut clipped = input.to_string();
        if let Some((idx, _)) = input
            .char_indices()
            .find(|(_, c)| matches!(c, '.' | '!' | '?' | '\n'))
        {
            clipped = input[..=idx].to_string();
        }
        if clipped.chars().count() <= max_chars {
            return clipped;
        }
        clipped.chars().take(max_chars).collect::<String>() + "..."
    }
}

impl Default for DefaultContextEngine {
    fn default() -> Self {
        Self::new()
    }
}

// A call and all its results share the call's index. Match by ID so parallel
// results can arrive out of order, even across a system note.
fn message_owners(messages: &[Value]) -> Vec<usize> {
    let mut pending = std::collections::HashMap::new();
    messages
        .iter()
        .enumerate()
        .map(|(i, message)| {
            match message["role"].as_str() {
                Some("assistant") => {
                    if let Some(calls) = message["tool_calls"].as_array() {
                        for id in calls.iter().filter_map(|call| call["id"].as_str()) {
                            pending.insert(id, i);
                        }
                    }
                }
                Some("tool") => {
                    if let Some(owner) = message["tool_call_id"]
                        .as_str()
                        .and_then(|id| pending.remove(id))
                    {
                        return owner;
                    }
                }
                _ => {}
            }
            i
        })
        .collect()
}

// Prefer the complete recent exchange when it fits. Otherwise move the
// summary boundary past every result that belongs to a removed call.
fn summary_cut(tokens: &[u64], owners: &[usize], cut: usize, budget: u64) -> usize {
    let mut before = cut;
    for (i, &owner) in owners.iter().enumerate().rev() {
        if i < before {
            break;
        }
        before = before.min(owner);
    }
    if before == cut || tokens[before..].iter().sum::<u64>() <= budget {
        return before;
    }
    let mut after = cut;
    for (i, &owner) in owners.iter().enumerate().skip(cut) {
        if owner < after {
            after = i + 1;
        }
    }
    after
}

#[async_trait]
impl ContextEngine for DefaultContextEngine {
    async fn compress(
        &self,
        messages: &[Value],
        target_tokens: u64,
    ) -> Result<Vec<Value>, ContextError> {
        if messages.len() <= 2 {
            return Err(ContextError::TooSmall(messages.len()));
        }

        let tokens: Vec<_> = messages.iter().map(message_payload_tokens).collect();
        let current_tokens: u64 = tokens.iter().sum();
        if current_tokens <= target_tokens {
            return Ok(messages.to_vec());
        }

        let owners = message_owners(messages);
        let cut = |at| summary_cut(&tokens, &owners, at, target_tokens);
        let keep_count = 2.max((messages.len() as f64 * self.keep_ratio) as usize);
        let mut removed = cut(messages.len().saturating_sub(keep_count));
        let kept = messages.len() - removed;
        let removed_tokens = tokens[..removed].iter().sum();
        let mut summary = self
            .maybe_generate_summary(&messages[..removed], removed, removed_tokens, kept)
            .await;

        // Decide the final boundary before cloning any retained media.
        if kept > 2 {
            let new_tokens = current_tokens - removed_tokens + estimate_tokens_rough(&summary);
            // Drop the over-budget fraction of the earlier messages, rounded down.
            // Widen the product so a zero target and large payloads are safe.
            let excess = new_tokens.saturating_sub(target_tokens);
            let extra =
                ((kept - 1) as u128 * u128::from(excess) / u128::from(new_tokens.max(1))) as usize;
            let end = cut(removed + extra);
            if end > removed {
                summary.push_str(&format!(
                    "\n[Additional compression: {} more messages removed to fit context window.]",
                    end - removed,
                ));
                removed = end;
            }
        }

        let mut result = Vec::with_capacity(messages.len() - removed + 1);
        result.push(serde_json::json!({"role": "system", "content": summary}));
        result.extend_from_slice(&messages[removed..]);
        Ok(result)
    }

    fn name(&self) -> &str {
        "default"
    }
}

// ---------------------------------------------------------------------------
// ImportanceBasedEngine — token budget with message scoring
// ---------------------------------------------------------------------------

/// Context engine that assigns importance scores to messages and
/// drops the least important ones to fit within the token budget.
pub struct ImportanceBasedEngine {
    /// System messages always have this score.
    pub system_importance: f64,
    /// Recent user messages get boosted importance.
    pub recency_weight: f64,
    /// Tool results get this base importance.
    pub tool_result_importance: f64,
}

impl ImportanceBasedEngine {
    pub fn new() -> Self {
        Self {
            system_importance: 1.0,
            recency_weight: 0.3,
            tool_result_importance: 0.5,
        }
    }

    fn score_message(&self, msg: &Value, index: usize, total: usize) -> f64 {
        let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
        let recency = (index as f64) / (total as f64).max(1.0);

        match role {
            "system" => self.system_importance,
            "tool" => self.tool_result_importance + recency * self.recency_weight,
            "assistant" => 0.6 + recency * self.recency_weight,
            "user" => 0.7 + recency * self.recency_weight,
            _ => 0.3 + recency * self.recency_weight,
        }
    }
}

impl Default for ImportanceBasedEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ContextEngine for ImportanceBasedEngine {
    async fn compress(
        &self,
        messages: &[Value],
        target_tokens: u64,
    ) -> Result<Vec<Value>, ContextError> {
        if messages.len() <= 2 {
            return Err(ContextError::TooSmall(messages.len()));
        }

        let total = messages.len();

        // Score each message
        let mut scored: Vec<(usize, f64, u64)> = messages
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let score = self.score_message(m, i, total);
                let tokens = message_payload_tokens(m);
                (i, score, tokens)
            })
            .collect();

        let owners = message_owners(messages);
        for (i, &owner) in owners.iter().enumerate() {
            if owner != i {
                let (_, score, tokens) = scored[i];
                scored[owner].1 = scored[owner].1.max(score);
                scored[owner].2 += tokens;
            }
        }
        scored.retain(|&(i, _, _)| owners[i] == i);

        // Rank whole exchanges by their most important message.
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        let mut budget = target_tokens;
        let mut keep = vec![false; total];

        for (idx, _, tokens) in scored {
            if tokens <= budget {
                keep[idx] = true;
                budget -= tokens;
            }
        }

        let kept = owners.iter().filter(|&&owner| keep[owner]).count();
        if kept == 0 {
            return Err(ContextError::CompressionFailed(
                "Could not fit any messages within target tokens".into(),
            ));
        }

        let dropped = total - kept;
        let mut result = Vec::with_capacity(kept + 1);

        if dropped > 0 {
            result.push(serde_json::json!({
                "role": "system",
                "content": format!(
                    "[Context compressed: {} of {} messages retained (dropped {} low-priority messages).]",
                    kept, total, dropped,
                ),
            }));
        }

        for (message, owner) in messages.iter().zip(owners) {
            if keep[owner] {
                result.push(message.clone());
            }
        }

        Ok(result)
    }

    fn name(&self) -> &str {
        "importance"
    }
}

// ---------------------------------------------------------------------------
// Token counting helpers
// ---------------------------------------------------------------------------

pub(crate) fn is_image_content_block(block: &Value) -> bool {
    matches!(
        block.get("type").and_then(|t| t.as_str()),
        Some("image") | Some("image_url") | Some("input_image")
    ) || block.get("image_url").is_some()
}

/// Count tokens for content that may be a string or an array of content blocks.
pub fn count_content_tokens(content: &Value) -> u64 {
    if let Some(s) = content.as_str() {
        return estimate_tokens_rough(s);
    }
    if let Some(arr) = content.as_array() {
        return arr
            .iter()
            .map(|block| {
                if is_image_content_block(block) {
                    return IMAGE_TOKEN_ESTIMATE;
                }
                if is_audio_content_block(block) {
                    return audio_block_token_estimate(block);
                }
                if let Some(s) = block.as_str() {
                    return estimate_tokens_rough(s);
                }
                if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                    estimate_tokens_rough(text)
                } else {
                    estimate_tokens_rough(&block.to_string())
                }
            })
            .sum();
    }
    0
}

/// Estimate total tokens for a full message including role overhead.
pub fn estimate_message_tokens(msg: &Value) -> u64 {
    4 + message_payload_tokens(msg)
}

fn message_payload_tokens(msg: &Value) -> u64 {
    let content_tokens = msg.get("content").map(count_content_tokens).unwrap_or(0);
    let tool_calls_tokens = msg
        .get("tool_calls")
        .and_then(|tc| tc.as_array())
        .map(|calls| {
            calls
                .iter()
                .map(|c| estimate_tokens_rough(&c.to_string()))
                .sum::<u64>()
        })
        .unwrap_or(0);

    content_tokens + tool_calls_tokens
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn the_second_cut_prices_the_summary_and_the_remaining_payload_once() {
        let engine = DefaultContextEngine::new().with_keep_ratio(0.9);
        let mut messages = vec![json!({"role":"user","content":[{"type":"image_url"}]})];
        messages.extend((0..6).map(|i| json!({"role":"user","content":i.to_string().repeat(72)})));

        let first = engine
            .compress(&messages, IMAGE_TOKEN_ESTIMATE)
            .await
            .unwrap();
        assert_eq!(first[1..], messages[1..]);
        assert!(!first[0]["content"]
            .as_str()
            .unwrap()
            .contains("Additional compression"));
        let cost = engine.estimate_tokens(&first);
        // Five messages are eligible for the second cut. At 104/130 tokens
        // the previous floating-point ratio dropped zero instead of one.
        assert_eq!(cost, 130);
        for (budget, kept) in [(cost, 6), (104, 5), (cost / 2, 4), (1, 2), (0, 1)] {
            let compressed = engine.compress(&messages, budget).await.unwrap();
            assert_eq!(
                compressed[1..],
                messages[messages.len() - kept..],
                "{budget}"
            );
        }

        let minimal = engine.compress(&messages[..3], 0).await.unwrap();
        assert_eq!(minimal[1..], messages[1..3]);
    }

    #[tokio::test]
    async fn importance_keeps_the_note_without_buying_half_the_parallel_exchange() {
        let messages = [
            json!({"role":"assistant","tool_calls":[{"id":"a"},{"id":"b"}]}),
            json!({"role":"tool","tool_call_id":"a","content":"x"}),
            json!({"role":"system","content":"note"}),
            json!({"role":"tool","tool_call_id":"b","content":"y".repeat(100)}),
        ];
        let engine = ImportanceBasedEngine::new();
        let budget = engine.estimate_tokens(&messages) - 1;
        let kept = engine.compress(&messages, budget).await.unwrap();
        assert_eq!(kept[1..], messages[2..3]);
        assert_eq!(
            engine.compress(&messages, budget + 1).await.unwrap(),
            messages
        );
    }

    fn tool_turn() -> [Value; 3] {
        [
            json!({"role":"assistant","content":null,"tool_calls":[
                {"id":"c1","type":"function","function":{"name":"lookup","arguments":"{}"}}
            ]}),
            json!({"role":"tool","tool_call_id":"c1","content":"ok"}),
            json!({"role":"user","content":"next"}),
        ]
    }

    #[tokio::test]
    async fn default_compression_never_orphans_the_result_of_an_expensive_call() {
        let messages = tool_turn();
        let compressed = DefaultContextEngine::new()
            .compress(&messages, 2)
            .await
            .unwrap();
        assert_eq!(compressed[0]["role"], "system");
        assert_eq!(compressed[1..], messages[2..]);
    }

    #[tokio::test]
    async fn importance_compression_never_orphans_the_result_of_an_expensive_call() {
        let messages = tool_turn();
        let compressed = ImportanceBasedEngine::new()
            .compress(&messages, 2)
            .await
            .unwrap();
        assert_eq!(compressed[0]["role"], "system");
        assert_eq!(compressed[1..], messages[2..]);
    }

    #[tokio::test]
    async fn the_second_summary_cut_also_keeps_tool_exchanges_whole() {
        let mut messages = vec![json!({"role":"user","content":"old"})];
        messages.extend(tool_turn());
        let compressed = DefaultContextEngine::new()
            .with_keep_ratio(0.9)
            .compress(&messages, 2)
            .await
            .unwrap();
        assert_eq!(compressed[1..], messages[3..]);
    }

    #[tokio::test]
    async fn parallel_results_and_their_call_survive_a_cut_through_the_batch() {
        let messages = [
            json!({"role":"user","content":"old".repeat(150)}),
            json!({"role":"assistant","tool_calls":[{"id":"a"},{"id":"b"}]}),
            json!({"role":"system","content":"note"}),
            json!({"role":"tool","tool_call_id":"b","content":"B"}),
            json!({"role":"tool","tool_call_id":"a","content":"A"}),
        ];
        let default = DefaultContextEngine::new();
        let importance = ImportanceBasedEngine::new();
        let budget = default.estimate_tokens(&messages[1..]);
        for engine in [&default as &dyn ContextEngine, &importance] {
            let kept = engine.compress(&messages, budget).await.unwrap();
            assert_eq!(kept[1..], messages[1..]);
            assert_eq!(
                engine.compress(&messages[1..], budget).await.unwrap(),
                messages[1..]
            );
        }
    }

    #[tokio::test]
    async fn compression_prices_mixed_content_by_duration_before_selecting_messages() {
        let audio = json!({"role":"user","content":[
            {"type":"input_audio","input_audio":{"duration_secs":12.5, "data":"fixture"}},
            {"type":"text", "text":"note"}
        ]});
        let messages = [
            audio,
            json!({"role":"assistant","content":"done"}),
            json!({"role":"user","content":"next"}),
        ];
        let engine = DefaultContextEngine::new();
        assert_eq!(engine.estimate_tokens(&messages), 128);
        let summary = engine.compress(&messages, 100).await.unwrap();
        assert!(summary[0]["content"]
            .as_str()
            .unwrap()
            .contains("~126 tokens"));
        let selected = ImportanceBasedEngine::new()
            .compress(&messages, 2)
            .await
            .unwrap();
        assert_eq!(selected[1..], messages[1..]);
    }

    #[test]
    fn heuristic_summary_without_text_keeps_only_the_header() {
        let engine = DefaultContextEngine::new();
        let removed = [
            json!({"role": "system", "content": "rules"}),
            json!({"role": "user", "content": "   "}),
            json!({"role": "assistant", "content": {"kind": "image"}}),
            json!({"role": "tool", "content": [{"text": " "}]}),
        ];
        let summary = engine.heuristic_summary(&removed, 4, 20, 1);
        assert_eq!(
            summary,
            "[Context compressed: 4 earlier messages (~20 tokens) summarized. 1 messages retained.]"
        );
        assert_eq!(DefaultContextEngine::truncate_sentence("", 10), "");
    }

    #[tokio::test]
    async fn llm_summary_via_endpoint_ignores_blank_url() {
        let engine = DefaultContextEngine::new();
        std::env::set_var("HERMES_CONTEXT_SUMMARY_URL", "   ");
        let summary = engine.llm_summary_via_endpoint(&[], 0, 0).await;
        std::env::remove_var("HERMES_CONTEXT_SUMMARY_URL");
        assert!(summary.is_none());
    }

    #[tokio::test]
    async fn compression_caps_a_multibyte_summary_and_keeps_the_recent_turn() {
        let engine = DefaultContextEngine::new().with_keep_ratio(0.1);
        let mut messages = Vec::new();
        for role in ["user", "assistant", "tool"] {
            for index in 1..=4 {
                messages.push(json!({
                    "role": role,
                    "content": format!("{role}-{index} {}", "界".repeat(180)),
                }));
            }
        }
        messages.extend([
            json!({"role":"tool","content":null}),
            json!({"role":"user","content":"Recent question"}),
            json!({"role":"assistant","content":"Recent answer"}),
        ]);

        let compressed = engine.compress(&messages, 1).await.unwrap();
        let summary = compressed[0]["content"].as_str().unwrap();
        assert!(summary.contains("13 earlier messages"));
        assert!(summary.contains("User goals:\n- user-1"));
        assert!(summary.contains("Assistant trajectory:\n- assistant-1"));
        assert!(summary.contains("Tool outcomes:\n- tool-1"));
        assert!(summary.ends_with("..."));
        assert_eq!(summary.chars().count(), 1703);
        assert_eq!(compressed[1..], messages[13..]);
    }

    #[tokio::test]
    async fn default_compression_trims_again_when_the_first_result_exceeds_the_budget() {
        let engine = DefaultContextEngine::new().with_keep_ratio(0.9);
        let messages = make_messages(10);

        let compressed = engine.compress(&messages, 1).await.unwrap();
        assert_eq!(engine.name(), "default");
        let summary = compressed[0]["content"].as_str().unwrap();
        assert!(summary.contains("1 earlier messages"));
        assert!(summary.contains("Additional compression: 7 more messages removed"));
        assert_eq!(compressed[1..], messages[8..]);
    }

    #[tokio::test]
    async fn importance_compression_keeps_priority_messages_in_their_original_order() {
        let engine = ImportanceBasedEngine::default();
        let messages = [
            json!({"role":"tool","content":"old tool output"}),
            json!({"role":"user","content":"Next"}),
            json!({"role":"assistant","content":"old assistant reply"}),
            json!({"role":"custom","content":"lower-priority note"}),
            json!({"role":"system","content":"Keep"}),
        ];

        assert_eq!(engine.name(), "importance");
        assert!(matches!(
            engine.compress(&messages[..2], 2).await,
            Err(ContextError::TooSmall(2))
        ));
        assert!(matches!(
            engine.compress(&messages, 0).await,
            Err(ContextError::CompressionFailed(_))
        ));

        let compressed = engine.compress(&messages, 2).await.unwrap();
        assert!(compressed[0]["content"]
            .as_str()
            .unwrap()
            .contains("2 of 5 messages retained"));
        assert_eq!(compressed[1..], [messages[1].clone(), messages[4].clone()]);
    }

    #[tokio::test]
    async fn compression_summarises_mixed_content_and_preserves_the_recent_turn() {
        let engine = DefaultContextEngine::default().with_keep_ratio(0.1);
        let long_outcome = "é".repeat(200);
        let messages = [
            json!({"role": "user", "content": "Review  the fixture"}),
            json!({"role": "user", "content": [
                {"type": "text", "text": "Review"},
                {"type": "image_url", "image_url": {"url": "fixture-image"}},
                {"type": "text", "text": "the\nfixture"}
            ]}),
            json!({"role": "assistant", "content": [
                {"type": "text", "text": "Use the local index."},
                {"type": "text", "text": "Follow-up detail."}
            ]}),
            json!({"role": "tool", "content": long_outcome}),
            json!({"role": "tool", "content": [{"type": "image_url"}]}),
            json!({"role": "system", "content": "Uncategorised fixture"}),
            json!({"role": "user", "content": "Recent question"}),
            json!({"role": "assistant", "content": "Recent answer"}),
        ];

        let compressed = engine.compress(&messages, 1).await.unwrap();
        assert_eq!(compressed[0]["role"], "system");
        let summary = compressed[0]["content"].as_str().unwrap();
        assert!(summary.contains("6 earlier messages"));
        assert!(summary.contains("2 messages retained"));
        assert!(summary.contains("User goals:\n- Review the fixture"));
        assert_eq!(summary.matches("Review the fixture").count(), 1);
        assert!(summary.contains("Assistant trajectory:\n- Use the local index."));
        assert!(!summary.contains("Follow-up detail"));
        assert!(summary.ends_with(&format!("Tool outcomes:\n- {}...", "é".repeat(180))));
        assert!(!summary.contains("fixture-image"));
        assert!(!summary.contains("Uncategorised fixture"));
        assert_eq!(compressed[1..], messages[6..]);
    }

    fn make_messages(count: usize) -> Vec<Value> {
        (0..count)
            .map(|i| {
                json!({
                    "role": if i % 2 == 0 { "user" } else { "assistant" },
                    "content": format!("Message {} with some content to make it longer for token estimation purposes and testing", i),
                })
            })
            .collect()
    }

    #[tokio::test]
    async fn test_default_engine_compress() {
        let engine = DefaultContextEngine::new();
        let messages = make_messages(20);
        let result = engine.compress(&messages, 100).await.unwrap();
        assert!(result.len() < 20);
        assert!(result[0]
            .get("content")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("compressed"));
    }

    #[tokio::test]
    async fn test_default_engine_no_compress_needed() {
        let engine = DefaultContextEngine::new();
        let messages = make_messages(3);
        let result = engine.compress(&messages, 10_000).await.unwrap();
        assert_eq!(result.len(), 3); // No compression needed
    }

    #[tokio::test]
    async fn test_default_engine_too_small() {
        let engine = DefaultContextEngine::new();
        let messages = make_messages(2);
        assert!(engine.compress(&messages, 10).await.is_err());
    }

    #[tokio::test]
    async fn test_importance_engine() {
        let engine = ImportanceBasedEngine::new();
        let messages = make_messages(20);
        let result = engine.compress(&messages, 200).await.unwrap();
        assert!(result.len() < 20);
    }

    #[test]
    fn test_count_content_tokens() {
        assert!(count_content_tokens(&json!("hello world")) > 0);
        assert!(
            count_content_tokens(&json!([
                {"type": "text", "text": "hello"},
                {"type": "text", "text": "world"},
            ])) > 0
        );
    }

    #[test]
    fn image_blocks_charge_fixed_budget_without_counting_base64_payload() {
        let huge_data = format!("data:image/png;base64,{}", "a".repeat(100_000));
        let content = json!([
            {"type": "text", "text": "look at this"},
            {"type": "image_url", "image_url": {"url": huge_data}},
            {"type": "input_image", "image_url": "https://example.com/a.png"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "b".repeat(100_000)}}
        ]);
        let text_only = estimate_tokens_rough("look at this");
        assert_eq!(
            count_content_tokens(&content),
            text_only + IMAGE_TOKEN_ESTIMATE * 3
        );
    }

    #[test]
    fn mixed_content_blocks_count_text_and_bare_strings() {
        let content = json!([
            {"type": "text", "text": "hello"},
            "world",
            {"type": "tool_result", "value": "ok"}
        ]);
        let estimate = count_content_tokens(&content);
        assert!(estimate >= estimate_tokens_rough("hello") + estimate_tokens_rough("world"));
    }

    #[test]
    fn test_estimate_message_tokens() {
        let msg = json!({"role": "user", "content": "hello world"});
        assert_eq!(
            estimate_message_tokens(&msg),
            4 + estimate_tokens_rough("hello world")
        );
    }

    #[test]
    fn estimate_message_tokens_counts_tool_calls_without_text() {
        let calls = json!([
            {"id": "call_1", "function": {"name": "show_status", "arguments": "{}"}},
            {"id": "call_2", "function": {"name": "list_labels", "arguments": "{}"}}
        ]);
        let first = estimate_tokens_rough(&calls[0].to_string());
        let second = estimate_tokens_rough(&calls[1].to_string());
        let msg = json!({"role": "assistant", "content": null, "tool_calls": calls});
        assert_eq!(estimate_message_tokens(&msg), 4 + first + second);
        assert_eq!(
            DefaultContextEngine::new().estimate_tokens(&[msg]),
            first + second
        );
    }

    #[test]
    fn estimate_message_tokens_distinguishes_signed_zero_and_scalar_forms() {
        // The 28-character block with 0.0 costs 7 tokens plus 4 for the role.
        // The minus sign starts another token. Revisit both after other scalars.
        for (amount, expected) in [
            (json!(0.0), 11),
            (json!(-0.0), 12),
            (json!(0), 11),
            (json!(-1.0), 12),
            (json!(false), 12),
            (json!(0.0), 11),
            (json!(-0.0), 12),
        ] {
            let message = json!({
                "role": "tool",
                "content": [{"type": "data", "amount": amount}]
            });
            assert_eq!(estimate_message_tokens(&message), expected, "{message}");
        }
    }

    #[test]
    fn count_content_tokens_prices_audio_blocks_by_duration_not_base64() {
        let payload = "A".repeat(40_000);
        let content = json!([
            {"type": "text", "text": "listen"},
            {"type": "input_audio", "input_audio": {"data": payload, "format": "mp3", "duration_secs": 3.0}}
        ]);
        let estimate = count_content_tokens(&content);
        assert_eq!(estimate, estimate_tokens_rough("listen") + 30);
    }
}
