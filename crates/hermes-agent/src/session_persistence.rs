//! Session persistence — save and load conversation sessions.
//!
//! Provides SQLite-backed session storage with optional FTS5 indexing for search,
//! human-readable markdown session logs, and trajectory format for RL training.
//!
//! Corresponds to Python `run_agent.py`'s `_persist_session`, `_save_session_log`,
//! and `_save_trajectory` methods.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

use hermes_core::{AgentError, AgentResult, Message, MessageRole};
use jiff::{SignedDuration, Timestamp};

mod request_usage;
pub use request_usage::{RequestUsageRecord, SessionUsageSummary};
mod transcript_paging;
pub use transcript_paging::{BackwardTranscriptPage, TranscriptMessageRow};

// ---------------------------------------------------------------------------
// SessionPersistence
// ---------------------------------------------------------------------------

/// Join leading consecutive system messages (Python `_cached_system_prompt` / Anthropic prefix parity for persistence).
pub fn leading_system_prompt_for_persist(messages: &[Message]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for m in messages {
        if m.role != MessageRole::System {
            break;
        }
        if let Some(c) = m
            .content
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(c.to_string());
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

/// Save a gateway or HTTP API run as session `session_key` under `home` with
/// [`SessionPersistence::persist_agent_result`]. A blank `home` or
/// `session_key` saves nothing. A failed save is logged as a warning and the
/// reply still goes out.
pub fn persist_gateway_result(
    home: Option<&str>,
    session_key: &str,
    result: &AgentResult,
    model: &str,
    platform: &str,
) {
    let Some(home) = home.map(str::trim).filter(|h| !h.is_empty()) else {
        return;
    };
    if session_key.trim().is_empty() {
        return;
    }
    if let Err(err) = SessionPersistence::new(home).persist_agent_result(
        session_key,
        result,
        Some(model),
        Some(platform),
    ) {
        // The session key can carry a chat or user id, so it stays out of the log.
        tracing::warn!("failed to save a {} session: {}", platform, err);
    }
}

/// Manages session persistence to SQLite and markdown log files.
pub struct SessionPersistence {
    /// Path to the SQLite database file.
    db_path: PathBuf,
    /// Directory for session log files.
    sessions_dir: PathBuf,
    /// Directory for trajectory files.
    trajectories_dir: PathBuf,
}

/// Result of one startup auto-maintenance pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoMaintenanceResult {
    pub skipped: bool,
    pub pruned: u64,
    pub vacuumed: bool,
    pub error: Option<String>,
}

/// Result of a soft rewind operation against persisted session rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindOutcome {
    pub target_message_id: i64,
    pub target_content: Option<String>,
    pub inactive_count: u64,
    pub active_message_count: u64,
    pub rewind_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserMessageRef {
    pub id: i64,
    pub content: Option<String>,
}

/// A session recorded by another install, written with its recorded times,
/// lineage and end state.
pub struct ImportedSession<'a> {
    pub id: &'a str,
    pub model: Option<&'a str>,
    pub platform: Option<&'a str>,
    pub title: Option<&'a str>,
    pub system_prompt: Option<&'a str>,
    pub model_config: Option<&'a str>,
    pub parent_session_id: Option<&'a str>,
    pub created_at: &'a str,
    pub updated_at: &'a str,
    pub ended_at: Option<&'a str>,
    pub end_reason: Option<&'a str>,
    /// Active messages in order, each with the time it was recorded.
    pub messages: &'a [(Message, String)],
}

/// Adds imported sessions inside the transaction opened by
/// [`SessionPersistence::import_sessions`].
pub struct SessionImport<'a> {
    conn: &'a rusqlite::Connection,
}

/// Result of a malformed `sessions.db` schema repair attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaRepairReport {
    pub repaired: bool,
    pub strategy: Option<String>,
    pub backup_path: Option<PathBuf>,
    pub error: Option<String>,
}

static SCHEMA_REPAIR_ATTEMPTS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
static FTS_TRIGGER_REPAIR_FAILURES: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
static FTS_INDEX_REBUILD_FAILURES: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

/// How long a connection waits on another one's lock, such as a commit or an index rebuild in
/// another process, before it fails with SQLITE_BUSY. FTS5 reports that failure, when it meets
/// it as a statement first uses the index, as 'vtable constructor failed'.
const BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// Sessions deleted per write transaction by [`SessionPersistence::prune_sessions`], as in
/// Hermes Agent: one transaction for a large prune would hold the write lock for minutes.
const PRUNE_BATCH: usize = 200;

impl SessionPersistence {
    fn connect(db_path: &Path) -> rusqlite::Result<rusqlite::Connection> {
        let conn = rusqlite::Connection::open(db_path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        Ok(conn)
    }

    fn model_config_has_non_null_marker(model_config: Option<&str>, key: &str) -> bool {
        let Some(raw) = model_config
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return false;
        };
        serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .and_then(|value| value.get(key).cloned())
            .is_some_and(|marker| !marker.is_null())
    }

    fn is_explicit_non_compression_child(
        model_config: Option<&str>,
        platform: Option<&str>,
    ) -> bool {
        Self::model_config_has_non_null_marker(model_config, "_branched_from")
            || Self::model_config_has_non_null_marker(model_config, "_delegate_from")
            || platform.map(str::trim) == Some("tool")
    }

