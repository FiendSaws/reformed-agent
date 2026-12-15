//! Budgets, path/identifier validation and hardened internal Git runner (`T3C-1`).

use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use hermes_core::git::{lazy_fetch_guard, LazyFetchGuard};
use hermes_core::subprocess::CommandNoWindowExt;
use tempfile::TempDir;
use thiserror::Error;

/// Hidden ref namespace for internal turn checkpoints.
/// Note: hidden refs live in the Git object database and are not private storage.
pub const CHECKPOINT_REF_PREFIX: &str = "refs/reformed-checkpoints";

/// Maximum stderr bytes buffered from an internal Git command (64 KiB).
const MAX_STDERR_BYTES: u64 = 64 * 1024;
/// Default maximum stdout bytes for metadata Git commands (4 MiB).
pub(crate) const MAX_META_STDOUT_BYTES: u64 = 4 * 1024 * 1024;

/// Inherited Git environment variables cleared before every internal Git call.
const CLEARED_GIT_ENV: [&str; 13] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_GRAFT_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_NAMESPACE",
    "GIT_EXEC_PATH",
];

/// Windows reserved device base names rejected in relative checkpoint paths.
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Explicit resource caps enforced before inserting objects into Git.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointLimits {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_files: usize,
    pub max_retained_turns: usize,
    pub command_timeout: Duration,
}

impl Default for CheckpointLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 2 * 1024 * 1024,
            max_total_bytes: 16 * 1024 * 1024,
            max_files: 256,
            max_retained_turns: 32,
            command_timeout: Duration::from_secs(15),
        }
    }
}

/// Typed failure modes for hardened Git checkpoint operations.
#[derive(Debug, Error)]
pub enum CheckpointError {
    #[error("path is not inside a Git worktree")]
    NotAGitRepo,
    #[error("installed Git version does not support safe checkpointing")]
    UnsupportedGitVersion,
    #[error("invalid checkpoint identifier: {0}")]
    InvalidIdentifier(String),
    #[error("invalid or unsafe relative path: {0}")]
    InvalidPath(String),
    #[error("refusing symlink or non-regular file at path: {0}")]
    SymlinkOrSpecialFile(String),
    #[error("submodules/gitlinks are unsupported in V1 checkpoints: {0}")]
    SubmoduleUnsupported(String),
    #[error("file exceeds per-file checkpoint limit ({bytes} > {limit} bytes): {path}")]
    FileTooLarge {
        path: String,
        bytes: u64,
        limit: u64,
    },
    #[error("checkpoint exceeds total budget ({detail})")]
    BudgetExceeded { detail: String },
    #[error("checkpoint record does not match target repository or is invalid: {0}")]
    ProvenanceMismatch(String),
    #[error("refusing symbolic checkpoint ref: {0}")]
    SymbolicRef(String),
    #[error("workspace diverged from expected checkpoint state; refusing destructive restore")]
    WorkspaceDiverged,
    #[error("git checkpoint command timed out")]
    TimedOut,
    #[error("git checkpoint command failed: {0}")]
    GitFailed(String),
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
}

/// Validates a ref component (`session_id` or `turn_id`) strictly as
/// `[A-Za-z0-9._-]{1,64}` with no leading `.` or `-` and no `..`.
pub fn validate_identifier(raw: &str) -> Result<&str, CheckpointError> {
    if raw.is_empty() || raw.len() > 64 {
        return Err(CheckpointError::InvalidIdentifier(
            "must be 1..=64 ASCII characters".into(),
        ));
    }
    if raw.starts_with('.') || raw.starts_with('-') || raw.contains("..") {
        return Err(CheckpointError::InvalidIdentifier(
            "must not start with '.' or '-' or contain '..'".into(),
        ));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(CheckpointError::InvalidIdentifier(
            "must match [A-Za-z0-9._-]+".into(),
        ));
    }
    Ok(raw)
}

/// Validates a full SHA-1 (40) or SHA-256 (64) lowercase/uppercase hex object ID.
pub(crate) fn validate_hex_oid(raw: &str) -> Result<&str, CheckpointError> {
    if (raw.len() == 40 || raw.len() == 64) && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(raw);
    }
    Err(CheckpointError::InvalidIdentifier(format!(
        "invalid object ID: {raw}"
    )))
}

