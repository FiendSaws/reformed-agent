//! Backward cursor-based transcript paging and direct SQL message counting.

use hermes_core::AgentError;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use super::SessionPersistence;

const MAX_TRANSCRIPT_PAGE_LIMIT: usize = 200;

/// One active transcript row returned by backward cursor paging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptMessageRow {
    pub id: i64,
    pub role: String,
    pub content: Option<String>,
    pub tool_call_id: Option<String>,
    pub name: Option<String>,
    pub created_at: String,
}

/// One page of stored active messages paged backward by row cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackwardTranscriptPage {
    /// Messages in chronological order (oldest first within the page).
    pub messages: Vec<TranscriptMessageRow>,
    /// True when older active rows exist before `next_cursor`.
    pub has_more: bool,
    /// Pass as `before_cursor` on the next request to fetch older rows.
    pub next_cursor: Option<i64>,
}

impl SessionPersistence {
    /// Count active messages in `session_id` directly in SQL without loading rows.
    pub fn count_active_messages(&self, session_id: &str) -> Result<u64, AgentError> {
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE session_id = ?1 AND active = 1",
                params![session_id],
                |row| row.get(0),
            )
            .map_err(|e| AgentError::Io(format!("Failed to count session messages: {e}")))?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// Page stored active transcript rows backward from `before_cursor` (newest-first lookup,
    /// returned in chronological order within the page).
    pub fn load_transcript_page_backward(
        &self,
        session_id: &str,
        before_cursor: Option<i64>,
        limit: usize,
    ) -> Result<BackwardTranscriptPage, AgentError> {
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let page_size = limit.clamp(1, MAX_TRANSCRIPT_PAGE_LIMIT);
        let fetch_limit = (page_size + 1) as i64;
        let mut stmt = conn
            .prepare(
                "SELECT id, role, content, tool_call_id, name, created_at
                 FROM messages
                 WHERE session_id = ?1
                   AND active = 1
                   AND (?2 IS NULL OR id < ?2)
                 ORDER BY id DESC
                 LIMIT ?3",
            )
            .map_err(|e| AgentError::Io(format!("Failed to prepare transcript page query: {e}")))?;

        let mapped = stmt
            .query_map(params![session_id, before_cursor, fetch_limit], |row| {
                Ok(TranscriptMessageRow {
                    id: row.get(0)?,
                    role: row.get(1)?,
                    content: row.get(2)?,
                    tool_call_id: row.get(3)?,
                    name: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })
            .map_err(|e| AgentError::Io(format!("Failed to query transcript page: {e}")))?;

        let mut rows = Vec::new();
        for item in mapped {
            rows.push(
                item.map_err(|e| AgentError::Io(format!("Failed to read transcript row: {e}")))?,
            );
        }

        let has_more = rows.len() > page_size;
        if has_more {
            rows.truncate(page_size);
        }
        let next_cursor = has_more.then(|| rows.last().map(|r| r.id)).flatten();
        rows.reverse();

        Ok(BackwardTranscriptPage {
            messages: rows,
            has_more,
            next_cursor,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_core::Message;
    use tempfile::TempDir;

    #[test]
    fn pages_transcript_backward_by_cursor_and_counts_active_messages() {
        let tmp = TempDir::new().unwrap();
        let store = SessionPersistence::new(tmp.path());

        assert_eq!(store.count_active_messages("empty").unwrap(), 0);
        let empty_page = store
            .load_transcript_page_backward("empty", None, 10)
            .unwrap();
        assert!(empty_page.messages.is_empty());
        assert!(!empty_page.has_more);
        assert_eq!(empty_page.next_cursor, None);

        let msgs = vec![
            Message::user("m1"),
            Message::assistant("m2"),
            Message::user("m3"),
            Message::assistant("m4"),
            Message::user("m5"),
        ];
        store
            .persist_session("s1", &msgs, Some("gpt-5"), Some("cli"), None, None)
            .unwrap();
        assert_eq!(store.count_active_messages("s1").unwrap(), 5);

        let p1 = store.load_transcript_page_backward("s1", None, 2).unwrap();
        assert!(p1.has_more);
        assert_eq!(
            p1.messages
                .iter()
                .filter_map(|m| m.content.as_deref())
                .collect::<Vec<_>>(),
            vec!["m4", "m5"]
        );
        let cursor1 = p1.next_cursor.expect("cursor for older page");

        let p2 = store
            .load_transcript_page_backward("s1", Some(cursor1), 2)
            .unwrap();
        assert!(p2.has_more);
        assert_eq!(
            p2.messages
                .iter()
                .filter_map(|m| m.content.as_deref())
                .collect::<Vec<_>>(),
            vec!["m2", "m3"]
        );
        let cursor2 = p2.next_cursor.expect("cursor for oldest page");

        let p3 = store
            .load_transcript_page_backward("s1", Some(cursor2), 2)
            .unwrap();
        assert!(!p3.has_more);
        assert_eq!(p3.next_cursor, None);
        assert_eq!(
            p3.messages
                .iter()
                .filter_map(|m| m.content.as_deref())
                .collect::<Vec<_>>(),
            vec!["m1"]
        );

        // Exact-size page must report has_more = false (kills `>` -> `>=` mutant).
        let exact = store.load_transcript_page_backward("s1", None, 5).unwrap();
        assert_eq!(exact.messages.len(), 5);
        assert!(!exact.has_more);
        assert_eq!(exact.next_cursor, None);
    }
}