    const FTS_TABLES: &'static [&'static str] = &["messages_fts", "messages_fts_trigram"];

    pub fn is_malformed_db_error_message(message: &str) -> bool {
        let lower = message.to_ascii_lowercase();
        lower.contains("malformed database schema")
            || lower.contains("database disk image is malformed")
    }

    fn is_malformed_sqlite_error(error: &rusqlite::Error) -> bool {
        Self::is_malformed_db_error_message(&error.to_string())
    }

    fn is_malformed_agent_error(error: &AgentError) -> bool {
        Self::is_malformed_db_error_message(&error.to_string())
    }

    fn claim_schema_repair_attempt(db_path: &Path) -> bool {
        Self::claim_repair_attempt(&SCHEMA_REPAIR_ATTEMPTS, db_path)
    }

    fn repair_key(db_path: &Path) -> PathBuf {
        db_path
            .canonicalize()
            .unwrap_or_else(|_| db_path.to_path_buf())
    }

    /// True the first time this process claims `db_path` in `attempts`.
    fn claim_repair_attempt(
        attempts: &'static OnceLock<Mutex<HashSet<PathBuf>>>,
        db_path: &Path,
    ) -> bool {
        let attempts = attempts.get_or_init(|| Mutex::new(HashSet::new()));
        attempts
            .lock()
            .ok()
            .is_some_and(|mut attempts| attempts.insert(Self::repair_key(db_path)))
    }

    fn repair_failed_before(
        attempts: &'static OnceLock<Mutex<HashSet<PathBuf>>>,
        db_path: &Path,
    ) -> bool {
        attempts
            .get()
            .and_then(|attempts| attempts.lock().ok())
            .is_some_and(|attempts| attempts.contains(&Self::repair_key(db_path)))
    }

    fn is_fts5_unavailable_message(message: &str) -> bool {
        hermes_core::is_fts5_unavailable_message(message)
    }

    fn is_fts5_unavailable_error(error: &rusqlite::Error) -> bool {
        Self::is_fts5_unavailable_message(&error.to_string())
    }

    fn fts_table_exists(conn: &rusqlite::Connection) -> Result<bool, AgentError> {
        Self::named_fts_table_exists(conn, "messages_fts")
    }

    fn named_fts_table_exists(
        conn: &rusqlite::Connection,
        table: &str,
    ) -> Result<bool, AgentError> {
        if !Self::FTS_TABLES.contains(&table) {
            return Err(AgentError::Config(format!(
                "Unsupported FTS table name for sessions db maintenance: {table}"
            )));
        }
        let sql = format!("SELECT 1 FROM {table} LIMIT 0");
        match conn.prepare(&sql) {
            Ok(_) => Ok(true),
            Err(rusqlite::Error::SqliteFailure(code, Some(message))) => {
                if message.contains("no such table") || Self::is_fts5_unavailable_message(&message)
                {
                    return Ok(false);
                }
                Err(AgentError::Io(format!(
                    "Failed to inspect {table} availability: {message} (SQLite extended code {})",
                    code.extended_code
                )))
            }
            Err(err) if Self::is_fts5_unavailable_error(&err) => Ok(false),
            Err(err) => Err(AgentError::Io(format!(
                "Failed to inspect {table} availability: {err}"
            ))),
        }
    }

    fn optimize_fts_on_conn(conn: &rusqlite::Connection) -> Result<u32, AgentError> {
        let mut optimized = 0u32;
        for table in Self::FTS_TABLES {
            if !Self::named_fts_table_exists(conn, table)? {
                continue;
            }
            let sql = format!("INSERT INTO {table}({table}) VALUES('optimize')");
            match conn.execute(&sql, []) {
                Ok(_) => optimized += 1,
                Err(err) => {
                    tracing::warn!("FTS optimize failed for {}: {}", table, err);
                }
            }
        }
        Ok(optimized)
    }

    const FTS_INSERT_TRIGGER_SQL: &'static str =
        "CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
            INSERT INTO messages_fts(rowid, content, session_id, role)
            VALUES (new.id, new.content, new.session_id, new.role);
        END;";

    /// The index keeps no copy of the text (`content='messages'`), so FTS5 can only remove a row's
    /// postings when told the values it indexed: the delete and update triggers pass the old row
    /// with the `'delete'` command. A plain `DELETE FROM messages_fts` looks the row up in
    /// `messages`, which by then no longer holds those values, and leaves the index damaged.
    const FTS_DELETE_TRIGGERS_SQL: &'static str = "DROP TRIGGER IF EXISTS messages_ad;
        DROP TRIGGER IF EXISTS messages_au;

        CREATE TRIGGER messages_ad AFTER DELETE ON messages BEGIN
            INSERT INTO messages_fts(messages_fts, rowid, content, session_id, role)
            VALUES ('delete', old.id, old.content, old.session_id, old.role);
        END;

        CREATE TRIGGER messages_au AFTER UPDATE ON messages BEGIN
            INSERT INTO messages_fts(messages_fts, rowid, content, session_id, role)
            VALUES ('delete', old.id, old.content, old.session_id, old.role);
            INSERT INTO messages_fts(rowid, content, session_id, role)
            VALUES (new.id, new.content, new.session_id, new.role);
        END;";

    /// How many of the delete and update triggers exist, and how many use the `'delete'` command.
    fn fts_delete_trigger_state(conn: &rusqlite::Connection) -> rusqlite::Result<(i64, i64)> {
        conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(sql NOT LIKE '%DELETE FROM messages_fts%'), 0)
             FROM sqlite_master
             WHERE type = 'trigger' AND name IN ('messages_ad', 'messages_au')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// Only an index that no longer matches `messages` (SQLITE_CORRUPT_VTAB) is rebuilt; other
    /// corruption is damage to the file itself, which a rebuild would write into.
    fn is_fts_index_mismatch(error: &rusqlite::Error) -> bool {
        matches!(
            error,
            rusqlite::Error::SqliteFailure(e, _)
                if e.extended_code == rusqlite::ffi::SQLITE_CORRUPT_VTAB
        )
    }

    /// Installs the delete and update triggers, replacing any from before the `'delete'` command,
    /// and rebuilds the index only if FTS5's own check finds it no longer matches `messages`: one
    /// transaction, so a failure changes nothing. A repair that fails for a reason other than
    /// another connection's lock is not retried in this process while both old triggers remain,
    /// so it does not rerun the full check on every open; a lock wait is retried on the next open.
    fn install_fts_delete_triggers(
        conn: &rusqlite::Connection,
        db_path: &Path,
    ) -> Result<(), AgentError> {
        let io = |step: &str, e: rusqlite::Error| {
            AgentError::Io(format!(
                "Failed to {step} for the sessions FTS triggers: {e}"
            ))
        };
        let (present, current) =
            Self::fts_delete_trigger_state(conn).map_err(|e| io("inspect the schema", e))?;
        if current == 2
            || (present == 2 && Self::repair_failed_before(&FTS_TRIGGER_REPAIR_FAILURES, db_path))
        {
            return Ok(());
        }
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
                .map_err(|e| io("begin a repair", e))?;
        // Another process may have installed them since the check above.
        let (_, current) =
            Self::fts_delete_trigger_state(&tx).map_err(|e| io("inspect the schema", e))?;
        if current == 2 {
            return Ok(());
        }
        let repaired = tx
            .execute_batch(Self::FTS_DELETE_TRIGGERS_SQL)
            .map_err(|e| ("create the triggers", e))
            .and_then(|()| {
                match tx.execute(
                    "INSERT INTO messages_fts(messages_fts, rank) VALUES('integrity-check', 1)",
                    [],
                ) {
                    Ok(_) => Ok(false),
                    Err(e) if Self::is_fts_index_mismatch(&e) => tx
                        .execute(
                            "INSERT INTO messages_fts(messages_fts) VALUES('rebuild')",
                            [],
                        )
                        .map(|_| true)
                        .map_err(|e| ("rebuild the index", e)),
                    Err(e) => Err(("check the index", e)),
                }
            })
            .and_then(|rebuilt| {
                tx.commit()
                    .map(|()| rebuilt)
                    .map_err(|e| ("commit a repair", e))
            });
        match repaired {
            Ok(rebuilt) => {
                if present > 0 {
                    tracing::info!(
                        rebuilt,
                        "replaced the sessions FTS delete and update triggers"
                    );
                }
                Ok(())
            }
            Err((step, e)) => {
                // Waiting on another connection, such as a reader holding off the commit, is
                // retried on the next open, like failing to begin.
                if !matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) {
                    Self::claim_repair_attempt(&FTS_TRIGGER_REPAIR_FAILURES, db_path);
                }
                Err(io(step, e))
            }
        }
    }

    fn ensure_fts_schema(conn: &rusqlite::Connection, db_path: &Path) -> Result<bool, AgentError> {
        // Preparing a query on messages_fts opens its virtual table. Avoid that read
        // during a concurrent save unless the insert trigger needs repair.
        let insert_trigger_missing = conn
            .query_row(
                "SELECT COUNT(*) = 0 FROM sqlite_master WHERE type = 'trigger' AND name = 'messages_ai'",
                [],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|e| {
                AgentError::Io(format!("Failed to inspect the sessions FTS triggers: {e}"))
            })?;
        if insert_trigger_missing && Self::fts_table_exists(conn)? {
            // Rebuild from messages to include rows saved whilst the trigger was missing.
            // A rebuild that failed for a reason other than another connection's lock is not
            // retried in this process, so it does not fail every open; until a later process
            // repairs it, the store runs without indexing.
            if Self::repair_failed_before(&FTS_INDEX_REBUILD_FAILURES, db_path) {
                return Ok(false);
            }
            // One transaction: if the rebuild fails, the trigger stays missing.
            let restored = rusqlite::Transaction::new_unchecked(
                conn,
                rusqlite::TransactionBehavior::Immediate,
            )
            .and_then(|tx| {
                tx.execute_batch(Self::FTS_INSERT_TRIGGER_SQL)?;
                tx.execute(
                    "INSERT INTO messages_fts(messages_fts) VALUES('rebuild')",
                    [],
                )?;
                tx.commit()
            });
            restored.map_err(|e| {
                if !matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) {
                    Self::claim_repair_attempt(&FTS_INDEX_REBUILD_FAILURES, db_path);
                }
                AgentError::Io(format!(
                    "Failed to restore the sessions FTS insert trigger and rebuild the index: {e}"
                ))
            })?;
            let db_display = db_path.display();
            tracing::info!(
                "rebuilt the sessions FTS index after restoring its insert trigger ({db_display})"
            );
        }
        Self::ensure_fts_tables_and_triggers(conn, db_path)
    }

    fn handle_fts_create_error(err: rusqlite::Error, db_path: &Path) -> Result<bool, AgentError> {
        if Self::is_fts5_unavailable_error(&err) {
            let db_display = db_path.display();
            tracing::warn!(
                "SQLite FTS5 unavailable for {db_display}; session persistence will continue without full-text indexing: {err}"
            );
            Ok(false)
        } else {
            Err(AgentError::Io(format!(
                "Failed to create FTS schema for sessions db: {err}"
            )))
        }
    }

    fn ensure_fts_tables_and_triggers(
        conn: &rusqlite::Connection,
        db_path: &Path,
    ) -> Result<bool, AgentError> {
        match conn.execute_batch(&format!(
            "CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                content,
                session_id UNINDEXED,
                role UNINDEXED,
                content='messages',
                content_rowid='id'
            );

            {}",
            Self::FTS_INSERT_TRIGGER_SQL
        )) {
            Ok(()) => match Self::install_fts_delete_triggers(conn, db_path) {
                Ok(()) => Ok(true),
                // A store that keeps both old triggers stays usable; search falls back on damage.
                Err(err) if matches!(Self::fts_delete_trigger_state(conn), Ok((2, _))) => {
                    let db_display = db_path.display();
                    tracing::warn!("{err} ({db_display})");
                    Ok(true)
                }
                Err(err) => Err(err),
            },
            Err(err) => Self::handle_fts_create_error(err, db_path),
        }
    }

    fn rebuild_primary_fts_index(conn: &rusqlite::Connection) -> Result<(), AgentError> {
        if !Self::fts_table_exists(conn)? {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO messages_fts(messages_fts) VALUES('rebuild')",
            [],
        )
        .map(|_| ())
        .map_err(|e| AgentError::Io(format!("Failed to rebuild messages_fts: {e}")))
    }

    fn ensure_text_column(
        conn: &rusqlite::Connection,
        table: &str,
        column: &str,
    ) -> Result<(), AgentError> {
        match conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"), []) {
            Ok(_) => Ok(()),
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("duplicate column") {
                    Ok(())
                } else {
                    Err(AgentError::Io(format!(
                        "Failed to migrate {table}.{column}: {e}"
                    )))
                }
            }
        }
    }

    fn ensure_numeric_column(
        conn: &rusqlite::Connection,
        table: &str,
        column: &str,
        definition: &str,
    ) -> Result<(), AgentError> {
        let sql = format!("ALTER TABLE {table} ADD COLUMN {column} {definition}");
        match conn.execute(&sql, []) {
            Ok(_) => Ok(()),
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("duplicate column") {
                    Ok(())
                } else {
                    Err(AgentError::Io(format!(
                        "Failed to migrate {table}.{column}: {e}"
                    )))
                }
            }
        }
    }

    /// Create a new persistence manager rooted at the given hermes home directory.
    pub fn new(hermes_home: impl AsRef<Path>) -> Self {
        let home = hermes_home.as_ref();
        Self {
            db_path: home.join("sessions.db"),
            sessions_dir: home.join("sessions"),
            trajectories_dir: home.join("trajectories"),
        }
    }

    /// Path to the SQLite session database.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Interactive sessions and initial database creation can run together.
    /// Pruning needs the snapshots to itself, even before sessions.db exists.
    pub fn lock_snapshots(&self, pruning: bool) -> Result<std::fs::File, AgentError> {
        let path = self.db_path.with_file_name(".session-snapshots.lock");
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let held = if pruning {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        held.map_err(|e| AgentError::Io(format!("Session snapshots are in use: {e}")))?;
        Ok(file)
    }

    fn snapshot_file_is_empty_session(path: &Path, session_id: &str) -> bool {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return false;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return false;
        };
        let Some(snapshot_session_id) = value
            .get("session_info")
            .and_then(|info| info.get("session_id"))
            .and_then(|value| value.as_str())
        else {
            return false;
        };
        if snapshot_session_id != session_id {
            return false;
        }
        value
            .get("messages")
            .and_then(|messages| messages.as_array())
            .is_some_and(|messages| messages.is_empty())
    }

    fn remove_empty_session_files(&self, session_id: &str) -> Result<bool, AgentError> {
        let mut removed = false;

        let json_path = self.sessions_dir.join(format!("{session_id}.json"));
        if Self::snapshot_file_is_empty_session(&json_path, session_id) {
            std::fs::remove_file(&json_path).map_err(|e| {
                AgentError::Io(format!(
                    "Failed to remove empty session snapshot {}: {e}",
                    json_path.display()
                ))
            })?;
            removed = true;
        }

        let jsonl_path = self.sessions_dir.join(format!("{session_id}.jsonl"));
        if jsonl_path
            .metadata()
            .map(|metadata| metadata.len() == 0)
            .unwrap_or(false)
        {
            std::fs::remove_file(&jsonl_path).map_err(|e| {
                AgentError::Io(format!(
                    "Failed to remove empty session transcript {}: {e}",
                    jsonl_path.display()
                ))
            })?;
            removed = true;
        }

        Ok(removed)
    }

    fn copy_if_exists(src: &Path, dst: &Path) -> std::io::Result<bool> {
        if !src.exists() {
            return Ok(false);
        }
        std::fs::copy(src, dst)?;
        Ok(true)
    }

    fn backup_db_file(db_path: &Path) -> Option<PathBuf> {
        let stamp = jiff::Timestamp::now().strftime("%Y%m%d_%H%M%S");
        let backup_path = db_path.with_file_name(format!(
            "{}.malformed-backup-{stamp}",
            db_path.file_name()?.to_string_lossy()
        ));
        if let Err(err) = std::fs::copy(db_path, &backup_path) {
            let db_display = db_path.display();
            tracing::warn!("could not back up malformed sessions db {db_display}: {err}");
            return None;
        }

        for suffix in ["-wal", "-shm"] {
            let sidecar = db_path.with_file_name(format!(
                "{}{suffix}",
                db_path.file_name().unwrap_or_default().to_string_lossy()
            ));
            let backup_sidecar = backup_path.with_file_name(format!(
                "{}{suffix}",
                backup_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ));
            if let Err(err) = Self::copy_if_exists(&sidecar, &backup_sidecar) {
                let sidecar_display = sidecar.display();
                tracing::warn!("could not back up sessions db sidecar {sidecar_display}: {err}");
            }
        }

        Some(backup_path)
    }

    fn check_db_clean(db_path: &Path) -> Result<(), String> {
        let conn = Self::connect(db_path).map_err(|e| e.to_string())?;
        conn.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("PRAGMA integrity_check")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut problems = Vec::new();
        for row in rows {
            let value = row.map_err(|e| e.to_string())?;
            if !value.eq_ignore_ascii_case("ok") {
                problems.push(value);
                if problems.len() >= 3 {
                    break;
                }
            }
        }
        if !problems.is_empty() {
            return Err(problems.join("; "));
        }
        conn.query_row("SELECT COUNT(*) FROM sessions", [], |row| {
            row.get::<_, i64>(0)
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    fn db_opens_cleanly_path(db_path: &Path) -> Option<String> {
        Self::check_db_clean(db_path).err()
    }

    pub fn db_health_error(&self) -> Option<String> {
        if !self.db_path.exists() {
            return None;
        }
        Self::db_opens_cleanly_path(&self.db_path)
    }

    fn repair_schema_dedup_pass(db_path: &Path) -> Result<(), AgentError> {
        let conn = Self::connect(db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open malformed sessions db: {e}")))?;
        conn.execute_batch("PRAGMA writable_schema=ON")
            .map_err(|e| AgentError::Io(format!("Failed to enable writable_schema: {e}")))?;
        {
            let mut stmt = conn
                .prepare(
                    "SELECT type, name, MIN(rowid) AS keep
                     FROM sqlite_master
                     GROUP BY type, name
                     HAVING COUNT(*) > 1",
                )
                .map_err(|e| AgentError::Io(format!("Failed to inspect sqlite_master: {e}")))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
                .map_err(|e| AgentError::Io(format!("Failed to query sqlite_master: {e}")))?;
            for row in rows {
                let (object_type, name, keep_rowid) =
                    row.map_err(|e| AgentError::Io(format!("Failed to read schema row: {e}")))?;
                conn.execute(
                    "DELETE FROM sqlite_master
                     WHERE type = ?1 AND name = ?2 AND rowid <> ?3",
                    rusqlite::params![object_type, name, keep_rowid],
                )
                .map_err(|e| AgentError::Io(format!("Failed to deduplicate sqlite_master: {e}")))?;
            }
        }
        conn.execute_batch("PRAGMA writable_schema=OFF")
            .map_err(|e| AgentError::Io(format!("Failed to disable writable_schema: {e}")))?;
        Ok(())
    }

    fn repair_schema_drop_fts_pass(&self) -> Result<(), AgentError> {
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open malformed sessions db: {e}")))?;
        conn.execute_batch("PRAGMA writable_schema=ON")
            .map_err(|e| AgentError::Io(format!("Failed to enable writable_schema: {e}")))?;
        conn.execute(
            "DELETE FROM sqlite_master
             WHERE name LIKE 'messages_fts%'
                OR tbl_name LIKE 'messages_fts%'
                OR sql LIKE '%messages_fts%'",
            [],
        )
        .map_err(|e| AgentError::Io(format!("Failed to drop FTS schema objects: {e}")))?;
        conn.execute_batch("PRAGMA writable_schema=OFF")
            .map_err(|e| AgentError::Io(format!("Failed to disable writable_schema: {e}")))?;
        conn.execute_batch("VACUUM")
            .map_err(|e| AgentError::Io(format!("Failed to vacuum repaired sessions db: {e}")))?;
        drop(conn);

        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to reopen repaired sessions db: {e}")))?;
        Self::ensure_fts_schema(&conn, &self.db_path)?;
        Self::rebuild_primary_fts_index(&conn)
    }

    pub fn repair_malformed_schema(&self, backup: bool) -> SchemaRepairReport {
        let mut report = SchemaRepairReport {
            repaired: false,
            strategy: None,
            backup_path: None,
            error: None,
        };

        if !self.db_path.exists() {
            report.error = Some(format!("{} does not exist", self.db_path.display()));
            return report;
        }

        if backup {
            report.backup_path = Self::backup_db_file(&self.db_path);
        }

        if let Err(err) = Self::repair_schema_dedup_pass(&self.db_path) {
            tracing::warn!("sessions db schema dedup repair failed: {}", err);
        } else if Self::db_opens_cleanly_path(&self.db_path).is_none() {
            report.repaired = true;
            report.strategy = Some("dedup_schema".to_string());
            return report;
        }

        match self.repair_schema_drop_fts_pass() {
            Ok(()) => {
                let reason = Self::db_opens_cleanly_path(&self.db_path);
                if reason.is_none() {
                    report.repaired = true;
                    report.strategy = Some("drop_fts_rebuild".to_string());
                } else {
                    report.error = reason;
                }
            }
            Err(err) => {
                report.error = Some(err.to_string());
            }
        }

        report
    }

    /// Number of queryable FTS indexes in the session database.
    pub fn fts_index_count(&self) -> Result<u32, AgentError> {
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let mut count = 0u32;
        for table in Self::FTS_TABLES {
            if Self::named_fts_table_exists(&conn, table)? {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Create using default home resolution:
    /// `HERMES_HOME` → `REFORMED_AGENT_HOME` → `~/.reformed-agent`,
    /// never upstream's `~/.hermes`.
    pub fn default_home() -> Self {
        Self::new(crate::memory_plugins::default_hermes_home())
    }

    pub fn ensure_db(&self) -> Result<(), AgentError> {
        match self.ensure_db_inner() {
            Ok(()) => Ok(()),
            Err(err)
                if Self::is_malformed_agent_error(&err)
                    && Self::claim_schema_repair_attempt(&self.db_path) =>
            {
                tracing::error!(
                    "sessions db schema is malformed ({}); attempting one automatic repair",
                    err
                );
                let report = self.repair_malformed_schema(true);
                if !report.repaired {
                    return Err(AgentError::Io(format!(
                        "sessions db malformed and repair failed: {}; backup: {}",
                        report
                            .error
                            .as_deref()
                            .unwrap_or("repair did not return a concrete error"),
                        report
                            .backup_path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "not created".to_string())
                    )));
                }
                self.ensure_db_inner()
            }
            Err(err) => Err(err),
        }
    }

    /// Ensure the SQLite database and tables exist.
    fn ensure_db_inner(&self) -> Result<(), AgentError> {
        let parent = self.db_path.parent().expect("sessions db path has parent");
        std::fs::create_dir_all(parent)
            .map_err(|e| AgentError::Io(format!("Failed to create db directory: {e}")))?;

        let _creating = (!self.db_path.try_exists()?)
            .then(|| self.lock_snapshots(false))
            .transpose()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;

        if let Err(err) = conn.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0)) {
            if Self::is_malformed_sqlite_error(&err) {
                return Err(AgentError::Io(format!(
                    "sessions db schema malformed before initialization: {err}"
                )));
            }
        }

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                model TEXT,
                platform TEXT DEFAULT 'cli',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                title TEXT,
                message_count INTEGER DEFAULT 0,
                system_prompt TEXT,
                parent_session_id TEXT,
                model_config TEXT,
                end_reason TEXT,
                ended_at TEXT,
                rewind_count INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT,
                tool_call_id TEXT,
                name TEXT,
                tool_calls TEXT,
                reasoning_content TEXT,
                created_at TEXT NOT NULL,
                active INTEGER NOT NULL DEFAULT 1,
                FOREIGN KEY (session_id) REFERENCES sessions(id)
            );

            CREATE INDEX IF NOT EXISTS idx_messages_session
                ON messages(session_id);

            CREATE TABLE IF NOT EXISTS state_meta (
                key TEXT PRIMARY KEY,
                value TEXT
            );

            CREATE TABLE IF NOT EXISTS request_usage (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                provider TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                prompt_tokens INTEGER NOT NULL DEFAULT 0,
                completion_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_write_tokens INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_request_usage_session
                ON request_usage(session_id, id);",
        )
        .map_err(|e| AgentError::Io(format!("Failed to create tables: {e}")))?;

        for column in [
            "system_prompt",
            "parent_session_id",
            "model_config",
            "end_reason",
            "ended_at",
        ] {
            Self::ensure_text_column(&conn, "sessions", column)?;
        }
        Self::ensure_text_column(&conn, "messages", "reasoning_content")?;
        Self::ensure_text_column(&conn, "messages", "name")?;
        for (table, column, def) in [
            ("sessions", "rewind_count", "INTEGER NOT NULL DEFAULT 0"),
            ("messages", "active", "INTEGER NOT NULL DEFAULT 1"),
            ("sessions", "spent_usd", "REAL NOT NULL DEFAULT 0"),
            ("sessions", "budget_pending", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            Self::ensure_numeric_column(&conn, table, column, def)?;
        }
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_messages_session_active
                ON messages(session_id, active, id)",
            [],
        )
        .map_err(|e| AgentError::Io(format!("Failed to create active message index: {e}")))?;
        Self::ensure_fts_schema(&conn, &self.db_path)?;

        Ok(())
    }

    /// Read this session's priced spend. Older sessions start at zero.
    pub fn session_spend_usd(&self, id: &str) -> Result<f64, AgentError> {
        self.ensure_db_inner()?;
        let conn = self.budget_connection()?;
        let spent: f64 = conn
            .query_row(
                "SELECT COALESCE((SELECT spent_usd FROM sessions WHERE id = ?1), 0.0)",
                [id],
                |row| row.get(0),
            )
            .map_err(|e| AgentError::Io(format!("Failed to read session spend: {e}")))?;
        if !spent.is_finite() || spent < 0.0 {
            return Err(AgentError::Io("Invalid saved session spend".into()));
        }
        Ok(spent)
    }

    /// Serialise capped runs and explicit resets for this session. The OS
    /// releases the lock when a process exits; keep the lock file's inode stable.
    pub(crate) fn lock_session_budget(&self, id: &str) -> Result<BudgetLock, AgentError> {
        use sha2::{Digest, Sha256};
        let dir = self.db_path.with_file_name("session-budget-locks");
        hermes_config::create_dir_owner_only(&dir)
            .map_err(|e| AgentError::Io(format!("Cannot open budget lock directory: {e}")))?;
        let path = dir.join(format!("{:x}", Sha256::digest(id.as_bytes())));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| AgentError::Io(format!("Cannot open session budget lock: {e}")))?;
        file.try_lock().map_err(|e| {
            AgentError::Io(format!(
                "Cannot lock session budget for this run or reset: {e}"
            ))
        })?;
        Ok(BudgetLock(file))
    }

    fn budget_connection(&self) -> Result<rusqlite::Connection, AgentError> {
        Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open session budget: {e}")))
    }

    /// Record the outstanding request before dispatch. An interrupted request
    /// with unconfirmed spend must be reconciled before another one starts.
    pub(crate) fn begin_budget_request(&self, id: &str) -> Result<(), AgentError> {
        let now = hermes_core::time::now_rfc3339();
        let changed = self.budget_connection()?.execute(
            "INSERT INTO sessions (id, created_at, updated_at, budget_pending) VALUES (?1, ?2, ?2, 1)
             ON CONFLICT(id) DO UPDATE SET budget_pending = 1 WHERE sessions.budget_pending = 0",
            rusqlite::params![id, now],
        ).map_err(|e| AgentError::Io(format!("Cannot reserve session budget: {e}")))?;
        if changed == 0 {
            return Err(AgentError::Io("Previous provider request has unconfirmed spend. Check the provider's usage and /reset to start a new budget.".into()));
        }
        Ok(())
    }

    pub(crate) fn charge_session(&self, id: &str, usd: f64) -> Result<(), AgentError> {
        if !usd.is_finite() || usd < 0.0 {
            return Err(AgentError::Io(
                "Invalid provider charge; session spend is unconfirmed".into(),
            ));
        }
        let changed = self
            .budget_connection()?
            .execute(
                "UPDATE sessions SET spent_usd = spent_usd + ?2, budget_pending = 0
             WHERE id = ?1 AND budget_pending = 1",
                rusqlite::params![id, usd],
            )
            .map_err(|e| AgentError::Io(format!("Failed to record session spend: {e}")))?;
        if changed != 1 {
            return Err(AgentError::Io("Missing pending session charge".into()));
        }
        Ok(())
    }

    /// Clear a session's budget when the interactive user resets that session.
    pub fn reset_session_spend(&self, id: &str) -> Result<(), AgentError> {
        let _lock = self.lock_session_budget(id)?;
        if !self
            .db_path
            .try_exists()
            .map_err(|e| AgentError::Io(e.to_string()))?
        {
            return Ok(());
        }
        self.ensure_db_inner()?;
        self.budget_connection()?
            .execute(
                "UPDATE sessions SET spent_usd = 0, budget_pending = 0 WHERE id = ?1",
                [id],
            )
            .map_err(|e| AgentError::Io(format!("Failed to reset session spend: {e}")))?;
        Ok(())
    }

    /// Read a metadata key from `state_meta`.
    pub fn get_meta(&self, key: &str) -> Result<Option<String>, AgentError> {
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let mut stmt = conn
            .prepare("SELECT value FROM state_meta WHERE key = ?1")
            .map_err(|e| AgentError::Io(format!("Failed to prepare meta query: {e}")))?;
        match stmt.query_row(rusqlite::params![key], |row| row.get::<_, String>(0)) {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(AgentError::Io(format!("Failed to read state_meta: {e}"))),
        }
    }

    /// Upsert a metadata key in `state_meta`.
    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), AgentError> {
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        conn.execute(
            "INSERT INTO state_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![key, value],
        )
        .map_err(|e| AgentError::Io(format!("Failed to upsert state_meta: {e}")))?;
        Ok(())
    }

    /// Merge fragmented FTS5 b-tree segments in `sessions.db`.
    ///
    /// This is a layout-only maintenance operation. Search rows and snippets are
    /// preserved, while long-lived FTS indexes can collapse many incremental
    /// segments into a smaller/faster representation. Optional or unavailable
    /// FTS indexes are skipped.
    pub fn optimize_fts(&self) -> Result<u32, AgentError> {
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        Self::optimize_fts_on_conn(&conn)
    }

    /// Reclaim free pages in `sessions.db` after large prune operations.
    pub fn vacuum(&self) -> Result<(), AgentError> {
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        Self::vacuum_on_conn_with_fts_opt(&conn, Self::optimize_fts_on_conn)
    }

    fn vacuum_on_conn_with_fts_opt(
        conn: &rusqlite::Connection,
        optimize: fn(&rusqlite::Connection) -> Result<u32, AgentError>,
    ) -> Result<(), AgentError> {
        if let Err(err) = optimize(conn) {
            tracing::warn!("FTS optimize before VACUUM failed: {}", err);
        }
        conn.execute_batch("VACUUM")
            .map_err(|e| AgentError::Io(format!("Failed to VACUUM sessions db: {e}")))?;
        Ok(())
    }

    /// Flush committed WAL frames and truncate the `sessions.db-wal` sidecar.
    ///
    /// SQLite's PASSIVE checkpoint leaves the WAL file at its high-water mark;
    /// TRUNCATE reclaims the sidecar after startup maintenance or explicit
    /// shutdown hooks. Databases not currently in WAL mode accept this pragma
    /// and return a no-op result.
    pub fn truncate_wal_checkpoint(&self) -> Result<(), AgentError> {
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let (busy, log_frames, checkpointed_frames): (i64, i64, i64) = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(|e| AgentError::Io(format!("Failed to checkpoint sessions WAL: {e}")))?;

        if busy > 0 {
            tracing::warn!(
                "sessions.db WAL checkpoint could not truncate immediately: busy={}, log_frames={}, checkpointed_frames={}",
                busy,
                log_frames,
                checkpointed_frames
            );
        }
        Ok(())
    }

    /// Delete sessions whose `updated_at` is older than the retention window.
    /// As in Hermes Agent, a row that ended with compression goes only with
    /// every continuation after it, so a session keeps its compressed turns.
    ///
    /// Deletes in write transactions of about [`PRUNE_BATCH`] sessions, so other writers get the
    /// lock between them. If another writer holds the lock after some batches have committed,
    /// pruning stops there and the rest waits for the next run.
    ///
    /// Returns the number of deleted sessions.
    pub fn prune_sessions(&self, older_than_days: u32) -> Result<u64, AgentError> {
        self.prune_sessions_in_batches(older_than_days, PRUNE_BATCH, |_, _| {})
    }

    /// [`Self::prune_sessions`] with the batch size and a hook run before each batch, for tests.
    fn prune_sessions_in_batches(
        &self,
        older_than_days: u32,
        batch_size: usize,
        mut before_batch: impl FnMut(usize, &rusqlite::Connection),
    ) -> Result<u64, AgentError> {
        self.ensure_db()?;
        // No session predates the earliest instant, so a longer window stops
        // there instead of overflowing.
        let cutoff = hermes_core::time::rfc3339(
            Timestamp::now()
                .checked_sub(SignedDuration::from_hours(24 * i64::from(older_than_days)))
                .unwrap_or(Timestamp::MIN),
        );
        let mut conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;

        let mut session_ids: Vec<String> = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "WITH RECURSIVE kept(id) AS (
                         SELECT s.parent_session_id FROM sessions s
                         JOIN sessions p ON p.id = s.parent_session_id
                         WHERE s.updated_at >= ?1 AND p.end_reason = 'compression'
                         UNION
                         SELECT p.parent_session_id FROM kept k
                         JOIN sessions p ON p.id = k.id
                         JOIN sessions g ON g.id = p.parent_session_id
                         WHERE g.end_reason = 'compression'
                     )
                     SELECT id FROM sessions
                     WHERE updated_at < ?1 AND id NOT IN (SELECT id FROM kept)",
                )
                .map_err(|e| AgentError::Io(format!("Failed to prepare prune query: {e}")))?;
            let rows = stmt
                .query_map(rusqlite::params![cutoff], |row| row.get::<_, String>(0))
                .map_err(|e| AgentError::Io(format!("Failed to query stale sessions: {e}")))?;
            for row in rows {
                session_ids.push(
                    row.map_err(|e| AgentError::Io(format!("Failed to read session id: {e}")))?,
                );
            }
        }
        let mut deleted: Vec<String> = Vec::new();
        let outcome = Self::lineage_batches(&conn, session_ids, batch_size).and_then(|batches| {
            batches.iter().enumerate().try_for_each(|(index, batch)| {
                before_batch(index, &conn);
                deleted.extend(Self::prune_batch(&mut conn, &cutoff, batch)?);
                Ok::<_, rusqlite::Error>(())
            })
        });
        // Committed batches stay deleted whatever happened later, so their caches go too.
        let home = self.sessions_dir.parent().expect("sessions dir has parent");
        let archives = home.join(crate::context::tool_result_prune::PRUNED_SUBDIR);
        for sid in &deleted {
            crate::context::cache_keep_alive::forget(sid);
            crate::sub_agent_orchestrator::forget_session_results(home, sid);
            crate::context::tool_result_prune::remove_session_archives(&archives, sid);
        }
        match outcome {
            Err(e) if deleted.is_empty() || !Self::is_lock_contention(&e) => {
                Err(AgentError::Io(format!("Failed to prune sessions: {e}")))
            }
            _ => Ok(deleted.len() as u64),
        }
    }

    fn is_lock_contention(error: &rusqlite::Error) -> bool {
        matches!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        )
    }

    /// Packs stale sessions into batches of about `batch_size`, keeping each compression
    /// lineage whole: deleting part of one would cut a conversation from its continuation.
    /// A lineage larger than `batch_size` makes one batch of its own.
    fn lineage_batches(
        conn: &rusqlite::Connection,
        session_ids: Vec<String>,
        batch_size: usize,
    ) -> rusqlite::Result<Vec<Vec<String>>> {
        let stale: HashSet<&str> = session_ids.iter().map(String::as_str).collect();
        // Only compression edges join a lineage; branches and subagents prune on their own.
        let edges =
            "SELECT c.id, p.id FROM sessions c JOIN sessions p ON p.id = c.parent_session_id
             WHERE p.end_reason = 'compression'";
        let mut stmt = conn.prepare(edges)?;
        let parents = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|(child, parent)| {
                stale.contains(child.as_str()) && stale.contains(parent.as_str())
            })
            .collect::<HashMap<String, String>>();
        let mut lineages: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for sid in &session_ids {
            // The walk is bounded so a corrupt parent cycle cannot loop for ever.
            let root = std::iter::successors(Some(sid.as_str()), |id| {
                parents.get(*id).map(String::as_str)
            })
            .take(session_ids.len())
            .last()
            .unwrap_or(sid);
            lineages.entry(root).or_default().push(sid.clone());
        }
        let mut batches: Vec<Vec<String>> = Vec::new();
        for lineage in lineages.into_values() {
            match batches.last_mut() {
                Some(batch) if batch.len() + lineage.len() <= batch_size => batch.extend(lineage),
                _ => batches.push(lineage),
            }
        }
        Ok(batches)
    }

    /// Deletes one batch in its own write transaction and returns the ids deleted. The batch is
    /// checked again under the lock: a session written since selection, or the compression
    /// ancestors of one, are kept.
    fn prune_batch(
        conn: &mut rusqlite::Connection,
        cutoff: &str,
        batch: &[String],
    ) -> rusqlite::Result<Vec<String>> {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let batch_json = serde_json::Value::from(batch.to_vec()).to_string();
        let ids = tx
            .prepare(
                "WITH RECURSIVE batch(id) AS (SELECT value FROM json_each(?2)),
                 kept(id) AS (
                     SELECT p.id FROM sessions p JOIN sessions c ON c.parent_session_id = p.id
                     WHERE p.id IN (SELECT id FROM batch) AND p.end_reason = 'compression'
                       AND (c.id NOT IN (SELECT id FROM batch) OR c.updated_at >= ?1)
                     UNION
                     SELECT p.id FROM kept k
                     JOIN sessions c ON c.id = k.id
                     JOIN sessions p ON p.id = c.parent_session_id
                     WHERE p.id IN (SELECT id FROM batch) AND p.end_reason = 'compression'
                 )
                 SELECT id FROM sessions
                 WHERE id IN (SELECT id FROM batch) AND updated_at < ?1
                   AND id NOT IN (SELECT id FROM kept)",
            )?
            .query_map(rusqlite::params![cutoff, batch_json], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for sid in &ids {
            // As in delete_session, a kept child loses the link instead of dangling.
            tx.execute(
                "UPDATE sessions SET parent_session_id = NULL WHERE parent_session_id = ?1",
                rusqlite::params![sid],
            )?;
            tx.execute(
                "DELETE FROM messages WHERE session_id = ?1",
                rusqlite::params![sid],
            )?;
            tx.execute("DELETE FROM sessions WHERE id = ?1", rusqlite::params![sid])?;
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Delete a session from the store: its row, messages and search entries
    /// in one transaction, then its `.jsonl` transcript. As in Hermes Agent, a
    /// session that names it as parent is kept and loses the link. Returns
    /// whether the store held the session.
    pub fn delete_session(&self, session_id: &str) -> Result<bool, AgentError> {
        // The id names a file below, so it must be a plain file name.
        if Path::new(session_id).file_name() != Some(std::ffi::OsStr::new(session_id)) {
            return Err(AgentError::Config(format!(
                "Invalid session id '{session_id}'"
            )));
        }
        let mut deleted = false;
        if self.db_path.exists() {
            self.ensure_db()?;
            let conn = Self::connect(&self.db_path)
                .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| AgentError::Io(format!("Failed to open delete transaction: {e}")))?;
            deleted = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
                    rusqlite::params![session_id],
                    |row| row.get(0),
                )
                .map_err(|e| AgentError::Io(format!("Failed to look up session: {e}")))?;
            // As upstream, a session the store does not hold changes nothing there.
            if deleted {
                for sql in [
                    "UPDATE sessions SET parent_session_id = NULL WHERE parent_session_id = ?1",
                    "DELETE FROM messages WHERE session_id = ?1",
                    "DELETE FROM sessions WHERE id = ?1",
                ] {
                    tx.execute(sql, rusqlite::params![session_id])
                        .map_err(|e| {
                            AgentError::Io(format!("Failed to delete session data: {e}"))
                        })?;
                }
                tx.commit()
                    .map_err(|e| AgentError::Io(format!("Failed to commit session delete: {e}")))?;
            }
        }
        crate::context::cache_keep_alive::forget(session_id);
        if let Some(home) = self.sessions_dir.parent() {
            crate::sub_agent_orchestrator::forget_session_results(home, session_id);
            let archives = home.join(crate::context::tool_result_prune::PRUNED_SUBDIR);
            crate::context::tool_result_prune::remove_session_archives(&archives, session_id);
        }
        let transcript = self.sessions_dir.join(format!("{session_id}.jsonl"));
        match std::fs::remove_file(&transcript) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(AgentError::Io(format!(
                "Failed to remove session transcript {}: {e}",
                transcript.display()
            ))),
            _ => Ok(deleted),
        }
    }

    /// Delete a session row only when it never gained resumable content.
    ///
    /// Empty sessions have no messages, no title, and no child sessions. The
    /// check and delete run in one SQLite statement so a concurrently flushed
    /// message cannot be removed after the emptiness check. Exact empty JSON
    /// snapshot files are removed conservatively after the row delete.
    pub fn delete_session_if_empty(&self, session_id: &str) -> Result<bool, AgentError> {
        let session_id = session_id.trim();
        if session_id.is_empty() || !self.db_path.exists() {
            return Ok(false);
        }
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;

        let deleted = conn
            .execute(
                "DELETE FROM sessions
                 WHERE id = ?1
                   AND NULLIF(TRIM(title), '') IS NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM messages
                       WHERE messages.session_id = sessions.id
                   )
                   AND NOT EXISTS (
                       SELECT 1 FROM sessions child
                       WHERE child.parent_session_id = sessions.id
                   )",
                rusqlite::params![session_id],
            )
            .map_err(|e| AgentError::Io(format!("Failed to delete empty session row: {e}")))?
            > 0;

        if deleted {
            self.remove_empty_session_files(session_id)?;
        }
        Ok(deleted)
    }

    /// Opportunistic startup maintenance with interval gating via `state_meta`.
    ///
    /// Never propagates errors to callers.
    fn run_maintenance_step(
        vacuum: Option<Result<(), AgentError>>,
        checkpoint: Result<(), AgentError>,
        result: &mut AutoMaintenanceResult,
    ) {
        if let Some(res) = vacuum {
            match res {
                Ok(()) => result.vacuumed = true,
                Err(e) => tracing::warn!("sessions.db VACUUM failed: {e}"),
            }
        }
        if let Err(e) = checkpoint {
            tracing::warn!("sessions.db WAL checkpoint failed: {e}");
        }
    }

    pub fn maybe_auto_prune_and_vacuum(
        &self,
        retention_days: u32,
        min_interval_hours: u32,
        vacuum_after_prune: bool,
    ) -> AutoMaintenanceResult {
        let mut result = AutoMaintenanceResult {
            skipped: false,
            pruned: 0,
            vacuumed: false,
            error: None,
        };

        let now = jiff::Timestamp::now().as_second() as f64;
        let min_seconds = (min_interval_hours as f64) * 3600.0;

        match self.get_meta("last_auto_prune") {
            Ok(Some(last_raw)) => {
                if let Ok(last_ts) = last_raw.parse::<f64>() {
                    if now - last_ts < min_seconds {
                        result.skipped = true;
                        return result;
                    }
                }
            }
            Ok(None) => {}
            Err(e) => {
                result.error = Some(e.to_string());
                return result;
            }
        }

        let vacuum_result = match self.prune_sessions(retention_days) {
            Ok(pruned) => {
                result.pruned = pruned;
                (vacuum_after_prune && pruned > 0).then(|| self.vacuum())
            }
            Err(e) => {
                result.error = Some(e.to_string());
                return result;
            }
        };

        if let Err(e) = self.set_meta("last_auto_prune", &now.to_string()) {
            result.error = Some(e.to_string());
            return result;
        }

        Self::run_maintenance_step(vacuum_result, self.truncate_wal_checkpoint(), &mut result);

        result
    }
}