/// Validates that `raw` is either a full hex OID or a strict hidden checkpoint ref
/// `refs/reformed-checkpoints/<session_id>/<turn_id>`.
pub(crate) fn validate_checkpoint_ref_or_oid(raw: &str) -> Result<&str, CheckpointError> {
    if validate_hex_oid(raw).is_ok() {
        return Ok(raw);
    }
    let prefix = format!("{CHECKPOINT_REF_PREFIX}/");
    if let Some((session, turn)) = raw.strip_prefix(&prefix).and_then(|r| r.split_once('/')) {
        if !turn.contains('/')
            && validate_identifier(session).is_ok()
            && validate_identifier(turn).is_ok()
        {
            return Ok(raw);
        }
    }
    Err(CheckpointError::InvalidIdentifier(format!(
        "expected checkpoint ref or full hex OID: {raw}"
    )))
}

fn is_unsafe_segment(s: &str) -> bool {
    if s.eq_ignore_ascii_case(".git")
        || s.to_ascii_lowercase().starts_with(".hermes-cp-restore-")
        || s.contains(':')
        || s.contains('\0')
        || s.ends_with('.')
        || s.ends_with(' ')
    {
        return true;
    }
    let stem = s.split('.').next().unwrap_or(s);
    WINDOWS_RESERVED_NAMES
        .iter()
        .any(|r| stem.eq_ignore_ascii_case(r))
}

/// Resolved worktree paths and optional HEAD commit OID.
#[derive(Debug, Clone)]
pub(crate) struct WorktreeInfo {
    pub top: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub head_oid: Option<String>,
}

/// Returns `Err(TimedOut)` when the operation-wide deadline has elapsed.
pub(crate) fn check_deadline(deadline: Instant) -> Result<(), CheckpointError> {
    if Instant::now() >= deadline {
        return Err(CheckpointError::TimedOut);
    }
    Ok(())
}

pub(crate) fn recv_pipe_bounded(
    rx: &mpsc::Receiver<Vec<u8>>,
    deadline: Instant,
) -> Result<Vec<u8>, CheckpointError> {
    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| CheckpointError::TimedOut)
}

fn path_within_excluded(candidate: &Path, excluded: &[PathBuf]) -> bool {
    if excluded.is_empty() {
        return false;
    }
    let canon = std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    excluded.iter().any(|ex| {
        canon == *ex || canon.starts_with(ex) || candidate == *ex || candidate.starts_with(ex)
    })
}

/// Validates that `rel` is a safe relative workspace path without traversal,
/// `.git` components, resolved Git metadata dirs, Windows reserved names/ADS,
/// or symlink/special-file ancestors.
pub(crate) fn validate_rel_path_excluding(
    worktree_root: &Path,
    rel: &Path,
    excluded_dirs: &[&Path],
) -> Result<String, CheckpointError> {
    if rel.is_absolute() || rel.as_os_str().is_empty() {
        return Err(CheckpointError::InvalidPath(rel.display().to_string()));
    }
    let canon_excluded: Vec<PathBuf> = excluded_dirs
        .iter()
        .map(|d| std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf()))
        .collect();
    let comps: Vec<Component<'_>> = rel.components().collect();
    let mut parts: Vec<String> = Vec::with_capacity(comps.len());
    let mut cursor = worktree_root.to_path_buf();
    for (idx, comp) in comps.iter().enumerate() {
        let Component::Normal(seg) = comp else {
            return Err(CheckpointError::InvalidPath(rel.display().to_string()));
        };
        let s = seg
            .to_str()
            .ok_or_else(|| CheckpointError::InvalidPath(rel.display().to_string()))?;
        if is_unsafe_segment(s) {
            return Err(CheckpointError::InvalidPath(rel.display().to_string()));
        }
        cursor.push(seg);
        if path_within_excluded(&cursor, &canon_excluded) {
            return Err(CheckpointError::InvalidPath(rel.display().to_string()));
        }
        let is_last = idx + 1 == comps.len();
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                let ft = meta.file_type();
                if ft.is_symlink() || (!is_last && !ft.is_dir()) {
                    return Err(CheckpointError::SymlinkOrSpecialFile(
                        rel.display().to_string(),
                    ));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(CheckpointError::Io(e)),
        }
        parts.push(s.to_owned());
    }
    Ok(parts.join("/"))
}

