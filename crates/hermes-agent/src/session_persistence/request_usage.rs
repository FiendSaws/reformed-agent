//! Per-request token and prompt-cache usage persistence in `sessions.db`.

use hermes_core::{AgentError, UsageStats};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use super::SessionPersistence;

/// One persisted LLM request's token and prompt-cache usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestUsageRecord {
    pub id: i64,
    pub session_id: String,
    pub provider: String,
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub created_at: String,
}

/// Aggregated token and prompt-cache usage for a single session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionUsageSummary {
    pub request_count: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

fn checked_i64(field: &str, value: u64) -> Result<i64, AgentError> {
    i64::try_from(value)
        .map_err(|_| AgentError::Config(format!("Invalid {field}: {value} exceeds i64::MAX")))
}

fn clamp_limit_i64(limit: usize) -> i64 {
    i64::try_from(limit.max(1)).unwrap_or(i64::MAX)
}

fn nonneg_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

impl SessionPersistence {
    /// Persist one LLM request's token and prompt-cache usage for `session_id`.
    pub fn record_request_usage(
        &self,
        session_id: &str,
        provider: &str,
        model: &str,
        usage: &UsageStats,
    ) -> Result<i64, AgentError> {
        let prompt_tokens = checked_i64("prompt_tokens", usage.prompt_tokens)?;
        let completion_tokens = checked_i64("completion_tokens", usage.completion_tokens)?;
        let cache_read_tokens = checked_i64("cache_read_tokens", usage.cache_read_tokens)?;
        let cache_write_tokens = checked_i64("cache_write_tokens", usage.cache_write_tokens)?;
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let now = hermes_core::time::now_rfc3339();
        conn.execute(
            "INSERT INTO request_usage (
                session_id, provider, model,
                prompt_tokens, completion_tokens,
                cache_read_tokens, cache_write_tokens, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session_id,
                provider,
                model,
                prompt_tokens,
                completion_tokens,
                cache_read_tokens,
                cache_write_tokens,
                now,
            ],
        )
        .map_err(|e| AgentError::Io(format!("Failed to record request usage: {e}")))?;
        Ok(conn.last_insert_rowid())
    }

    /// Return up to `limit` persisted request-usage rows for `session_id`, newest first.
    pub fn list_request_usage(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<RequestUsageRecord>, AgentError> {
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let cap = clamp_limit_i64(limit);
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, provider, model,
                        prompt_tokens, completion_tokens,
                        cache_read_tokens, cache_write_tokens, created_at
                 FROM request_usage
                 WHERE session_id = ?1
                 ORDER BY id DESC
                 LIMIT ?2",
            )
            .map_err(|e| AgentError::Io(format!("Failed to prepare request usage query: {e}")))?;
        let rows = stmt
            .query_map(params![session_id, cap], |row| {
                Ok(RequestUsageRecord {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    provider: row.get(2)?,
                    model: row.get(3)?,
                    prompt_tokens: nonneg_u64(row.get(4)?),
                    completion_tokens: nonneg_u64(row.get(5)?),
                    cache_read_tokens: nonneg_u64(row.get(6)?),
                    cache_write_tokens: nonneg_u64(row.get(7)?),
                    created_at: row.get(8)?,
                })
            })
            .map_err(|e| AgentError::Io(format!("Failed to query request usage: {e}")))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| AgentError::Io(format!("Failed to read usage row: {e}")))?);
        }
        Ok(out)
    }

    /// Summarize all persisted request-usage rows for `session_id` without SQLite integer overflow.
    pub fn summarize_session_usage(
        &self,
        session_id: &str,
    ) -> Result<SessionUsageSummary, AgentError> {
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let mut stmt = conn
            .prepare(
                "SELECT prompt_tokens, completion_tokens, cache_read_tokens, cache_write_tokens
                 FROM request_usage
                 WHERE session_id = ?1",
            )
            .map_err(|e| AgentError::Io(format!("Failed to prepare session usage summary: {e}")))?;
        let mut rows = stmt
            .query(params![session_id])
            .map_err(|e| AgentError::Io(format!("Failed to query session usage summary: {e}")))?;
        let mut summary = SessionUsageSummary::default();
        while let Some(row) = rows
            .next()
            .map_err(|e| AgentError::Io(format!("Failed to read usage summary row: {e}")))?
        {
            let p: i64 = row
                .get(0)
                .map_err(|e| AgentError::Io(format!("Failed to read prompt_tokens: {e}")))?;
            let c: i64 = row
                .get(1)
                .map_err(|e| AgentError::Io(format!("Failed to read completion_tokens: {e}")))?;
            let cr: i64 = row
                .get(2)
                .map_err(|e| AgentError::Io(format!("Failed to read cache_read_tokens: {e}")))?;
            let cw: i64 = row
                .get(3)
                .map_err(|e| AgentError::Io(format!("Failed to read cache_write_tokens: {e}")))?;
            summary.request_count = summary.request_count.saturating_add(1);
            summary.prompt_tokens = summary.prompt_tokens.saturating_add(nonneg_u64(p));
            summary.completion_tokens = summary.completion_tokens.saturating_add(nonneg_u64(c));
            summary.cache_read_tokens = summary.cache_read_tokens.saturating_add(nonneg_u64(cr));
            summary.cache_write_tokens = summary.cache_write_tokens.saturating_add(nonneg_u64(cw));
        }
        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn records_lists_and_summarizes_per_request_prompt_cache_usage() {
        let tmp = TempDir::new().unwrap();
        let store = SessionPersistence::new(tmp.path());

        let empty = store.summarize_session_usage("sess-1").unwrap();
        assert_eq!(empty, SessionUsageSummary::default());
        assert!(store.list_request_usage("sess-1", 10).unwrap().is_empty());

        let u1 = UsageStats {
            prompt_tokens: 1_200,
            completion_tokens: 300,
            total_tokens: 1_500,
            estimated_cost: None,
            cache_read_tokens: 800,
            cache_write_tokens: 400,
        };
        let u2 = UsageStats {
            prompt_tokens: 2_000,
            completion_tokens: 500,
            total_tokens: 2_500,
            estimated_cost: None,
            cache_read_tokens: 1_800,
            cache_write_tokens: 0,
        };
        let id1 = store
            .record_request_usage("sess-1", "anthropic", "claude-sonnet", &u1)
            .unwrap();
        let id2 = store
            .record_request_usage("sess-1", "anthropic", "claude-sonnet", &u2)
            .unwrap();
        assert!(id2 > id1);

        // Other session stays isolated.
        store
            .record_request_usage("sess-other", "openai", "gpt-5", &u1)
            .unwrap();

        let listed = store.list_request_usage("sess-1", 10).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, id2);
        assert_eq!(listed[0].cache_read_tokens, 1_800);
        assert_eq!(listed[1].id, id1);
        assert_eq!(listed[1].cache_write_tokens, 400);

        let limited = store.list_request_usage("sess-1", 1).unwrap();
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].id, id2);

        let summary = store.summarize_session_usage("sess-1").unwrap();
        assert_eq!(
            summary,
            SessionUsageSummary {
                request_count: 2,
                prompt_tokens: 3_200,
                completion_tokens: 800,
                cache_read_tokens: 2_600,
                cache_write_tokens: 400,
            }
        );
    }

    #[test]
    fn rejects_values_above_i64_max_and_aggregates_without_sqlite_overflow() {
        let tmp = TempDir::new().unwrap();
        let store = SessionPersistence::new(tmp.path());

        let oversized = UsageStats {
            prompt_tokens: u64::MAX,
            completion_tokens: 1,
            total_tokens: u64::MAX,
            estimated_cost: None,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        };
        let err = store
            .record_request_usage("sess-overflow", "openai", "gpt-5", &oversized)
            .unwrap_err();
        assert!(matches!(err, AgentError::Config(_)), "{err:?}");
        assert!(store
            .list_request_usage("sess-overflow", 10)
            .unwrap()
            .is_empty());

        let max_valid = UsageStats {
            prompt_tokens: i64::MAX as u64,
            completion_tokens: i64::MAX as u64,
            total_tokens: u64::MAX,
            estimated_cost: None,
            cache_read_tokens: i64::MAX as u64,
            cache_write_tokens: i64::MAX as u64,
        };
        store
            .record_request_usage("sess-overflow", "openai", "gpt-5", &max_valid)
            .unwrap();
        store
            .record_request_usage("sess-overflow", "openai", "gpt-5", &max_valid)
            .unwrap();

        let expected = (i64::MAX as u64) * 2;
        let summary = store.summarize_session_usage("sess-overflow").unwrap();
        assert_eq!(
            summary,
            SessionUsageSummary {
                request_count: 2,
                prompt_tokens: expected,
                completion_tokens: expected,
                cache_read_tokens: expected,
                cache_write_tokens: expected,
            }
        );
    }
}