/// A held session budget lock. A `flock` belongs to the open file description, which a
/// fork child on another thread shares until it execs, so merely closing our descriptor
/// would leave the lock held; an explicit unlock releases it for every holder.
#[derive(Debug)]
pub(crate) struct BudgetLock(std::fs::File);

impl Drop for BudgetLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

include!("session_persistence/session_io.rs");
include!("session_persistence/session_list.rs");

#[cfg(test)]
#[path = "session_persistence/empty_snapshot_tests.rs"]
mod empty_snapshot_tests;

#[cfg(test)]
#[path = "session_persistence/session_list_tests.rs"]
mod session_list_tests;

#[cfg(test)]
#[path = "session_persistence/metadata_tests.rs"]
mod metadata_tests;

#[cfg(test)]
#[path = "session_persistence/budget_lock_tests.rs"]
mod budget_lock_tests;

#[cfg(test)]
#[path = "session_persistence/fts_open_tests.rs"]
mod fts_open_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod coverage_extra {
    use super::*;

    #[test]
    fn session_persistence_misc_and_maintenance_paths() {
        persist_gateway_result(None, "s1", &AgentResult::default(), "m", "cli");
        let _ = SessionPersistence::default_home();

        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());

        // handle_fts_create_error: FTS5 unavailable returns Ok(false)
        let fts_err = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(1),
            Some("no such module: fts5".into()),
        );
        assert!(!SessionPersistence::handle_fts_create_error(fts_err, &sp.db_path).unwrap());

        // repair_malformed_schema on a DB with messages table but no sessions table:
        // repair_schema_drop_fts_pass succeeds while db_opens_cleanly_path still returns Some(reason).
        let partial_conn = rusqlite::Connection::open(&sp.db_path).unwrap();
        partial_conn
            .execute_batch(
                "CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT);",
            )
            .unwrap();
        drop(partial_conn);
        let report = sp.repair_malformed_schema(false);
        assert!(!report.repaired);
        assert!(report.error.is_some());
        let _ = std::fs::remove_file(&sp.db_path);

        // Initialize normal DB in WAL mode, exercise WAL checkpoint with log frames and with busy reader
        sp.ensure_db().unwrap();
        let conn = SessionPersistence::connect(&sp.db_path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
            .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, created_at, updated_at) VALUES ('s1', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        sp.truncate_wal_checkpoint().unwrap();

        // Hold an active reader transaction on a second connection so wal_checkpoint(TRUNCATE) sees busy > 0
        let reader = SessionPersistence::connect(&sp.db_path).unwrap();
        reader
            .execute_batch("BEGIN DEFERRED; SELECT COUNT(*) FROM sessions;")
            .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, created_at, updated_at) VALUES ('s2', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        sp.truncate_wal_checkpoint().unwrap();
        reader.execute_batch("COMMIT;").unwrap();
        drop(reader);

        // Concurrent install_fts_delete_triggers race: triggers installed before second tx acquires lock
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS messages_ad; DROP TRIGGER IF EXISTS messages_au;",
        )
        .unwrap();
        let (tx_ready, rx_ready) = std::sync::mpsc::channel();
        let db_path = sp.db_path.clone();
        let worker = std::thread::spawn(move || {
            let c1 = SessionPersistence::connect(&db_path).unwrap();
            c1.execute_batch("BEGIN IMMEDIATE;").unwrap();
            c1.execute_batch(SessionPersistence::FTS_DELETE_TRIGGERS_SQL)
                .unwrap();
            tx_ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(40));
            c1.execute_batch("COMMIT;").unwrap();
        });
        rx_ready.recv().unwrap();
        SessionPersistence::install_fts_delete_triggers(&conn, &sp.db_path).unwrap();
        worker.join().unwrap();

        // Replace messages_fts with a plain table so optimize_fts_on_conn fails inside vacuum() while VACUUM succeeds
        conn.execute_batch("DROP TABLE messages_fts; CREATE TABLE messages_fts (id INTEGER);")
            .unwrap();
        drop(conn);
        sp.vacuum().unwrap();

        // run_maintenance_step warning paths
        let mut res = AutoMaintenanceResult {
            skipped: false,
            pruned: 1,
            vacuumed: false,
            error: None,
        };
        SessionPersistence::run_maintenance_step(
            Some(Err(AgentError::Io("vac fail".into()))),
            Err(AgentError::Io("wal fail".into())),
            &mut res,
        );
        assert!(!res.vacuumed);

        // session_io edge cases: blank model update, missing session model, unknown role, and BLOB column errors
        let io_tmp = tempfile::tempdir().unwrap();
        let io_sp = SessionPersistence::new(io_tmp.path());
        io_sp.ensure_db().unwrap();
        assert!(!io_sp.update_session_model("", "m").unwrap());
        assert!(io_sp
            .get_session_model("missing-session")
            .unwrap()
            .is_none());

        let io_conn = SessionPersistence::connect(&io_sp.db_path).unwrap();
        io_conn
            .execute_batch(
                "INSERT INTO sessions (id, model, system_prompt, created_at, updated_at)
                 VALUES ('blob-sess', X'00', X'00', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                 INSERT INTO messages (session_id, role, content, created_at, active)
                 VALUES ('blob-sess', 'user', X'00', '2026-01-01T00:00:00Z', 1);
                 INSERT INTO sessions (id, created_at, updated_at)
                 VALUES ('role-sess', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                 INSERT INTO messages (session_id, role, content, created_at, active)
                 VALUES ('role-sess', 'weird', 'hi', '2026-01-01T00:00:00Z', 1);",
            )
            .unwrap();
        drop(io_conn);

        assert!(io_sp.get_session_model("blob-sess").is_err());
        assert!(io_sp.get_system_prompt("blob-sess").is_err());
        assert!(io_sp.list_recent_user_messages("blob-sess", 5).is_err());

        assert!(io_sp
            .rewind_active_user_turns_checked_with("blob-sess", None, None, 1, |_, _, _| Ok(()))
            .is_err());
        let loaded = io_sp.load_session("role-sess").unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].role, MessageRole::User);

        // Vacuum tolerates an FTS optimize error (logs warning and still runs VACUUM).
        let vac_dir = tempfile::tempdir().unwrap();
        let vac_sp = SessionPersistence::new(vac_dir.path().join("sessions.db"));
        vac_sp.ensure_db().unwrap();
        let vac_conn = SessionPersistence::connect(&vac_sp.db_path).unwrap();
        SessionPersistence::vacuum_on_conn_with_fts_opt(&vac_conn, |_| {
            Err(AgentError::Io("fts optimize unavailable".into()))
        })
        .unwrap();
        drop(vac_conn);
        vac_sp.vacuum().unwrap();

        // Missing messages table triggers the prepare error in rewind_active_user_turns_on_conn.
        fn noop_rewind_record(
            _: &rusqlite::Transaction<'_>,
            _: &str,
            _: i64,
        ) -> Result<(), AgentError> {
            Ok(())
        }
        let mut bare_conn = rusqlite::Connection::open_in_memory().unwrap();
        let tx = bare_conn.transaction().unwrap();
        noop_rewind_record(&tx, "s1", 0).unwrap();
        drop(tx);
        let err = SessionPersistence::rewind_active_user_turns_on_conn(
            &mut bare_conn,
            "s1",
            None,
            None,
            1,
            noop_rewind_record,
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("Failed to prepare rewind target query"));
    }
}
