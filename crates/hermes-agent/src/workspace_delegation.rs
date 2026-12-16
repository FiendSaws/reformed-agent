//! Destination-scoped session workspace moves and per-session delegation pause control.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

/// Maximum length of a session identifier accepted by workspace/delegation helpers.
pub const MAX_SESSION_ID_LEN: usize = 128;
/// Maximum byte length of a stored workspace metadata JSON file (64 KiB).
pub const MAX_WORKSPACE_META_BYTES: u64 = 65_536;
const MAX_WORKSPACE_META_READ_BYTES: u64 = 65_537;
/// Maximum UTF-8 byte length kept for a delegation pause reason.
pub const MAX_PAUSE_REASON_LEN: usize = 256;

/// Persisted workspace binding for a session, updated atomically on move.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWorkspaceRecord {
    pub session_id: String,
    pub workspace: PathBuf,
    pub move_epoch: u64,
    pub previous_workspace: Option<PathBuf>,
}

/// Errors returned by [`SessionWorkspaceMover`] and [`DelegationPauseController`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceMoveError {
    InvalidSessionId,
    EmptyDestination,
    PathTraversal,
    FilesystemRoot,
    NotADirectory,
    SymlinkEscape,
    OutsideAllowedRoots,
    CrossRootMove,
    Io(String),
}

impl fmt::Display for WorkspaceMoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSessionId => write!(f, "invalid session id"),
            Self::EmptyDestination => write!(f, "destination path is empty"),
            Self::PathTraversal => {
                write!(f, "destination path contains parent-directory traversal")
            }
            Self::FilesystemRoot => write!(f, "destination path cannot be a filesystem root"),
            Self::NotADirectory => write!(f, "destination path is not a directory"),
            Self::SymlinkEscape => write!(f, "destination symlink escapes allowed workspace roots"),
            Self::OutsideAllowedRoots => {
                write!(f, "destination path is outside allowed workspace roots")
            }
            Self::CrossRootMove => {
                write!(f, "cross-root session workspace move is not permitted")
            }
            Self::Io(msg) => write!(f, "workspace metadata I/O error: {msg}"),
        }
    }
}

impl std::error::Error for WorkspaceMoveError {}

/// Validates and atomically applies destination-scoped session workspace moves.
#[derive(Debug, Clone)]
pub struct SessionWorkspaceMover {
    allowed_roots: Vec<PathBuf>,
    allow_cross_root: bool,
}

impl SessionWorkspaceMover {
    /// Creates a mover scoped to `allowed_roots` (empty = unscoped beyond basic
    /// non-root directory and traversal checks).
    pub fn new(
        allowed_roots: Vec<PathBuf>,
        allow_cross_root: bool,
    ) -> Result<Self, WorkspaceMoveError> {
        let mut canonical_roots = Vec::with_capacity(allowed_roots.len());
        for root in allowed_roots {
            let canon =
                fs::canonicalize(&root).map_err(|e| WorkspaceMoveError::Io(e.to_string()))?;
            if !canon.is_dir() {
                return Err(WorkspaceMoveError::NotADirectory);
            }
            if canon.parent().is_none() {
                return Err(WorkspaceMoveError::FilesystemRoot);
            }
            canonical_roots.push(canon);
        }
        Ok(Self {
            allowed_roots: canonical_roots,
            allow_cross_root,
        })
    }

    /// Validates `destination` and returns its canonical directory path.
    pub fn validate_destination(&self, destination: &Path) -> Result<PathBuf, WorkspaceMoveError> {
        if destination.as_os_str().is_empty() {
            return Err(WorkspaceMoveError::EmptyDestination);
        }
        if destination
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(WorkspaceMoveError::PathTraversal);
        }
        let lmeta =
            fs::symlink_metadata(destination).map_err(|_| WorkspaceMoveError::NotADirectory)?;
        let is_symlink = lmeta.file_type().is_symlink();
        let canon = fs::canonicalize(destination).map_err(|_| WorkspaceMoveError::NotADirectory)?;
        if !canon.is_dir() {
            return Err(WorkspaceMoveError::NotADirectory);
        }
        if canon.parent().is_none() {
            return Err(WorkspaceMoveError::FilesystemRoot);
        }
        if !self.allowed_roots.is_empty() && self.root_index(&canon).is_none() {
            return Err(if is_symlink {
                WorkspaceMoveError::SymlinkEscape
            } else {
                WorkspaceMoveError::OutsideAllowedRoots
            });
        }
        Ok(canon)
    }

    /// Loads an existing workspace record for `session_id` from `meta_dir`, if present.
    pub fn load_record(
        meta_dir: &Path,
        session_id: &str,
    ) -> Result<Option<SessionWorkspaceRecord>, WorkspaceMoveError> {
        validate_session_id(session_id)?;
        let path = record_path(meta_dir, session_id);
        let file = match OpenOptions::new().read(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(WorkspaceMoveError::Io(e.to_string())),
        };
        let mut buf = Vec::new();
        file.take(MAX_WORKSPACE_META_READ_BYTES)
            .read_to_end(&mut buf)
            .map_err(|e| WorkspaceMoveError::Io(e.to_string()))?;
        if buf.len() as u64 > MAX_WORKSPACE_META_BYTES {
            return Err(WorkspaceMoveError::Io(
                "metadata file exceeds size limit".into(),
            ));
        }
        let rec: SessionWorkspaceRecord =
            serde_json::from_slice(&buf).map_err(|e| WorkspaceMoveError::Io(e.to_string()))?;
        Ok(Some(rec))
    }

    /// Validates `destination`, enforces cross-root policy against any existing
    /// binding, and atomically writes the updated [`SessionWorkspaceRecord`].
    pub fn move_session_workspace(
        &self,
        meta_dir: &Path,
        session_id: &str,
        destination: &Path,
    ) -> Result<SessionWorkspaceRecord, WorkspaceMoveError> {
        validate_session_id(session_id)?;
        let dest = self.validate_destination(destination)?;
        let existing = Self::load_record(meta_dir, session_id)?;
        if !self.allow_cross_root && !self.allowed_roots.is_empty() {
            if let Some(prev) = existing.as_ref() {
                if self.root_index(&prev.workspace) != self.root_index(&dest) {
                    return Err(WorkspaceMoveError::CrossRootMove);
                }
            }
        }
        let (move_epoch, previous_workspace) = match existing {
            Some(prev) => (prev.move_epoch.saturating_add(1), Some(prev.workspace)),
            None => (1, None),
        };
        let record = SessionWorkspaceRecord {
            session_id: session_id.to_string(),
            workspace: dest,
            move_epoch,
            previous_workspace,
        };
        write_record_atomic(meta_dir, session_id, &record)?;
        Ok(record)
    }

    fn root_index(&self, canon: &Path) -> Option<usize> {
        self.allowed_roots
            .iter()
            .position(|root| canon.starts_with(root))
    }
}