/// Validates that `rel` is a safe relative workspace path without traversal,
/// `.git` components, Windows reserved names/ADS, or symlink/special-file ancestors.
pub fn validate_rel_path(worktree_root: &Path, rel: &Path) -> Result<String, CheckpointError> {
    validate_rel_path_excluding(worktree_root, rel, &[])
}

/// Creates a guaranteed-empty temporary directory used for `core.hooksPath`.
pub(crate) fn empty_hooks_dir() -> Result<TempDir, CheckpointError> {
    Ok(TempDir::new()?)
}

/// Builds a hardened internal Git command with cleared `GIT_*` env, empty hooks dir,
/// disabled fsmonitor/filters/external diff/network protocols and `--no-lazy-fetch`.
pub(crate) fn hardened_git_cmd(
    worktree_root: &Path,
    hooks_dir: &Path,
    index_file: Option<&Path>,
) -> Result<Command, CheckpointError> {
    let guard = lazy_fetch_guard().ok_or(CheckpointError::UnsupportedGitVersion)?;
    let mut cmd = Command::new("git");
    for key in CLEARED_GIT_ENV {
        cmd.env_remove(key);
    }
    let now_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1_700_000_000, |d| d.as_secs());
    let date = format!("{now_epoch} +0000");
    cmd.current_dir(worktree_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "reformed-checkpoint")
        .env("GIT_AUTHOR_EMAIL", "checkpoint@local")
        .env("GIT_COMMITTER_NAME", "reformed-checkpoint")
        .env("GIT_COMMITTER_EMAIL", "checkpoint@local")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .suppress_windows_console();
    if guard == LazyFetchGuard::Flag {
        cmd.arg("--no-lazy-fetch");
    }
    cmd.args([
        "--no-replace-objects",
        "--no-optional-locks",
        "-c",
        "core.fsmonitor=false",
        "-c",
        &format!("core.hooksPath={}", hooks_dir.display()),
        "-c",
        "core.autocrlf=false",
        "-c",
        "core.safecrlf=false",
        "-c",
        "core.symlinks=false",
        "-c",
        "diff.external=",
        "-c",
        "diff.textconv=false",
        "-c",
        "protocol.allow=never",
        "-c",
        "core.sshCommand=false",
    ]);
    if let Some(idx) = index_file {
        cmd.env("GIT_INDEX_FILE", idx);
    }
    Ok(cmd)
}

/// Runs `cmd` with an operation-wide `deadline`, optional stdin bytes and bounded
/// stdout/stderr collection.
pub(crate) fn run_git_bounded(
    mut cmd: Command,
    stdin_bytes: Option<Vec<u8>>,
    deadline: Instant,
    max_stdout: u64,
) -> Result<Output, CheckpointError> {
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn()?;
    let stdin_handle = stdin_bytes.map(|bytes| {
        let mut pipe = child.stdin.take();
        std::thread::spawn(move || {
            if let Some(ref mut p) = pipe {
                let _ = p.write_all(&bytes);
            }
        })
    });
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let out_cap = max_stdout.saturating_add(1);
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = stdout_pipe {
            let _ = p.take(out_cap).read_to_end(&mut buf);
        }
        let _ = out_tx.send(buf);
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = stderr_pipe {
            let _ = p.take(MAX_STDERR_BYTES).read_to_end(&mut buf);
        }
        let _ = err_tx.send(buf);
    });
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CheckpointError::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let stdout = recv_pipe_bounded(&out_rx, deadline)?;
    let stderr = recv_pipe_bounded(&err_rx, deadline)?;
    if let Some(h) = stdin_handle {
        let _ = h.join();
    }
    if stdout.len() as u64 > max_stdout {
        return Err(CheckpointError::BudgetExceeded {
            detail: format!("git stdout exceeded {max_stdout} bytes"),
        });
    }
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

