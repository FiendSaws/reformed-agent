//! Crash-safe external write receipt journal and post-restart reconciliation.
//!
//! Records every side-effecting external write intent (`InFlight`) durably
//! before dispatch so a gateway or client crash before acknowledgement never
//! replays an unacknowledged write. After restart, callers reconcile against
//! external service state (`Reconciled`) or transition to `OutcomeUnknown`
//! with an inspection reference while always returning `ReplayPolicy::DoNotReplay`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum accepted byte length for session, intent, tool, key, and receipt IDs.
pub const MAX_ID_LEN: usize = 128;
/// Maximum retained character count for sanitized receipt summaries and reasons.
pub const MAX_TEXT_CHARS: usize = 512;
/// Maximum accepted on-disk journal file size in bytes (1 MiB).
pub const MAX_JOURNAL_BYTES: u64 = 1_048_576;

// A receipt ID is ASCII. Each retained non-control scalar takes at most four
// JSON bytes. The remaining 128 cover field names, punctuation and a u64 time.
const MAX_OUTCOME_GROWTH: u64 = (MAX_ID_LEN + 4 * MAX_TEXT_CHARS + 128) as u64;
const JOURNAL_VERSION: u32 = 1;

#[cfg(windows)]
const LOCK_OPEN_FLAGS: u32 = 0x0020_0000; // FILE_FLAG_OPEN_REPARSE_POINT

/// Durable lifecycle state for an external write intent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WriteOutcome {
    InFlight,
    Confirmed {
        receipt_id: String,
        summary: String,
        confirmed_at_ms: u64,
    },
    Reconciled {
        receipt_id: String,
        summary: String,
        reconciled_at_ms: u64,
    },
    OutcomeUnknown {
        reason: String,
        inspect_ref: String,
        marked_at_ms: u64,
    },
}

impl WriteOutcome {
    fn is_unresolved(&self) -> bool {
        matches!(self, Self::InFlight | Self::OutcomeUnknown { .. })
    }
}

/// Caller replay directive returned during recovery and reconciliation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayPolicy {
    SafeToRetry,
    DoNotReplay,
}

/// Determine replay safety for a write intent lookup.
///
/// Any persisted record (`InFlight`, `Confirmed`, `Reconciled`, or
/// `OutcomeUnknown`) strictly returns `ReplayPolicy::DoNotReplay`.
pub fn replay_policy_for_recorded(record: Option<&WriteReceiptRecord>) -> ReplayPolicy {
    if record.is_some() {
        ReplayPolicy::DoNotReplay
    } else {
        ReplayPolicy::SafeToRetry
    }
}

/// Receipt returned by an external service during post-restart reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalReceipt {
    pub receipt_id: String,
    pub idempotency_key: String,
    pub summary: String,
}

/// Persisted journal entry for one external write intent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteReceiptRecord {
    pub intent_id: String,
    pub tool_name: String,
    pub idempotency_key: String,
    pub args_hash: String,
    pub dispatched_at_ms: u64,
    pub outcome: WriteOutcome,
}

