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
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum accepted byte length for session, intent, tool, key, and receipt IDs.
pub const MAX_ID_LEN: usize = 128;
/// Maximum retained character count for sanitized receipt summaries and reasons.
pub const MAX_TEXT_CHARS: usize = 512;
/// Maximum accepted on-disk journal file size in bytes (1 MiB).
pub const MAX_JOURNAL_BYTES: u64 = 1_048_576;

const JOURNAL_VERSION: u32 = 1;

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
        self.save_records(&records)?;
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
        self.save_records(&records)?;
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
        let mut records = self.load_records()?;
        let Some(record) = records.get_mut(&intent_id) else {
            return Err(RecoveryReceiptError::NotFound { intent_id });
        };
        if matches!(
            record.outcome,
            WriteOutcome::Confirmed { .. } | WriteOutcome::Reconciled { .. }
        ) {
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
        self.save_records(&records)?;
        Ok((updated, ReplayPolicy::DoNotReplay))
    }

    /// Return all unresolved (`InFlight` or `OutcomeUnknown`) records sorted by `intent_id`.
    pub fn inspect_unresolved(&self) -> Result<Vec<WriteReceiptRecord>, RecoveryReceiptError> {
        let records = self.load_records()?;
        Ok(records
            .into_values()
            .filter(|r| {
                matches!(
                    r.outcome,
                    WriteOutcome::InFlight | WriteOutcome::OutcomeUnknown { .. }
                )
            })
            .collect())
    }

    fn load_records(&self) -> Result<BTreeMap<String, WriteReceiptRecord>, RecoveryReceiptError> {
        let meta = match fs::symlink_metadata(&self.journal_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(err) => return Err(RecoveryReceiptError::Io(err.to_string())),
        };
        if !meta.is_file() {
            return Err(RecoveryReceiptError::Io(
                "write receipt journal path must be a regular non-symlink file".to_string(),
            ));
        }
        if meta.len() > MAX_JOURNAL_BYTES {
            return Err(RecoveryReceiptError::Io(format!(
                "write receipt journal exceeds {MAX_JOURNAL_BYTES} byte limit"
            )));
        }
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

    fn save_records(
        &self,
        records: &BTreeMap<String, WriteReceiptRecord>,
    ) -> Result<(), RecoveryReceiptError> {
        let parent = self
            .journal_path
            .parent()
            .ok_or_else(|| RecoveryReceiptError::Io("journal path has no parent".to_string()))?;
        fs::create_dir_all(parent).map_err(|e| RecoveryReceiptError::Io(e.to_string()))?;
        set_owner_only_dir(parent)?;

        let doc = JournalDocument {
            version: JOURNAL_VERSION,
            records: records.clone(),
        };
        let payload =
            serde_json::to_vec_pretty(&doc).map_err(|e| RecoveryReceiptError::Io(e.to_string()))?;
        let tmp = parent.join(format!(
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

fn write_and_rename_temp(tmp: &Path, target: &Path, payload: &[u8]) -> std::io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(tmp)?;
    file.write_all(payload)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, target)
}

#[cfg(unix)]
fn set_owner_only_dir(dir: &Path) -> Result<(), RecoveryReceiptError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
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