pub(crate) fn run_git_checked(
    cmd: Command,
    stdin_bytes: Option<Vec<u8>>,
    deadline: Instant,
    max_stdout: u64,
) -> Result<Vec<u8>, CheckpointError> {
    let out = run_git_bounded(cmd, stdin_bytes, deadline, max_stdout)?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(CheckpointError::GitFailed(msg));
    }
    Ok(out.stdout)
}

/// Returns `true` when `path` is a platform-native filesystem root (`/` on Unix
/// or a drive / UNC root such as `C:\`, `\\?\C:\`, `\\server\share` on Windows).
pub(crate) fn is_filesystem_root(path: &Path) -> bool {
    path.has_root() && path.parent().is_none()
}

pub(super) fn checked_worktree_path(path: &Path) -> Result<PathBuf, CheckpointError> {
    // Reject literal UNC roots before a network lookup. Use the resolved path
    // so retargeting a caller's symlink cannot redirect subsequent reads.
    if !is_filesystem_root(path) {
        let resolved = path.canonicalize()?;
        if !is_filesystem_root(&resolved) {
            return Ok(resolved);
        }
    }
    Err(CheckpointError::InvalidPath(format!(
        "refusing to checkpoint filesystem root: {}",
        path.display()
    )))
}

/// Resolves canonical absolute worktree root, Git dir, common Git dir and HEAD OID,
/// distinguishing a genuinely unborn repository from corrupt refs or operational failures.
pub(crate) fn resolve_worktree_info(
    worktree_root: &Path,
    hooks_dir: &Path,
    deadline: Instant,
) -> Result<WorktreeInfo, CheckpointError> {
    let worktree_root = checked_worktree_path(worktree_root)?;
    let mut top_cmd = hardened_git_cmd(&worktree_root, hooks_dir, None)?;
    top_cmd.args([
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-dir",
        "--git-common-dir",
    ]);
    let raw = run_git_bounded(top_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    if !raw.status.success() {
        return Err(CheckpointError::NotAGitRepo);
    }
    let text = String::from_utf8(raw.stdout)
        .map_err(|_| CheckpointError::GitFailed("non-UTF-8 rev-parse output".into()))?;
    let mut lines = text.lines();
    let top = checked_worktree_path(Path::new(lines.next().ok_or(CheckpointError::NotAGitRepo)?))?;
    let git_dir = PathBuf::from(lines.next().ok_or(CheckpointError::NotAGitRepo)?.trim());
    let common_dir = PathBuf::from(lines.next().ok_or(CheckpointError::NotAGitRepo)?.trim());
    let mut head_cmd = hardened_git_cmd(&top, hooks_dir, None)?;
    head_cmd.args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]);
    let head_out = run_git_bounded(head_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    if head_out.status.success() {
        let oid = String::from_utf8_lossy(&head_out.stdout).trim().to_owned();
        return Ok(WorktreeInfo {
            top,
            git_dir,
            common_dir,
            head_oid: Some(validate_hex_oid(&oid)?.to_owned()),
        });
    }
    // Distinguish genuinely unborn HEAD (missing branch ref) from existing corrupt branch refs.
    let mut sym_cmd = hardened_git_cmd(&top, hooks_dir, None)?;
    sym_cmd.args(["symbolic-ref", "--quiet", "HEAD"]);
    let sym_out = run_git_bounded(sym_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    if sym_out.status.success() {
        let symref = String::from_utf8_lossy(&sym_out.stdout).trim().to_owned();
        let mut sr = hardened_git_cmd(&top, hooks_dir, None)?;
        sr.args(["show-ref", "--verify", "--quiet", &symref]);
        let sr_out = run_git_bounded(sr, None, deadline, MAX_META_STDOUT_BYTES)?;
        if sr_out.status.success() || !sr_out.stderr.is_empty() || git_dir.join(&symref).exists() {
            return Err(CheckpointError::GitFailed(format!(
                "HEAD symbolic ref {symref} exists but is corrupt or invalid"
            )));
        }
        return Ok(WorktreeInfo {
            top,
            git_dir,
            common_dir,
            head_oid: None,
        });
    }
    Err(CheckpointError::GitFailed(
        String::from_utf8_lossy(&head_out.stderr).trim().to_owned(),
    ))
}