/// Errors produced by [`WriteReceiptJournal`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RecoveryReceiptError {
    #[error("invalid {field}: {detail}")]
    InvalidIdentifier { field: &'static str, detail: String },
    #[error("duplicate write dispatch refused: {detail}")]
    DuplicateDispatch { detail: String },
    #[error("write intent '{intent_id}' not found")]
    NotFound { intent_id: String },
    #[error("invalid state transition for write intent '{intent_id}': {detail}")]
    InvalidTransition { intent_id: String, detail: String },
    #[error("external receipt idempotency key does not match write intent '{intent_id}'")]
    ReceiptKeyMismatch { intent_id: String },
    #[error("write receipt journal I/O error: {0}")]
    Io(String),
    #[error("write receipt journal is corrupt: {0}")]
    CorruptJournal(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JournalDocument {
    version: u32,
    records: BTreeMap<String, WriteReceiptRecord>,
}

/// Per-session durable external write receipt journal.
#[derive(Debug, Clone)]
pub struct WriteReceiptJournal {
    session_id: String,
    journal_path: PathBuf,
}

impl WriteReceiptJournal {
    /// Open or prepare the receipt journal under
    /// `<state_root>/sessions/<validated_session_id>/write_receipts.json`.
    /// The caller supplies an existing, durable state root. Reads create
    /// nothing. A write creates and syncs only the two journal directories.
    pub fn open(
        state_root: impl AsRef<Path>,
        session_id: &str,
    ) -> Result<Self, RecoveryReceiptError> {
        let valid_session = validate_identifier("session_id", session_id)?;
        let journal_path = state_root
            .as_ref()
            .join("sessions")
            .join(&valid_session)
            .join("write_receipts.json");
        Ok(Self {
            session_id: valid_session,
            journal_path,
        })
    }

    /// Return the on-disk path of the session's write receipt journal.
    pub fn path(&self) -> &Path {
        &self.journal_path
    }

    /// Persist a new `InFlight` write intent before dispatching to an external service.
    ///
    /// Refuses duplicate `intent_id` or `idempotency_key` values so a prior
    /// write can never be replayed under the same identity.
    /// Dispatch only on success. A directory sync can fail after the intent
    /// becomes visible, so inspect the existing intent on an I/O error.
    pub fn record_dispatch(
        &self,
        intent_id: &str,
        tool_name: &str,
        idempotency_key: &str,
        args_hash: &str,
        dispatched_at_ms: u64,
    ) -> Result<WriteReceiptRecord, RecoveryReceiptError> {
        let intent_id = validate_identifier("intent_id", intent_id)?;
        let tool_name = validate_identifier("tool_name", tool_name)?;
        let idempotency_key = validate_identifier("idempotency_key", idempotency_key)?;
        let args_hash = validate_identifier("args_hash", args_hash)?;

        let _guard = self.lock_for_update()?;
        let mut records = self.load_records()?;
        if records.contains_key(&intent_id) {
            return Err(RecoveryReceiptError::DuplicateDispatch {
                detail: format!("intent_id '{intent_id}' already recorded"),
            });
        }
        if records
            .values()
            .any(|existing| existing.idempotency_key == idempotency_key)
        {
            return Err(RecoveryReceiptError::DuplicateDispatch {
                detail: format!("idempotency_key '{idempotency_key}' already recorded"),
            });
        }

        let record = WriteReceiptRecord {
            intent_id: intent_id.clone(),
            tool_name,
            idempotency_key,
            args_hash,
            dispatched_at_ms,
            outcome: WriteOutcome::InFlight,
        };
        records.insert(intent_id, record.clone());
        // Admission must leave every unfinished write room to settle, even if
        // each receives a maximum-length receipt. Older journals may still
        // record any settlement that fits without meeting this new reserve.
        let unfinished = records
            .values()
            .filter(|r| r.outcome.is_unresolved())
            .count();
        self.save_records(records, unfinished as u64 * MAX_OUTCOME_GROWTH)?;
        Ok(record)
    }

    /// Transition an `InFlight` write intent to `Confirmed` once acknowledged.
    pub fn record_confirmed(
        &self,
        intent_id: &str,
        receipt_id: &str,
        summary: &str,
        confirmed_at_ms: u64,
    ) -> Result<WriteReceiptRecord, RecoveryReceiptError> {
        let intent_id = validate_identifier("intent_id", intent_id)?;
        let receipt_id = validate_identifier("receipt_id", receipt_id)?;
        let summary = sanitize_bounded_text(summary);

        let _guard = self.lock_for_update()?;
        let mut records = self.load_records()?;
        let Some(record) = records.get_mut(&intent_id) else {
            return Err(RecoveryReceiptError::NotFound { intent_id });
        };
        if !matches!(record.outcome, WriteOutcome::InFlight) {
            return Err(RecoveryReceiptError::InvalidTransition {
                intent_id,
                detail: "only InFlight intents may transition to Confirmed".to_string(),
            });
        }
        record.outcome = WriteOutcome::Confirmed {
            receipt_id,
            summary,
            confirmed_at_ms,
        };
        let updated = record.clone();
        self.save_records(records, 0)?;
        Ok(updated)
    }

    /// Reconcile a persisted write intent after a restart or dropped connection.
    ///
    /// Always returns `ReplayPolicy::DoNotReplay` so unacknowledged writes are
    /// never silently replayed.
    pub fn reconcile_after_restart(
        &self,
        intent_id: &str,
        external_receipt: Option<ExternalReceipt>,
        now_ms: u64,
    ) -> Result<(WriteReceiptRecord, ReplayPolicy), RecoveryReceiptError> {
        let intent_id = validate_identifier("intent_id", intent_id)?;
        let _guard = self.lock_for_update()?;
        let mut records = self.load_records()?;
        let Some(record) = records.get_mut(&intent_id) else {
            return Err(RecoveryReceiptError::NotFound { intent_id });
        };
        if !record.outcome.is_unresolved() {
            // A previous attempt may have renamed the file but failed to
            // flush its directory. A visible receipt alone cannot prove that.
            sync_parent_dir(&self.journal_path)
                .map_err(|e| RecoveryReceiptError::Io(e.to_string()))?;
            return Ok((record.clone(), ReplayPolicy::DoNotReplay));
        }

        match external_receipt {
            Some(receipt) => {
                let receipt_id = validate_identifier("receipt_id", &receipt.receipt_id)?;
                let receipt_key = validate_identifier("idempotency_key", &receipt.idempotency_key)?;
                if receipt_key != record.idempotency_key {
                    return Err(RecoveryReceiptError::ReceiptKeyMismatch { intent_id });
                }
                record.outcome = WriteOutcome::Reconciled {
                    receipt_id,
                    summary: sanitize_bounded_text(&receipt.summary),
                    reconciled_at_ms: now_ms,
                };
            }
            None => {
                record.outcome = WriteOutcome::OutcomeUnknown {
                    reason: "connection lost before external write acknowledgement".to_string(),
                    inspect_ref: format!("receipt:{}:{}", self.session_id, record.intent_id),
                    marked_at_ms: now_ms,
                };
            }
        }
        let updated = record.clone();
        self.save_records(records, 0)?;
        Ok((updated, ReplayPolicy::DoNotReplay))
    }

    /// Return all unresolved (`InFlight` or `OutcomeUnknown`) records sorted by `intent_id`.
    pub fn inspect_unresolved(&self) -> Result<Vec<WriteReceiptRecord>, RecoveryReceiptError> {
        match self.journal_dir(false) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(RecoveryReceiptError::Io(e.to_string())),
        }
        let records = self.load_records()?;
        Ok(records
            .into_values()
            .filter(|r| r.outcome.is_unresolved())
            .collect())
    }

    fn load_records(&self) -> Result<BTreeMap<String, WriteReceiptRecord>, RecoveryReceiptError> {
        let meta = match fs::symlink_metadata(&self.journal_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(err) => return Err(RecoveryReceiptError::Io(err.to_string())),
        };
        if !meta.is_file() || is_redirect(&meta) {
            return Err(RecoveryReceiptError::Io(
                "write receipt journal path must be a regular non-symlink file".to_string(),
            ));
        }
        check_journal_size(meta.len())?;
        let bytes =
            fs::read(&self.journal_path).map_err(|e| RecoveryReceiptError::Io(e.to_string()))?;
        let doc: JournalDocument = serde_json::from_slice(&bytes)
            .map_err(|e| RecoveryReceiptError::CorruptJournal(e.to_string()))?;
        if doc.version != JOURNAL_VERSION {
            return Err(RecoveryReceiptError::CorruptJournal(format!(
                "unsupported journal version {}",
                doc.version
            )));
        }
        Ok(doc.records)
    }

    fn journal_dir(&self, create: bool) -> std::io::Result<&Path> {
        use std::io::ErrorKind;
        let dir = self.journal_path.parent().ok_or(ErrorKind::InvalidInput)?;
        let sessions = dir.parent().ok_or(ErrorKind::InvalidInput)?;
        for link in [sessions, dir] {
            if create {
                match fs::create_dir(link) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                    Err(e) => {
                        return Err(std::io::Error::new(
                            e.kind(),
                            format!("create receipt directory: {e}"),
                        ));
                    }
                }
            }
            let meta = fs::symlink_metadata(link)?;
            if !meta.is_dir() || is_redirect(&meta) {
                return Err(std::io::Error::other("invalid receipt journal directory"));
            }
            if create {
                // A previous writer may have stopped between mkdir and the parent sync.
                sync_parent_dir(link)?;
            }
        }
        Ok(dir)
    }

    // Lock a stable sibling, not the JSON file that each save replaces. Keep
    // the handle alive from before load_records through the directory sync.
    fn lock_for_update(&self) -> Result<fs::File, RecoveryReceiptError> {
        let io = |e: std::io::Error| RecoveryReceiptError::Io(e.to_string());
        let parent = self.journal_dir(true).map_err(io)?;
        set_owner_only_dir(parent)?;

        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        opts.mode(0o600).custom_flags(no_follow(libc::O_NONBLOCK));
        #[cfg(windows)]
        opts.custom_flags(LOCK_OPEN_FLAGS);
        let lock = opts
            .open(self.journal_path.with_extension("lock"))
            .map_err(io)?;
        let meta = lock.metadata().map_err(io)?;
        if !meta.is_file() || is_redirect(&meta) {
            return Err(RecoveryReceiptError::Io(
                "journal lock must be a regular file".to_string(),
            ));
        }
        lock.lock().map_err(io)?;
        Ok(lock)
    }

    fn save_records(
        &self,
        records: BTreeMap<String, WriteReceiptRecord>,
        reserved: u64,
    ) -> Result<(), RecoveryReceiptError> {
        let doc = JournalDocument {
            version: JOURNAL_VERSION,
            records,
        };
        let payload =
            serde_json::to_vec_pretty(&doc).map_err(|e| RecoveryReceiptError::Io(e.to_string()))?;
        check_journal_size(payload.len() as u64 + reserved)?;
        let tmp = self.journal_path.with_file_name(format!(
            ".write_receipts.{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        let write_res = write_and_rename_temp(&tmp, &self.journal_path, &payload);
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(RecoveryReceiptError::Io(err.to_string()));
        }
        Ok(())
    }
}

fn check_journal_size(bytes: u64) -> Result<(), RecoveryReceiptError> {
    if bytes > MAX_JOURNAL_BYTES {
        return Err(RecoveryReceiptError::Io(format!(
            "write receipt journal exceeds {MAX_JOURNAL_BYTES} byte limit"
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn no_follow(flags: i32) -> i32 {
    flags | libc::O_NOFOLLOW
}

#[cfg(any(windows, test))]
fn is_reparse_point(attributes: u32) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn is_redirect(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        is_reparse_point(meta.file_attributes())
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

fn sync_parent_dir(path: &Path) -> std::io::Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut opts = OpenOptions::new();
    #[cfg(not(windows))]
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(no_follow(libc::O_DIRECTORY));
    #[cfg(windows)]
    // Directory access and backup semantics, as for the turn checkpoint journal.
    opts.access_mode(0x0010_0083).custom_flags(0x0220_0000);
    opts.open(dir)?.sync_all()
}

fn write_and_rename_temp(tmp: &Path, target: &Path, payload: &[u8]) -> std::io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(tmp)?;
    file.write_all(payload)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, target)?;
    sync_parent_dir(target)
}

#[cfg(unix)]
fn set_owner_only_dir(dir: &Path) -> Result<(), RecoveryReceiptError> {
    use std::os::unix::fs::PermissionsExt;
    OpenOptions::new()
        .read(true)
        .custom_flags(no_follow(libc::O_DIRECTORY))
        .open(dir)
        .and_then(|file| file.set_permissions(fs::Permissions::from_mode(0o700)))
        .map_err(|e| RecoveryReceiptError::Io(e.to_string()))
}

#[cfg(not(unix))]
fn set_owner_only_dir(_dir: &Path) -> Result<(), RecoveryReceiptError> {
    Ok(())
}

fn validate_identifier(field: &'static str, raw: &str) -> Result<String, RecoveryReceiptError> {
    if raw.is_empty() || raw.len() > MAX_ID_LEN {
        return Err(RecoveryReceiptError::InvalidIdentifier {
            field,
            detail: format!("must be 1..={MAX_ID_LEN} bytes"),
        });
    }
    if raw == "." || raw.contains("..") {
        return Err(RecoveryReceiptError::InvalidIdentifier {
            field,
            detail: "path traversal segments are forbidden".to_string(),
        });
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(RecoveryReceiptError::InvalidIdentifier {
            field,
            detail: "contains disallowed characters".to_string(),
        });
    }
    Ok(raw.to_string())
}

fn sanitize_bounded_text(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    cleaned.trim().chars().take(MAX_TEXT_CHARS).collect()
}

#[cfg(test)]
#[path = "recovery_receipt_tests.rs"]
mod tests;