fn validate_session_id(session_id: &str) -> Result<(), WorkspaceMoveError> {
    if session_id.is_empty()
        || session_id.len() > MAX_SESSION_ID_LEN
        || !session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(WorkspaceMoveError::InvalidSessionId);
    }
    Ok(())
}

fn record_path(meta_dir: &Path, session_id: &str) -> PathBuf {
    meta_dir.join(format!("{session_id}.workspace.json"))
}

fn write_record_atomic(
    meta_dir: &Path,
    session_id: &str,
    record: &SessionWorkspaceRecord,
) -> Result<(), WorkspaceMoveError> {
    fs::create_dir_all(meta_dir).map_err(|e| WorkspaceMoveError::Io(e.to_string()))?;
    let payload =
        serde_json::to_vec_pretty(record).map_err(|e| WorkspaceMoveError::Io(e.to_string()))?;
    let tmp = meta_dir.join(format!(
        ".{session_id}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let target = record_path(meta_dir, session_id);
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &target)
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(WorkspaceMoveError::Io(err.to_string()));
    }
    Ok(())
}

/// Snapshot of a session's delegation pause state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegationPauseStatus {
    pub session_id: String,
    pub paused: bool,
    pub epoch: u64,
    pub reason: Option<String>,
}

#[derive(Debug, Default)]
struct SessionPauseState {
    paused: bool,
    epoch: u64,
    reason: Option<String>,
}

/// Poison-safe per-session delegation pause/resume/status controller.
#[derive(Debug, Default)]
pub struct DelegationPauseController {
    inner: Mutex<HashMap<String, SessionPauseState>>,
    notify: Notify,
}

impl DelegationPauseController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pauses delegation for `session_id`, incrementing its monotonic epoch.
    pub fn pause(
        &self,
        session_id: &str,
        reason: Option<&str>,
    ) -> Result<DelegationPauseStatus, WorkspaceMoveError> {
        validate_session_id(session_id)?;
        let normalized = reason.and_then(normalize_reason);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(session_id.to_string()).or_default();
        entry.paused = true;
        entry.epoch = entry.epoch.saturating_add(1);
        entry.reason = normalized;
        Ok(DelegationPauseStatus {
            session_id: session_id.to_string(),
            paused: entry.paused,
            epoch: entry.epoch,
            reason: entry.reason.clone(),
        })
    }

    /// Resumes delegation for `session_id`, incrementing its monotonic epoch
    /// and waking any bounded waiters.
    pub fn resume(&self, session_id: &str) -> Result<DelegationPauseStatus, WorkspaceMoveError> {
        validate_session_id(session_id)?;
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard.entry(session_id.to_string()).or_default();
            entry.paused = false;
            entry.epoch = entry.epoch.saturating_add(1);
            entry.reason = None;
            DelegationPauseStatus {
                session_id: session_id.to_string(),
                paused: entry.paused,
                epoch: entry.epoch,
                reason: None,
            }
        };
        self.notify.notify_waiters();
        Ok(status)
    }

    /// Returns the current delegation pause status for `session_id`.
    pub fn status(&self, session_id: &str) -> Result<DelegationPauseStatus, WorkspaceMoveError> {
        validate_session_id(session_id)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (paused, epoch, reason) = guard
            .get(session_id)
            .map(|s| (s.paused, s.epoch, s.reason.clone()))
            .unwrap_or((false, 0, None));
        Ok(DelegationPauseStatus {
            session_id: session_id.to_string(),
            paused,
            epoch,
            reason,
        })
    }

    /// Returns `true` when `session_id` is currently paused.
    pub fn is_paused(&self, session_id: &str) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(session_id).is_some_and(|s| s.paused)
    }

    /// Waits up to `timeout` for `session_id` to be unpaused. Returns `true` if
    /// unpaused (immediately or before `timeout`), or `false` if still paused
    /// when `timeout` elapses.
    pub async fn wait_until_resumed(&self, session_id: &str, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.is_paused(session_id) {
                return true;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            if tokio::time::timeout(remaining, notified).await.is_err() {
                return !self.is_paused(session_id);
            }
        }
    }
}

fn normalize_reason(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() <= MAX_PAUSE_REASON_LEN {
        return Some(trimmed.to_string());
    }
    let mut end = MAX_PAUSE_REASON_LEN;
    while !trimmed.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    Some(trimmed[..end].to_string())
}

#[cfg(test)]
#[path = "workspace_delegation_tests.rs"]
mod tests;
