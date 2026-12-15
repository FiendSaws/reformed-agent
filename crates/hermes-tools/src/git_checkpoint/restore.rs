//! Bounded workspace restoration from a captured checkpoint (`T3C-1`).
//!
//! Preflights repository provenance, commit/ref integrity, submodule boundaries,
//! entry modes, blob budgets and workspace divergence before mutating a single
//! file, then restores files directly from `record.tree_oid` via `git cat-file`
//! without running `git reset`, `git checkout`, or `git restore`, leaving the
//! user's `HEAD` and real staging index completely untouched.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::capture::CheckpointRecord;
use super::fs_ops::{
    apply_file_mode, cleanup_staged_temp, ensure_parent_dirs_nofollow, open_regular_nofollow,
    reject_submodules, reject_symbolic_ref, require_regular_if_exists, sha256_bytes,
    sync_dir_durable, verify_tree_oid, workspace_mode_matches, write_staged_atomic,
};
use super::limits::{
    check_deadline, empty_hooks_dir, hardened_git_cmd, resolve_worktree_info, run_git_bounded,
    run_git_checked, validate_hex_oid, validate_identifier, validate_rel_path_excluding,
    CheckpointError, CheckpointLimits, CHECKPOINT_REF_PREFIX, MAX_META_STDOUT_BYTES,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeBlob {
    mode: String,
    bytes: Vec<u8>,
}

fn canonical_eq(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

fn verify_provenance(
    top: &Path,
    common: &Path,
    hooks_dir: &Path,
    record: &CheckpointRecord,
    deadline: Instant,
) -> Result<String, CheckpointError> {
    if !record.complete {
        return Err(CheckpointError::ProvenanceMismatch(
            "checkpoint record is incomplete".into(),
        ));
    }
    let session = validate_identifier(&record.session_id)?;
    let turn = validate_identifier(&record.turn_id)?;
    let expected_ref = format!("{CHECKPOINT_REF_PREFIX}/{session}/{turn}");
    if record.ref_name != expected_ref {
        return Err(CheckpointError::ProvenanceMismatch(
            "ref_name does not match session_id/turn_id".into(),
        ));
    }
    if !canonical_eq(&record.repo_common_dir, common) || !canonical_eq(&record.worktree_root, top) {
        return Err(CheckpointError::ProvenanceMismatch(
            "record belongs to a different repository or worktree".into(),
        ));
    }
    let commit_oid = validate_hex_oid(&record.commit_oid)?;
    let tree_oid = validate_hex_oid(&record.tree_oid)?;

    // Confirm `commit_oid` is strictly a commit object, not a bare tree or tag.
    let mut ty_cmd = hardened_git_cmd(top, hooks_dir, None)?;
    ty_cmd.args(["cat-file", "-t", commit_oid]);
    let ty_out = run_git_bounded(ty_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    if !ty_out.status.success() || String::from_utf8_lossy(&ty_out.stdout).trim() != "commit" {
        return Err(CheckpointError::ProvenanceMismatch(
            "record commit_oid is not a valid commit object".into(),
        ));
    }

    // Confirm the hidden checkpoint ref is non-symbolic and still resolves to `commit_oid`.
    reject_symbolic_ref(top, hooks_dir, &record.ref_name, deadline)?;
    let mut ref_cmd = hardened_git_cmd(top, hooks_dir, None)?;
    ref_cmd.args([
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("{}^{{commit}}", record.ref_name),
    ]);
    let ref_out = run_git_bounded(ref_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    if !ref_out.status.success() || String::from_utf8_lossy(&ref_out.stdout).trim() != commit_oid {
        return Err(CheckpointError::ProvenanceMismatch(
            "checkpoint ref does not resolve to record commit_oid".into(),
        ));
    }

    let resolved_tree = verify_tree_oid(top, hooks_dir, commit_oid, deadline)?;
    if resolved_tree != tree_oid {
        return Err(CheckpointError::ProvenanceMismatch(
            "commit_oid tree does not match record tree_oid".into(),
        ));
    }
    Ok(resolved_tree)
}

pub(crate) fn parse_ls_tree_entry(
    entry: &[u8],
    rel: &str,
) -> Result<(String, String), CheckpointError> {
    let tab = entry
        .iter()
        .position(|&b| b == b'\t')
        .ok_or_else(|| CheckpointError::GitFailed("malformed ls-tree output".into()))?;
    let header = std::str::from_utf8(&entry[..tab])
        .map_err(|_| CheckpointError::GitFailed("non-UTF-8 ls-tree header".into()))?;
    let mut parts = header.split_whitespace();
    let mode = parts
        .next()
        .ok_or_else(|| CheckpointError::GitFailed("missing mode in ls-tree".into()))?;
    let kind = parts
        .next()
        .ok_or_else(|| CheckpointError::GitFailed("missing kind in ls-tree".into()))?;
    let oid = parts
        .next()
        .ok_or_else(|| CheckpointError::GitFailed("missing oid in ls-tree".into()))?;
    if mode == "160000" {
        return Err(CheckpointError::SubmoduleUnsupported(rel.to_owned()));
    }
    if kind != "blob" || !matches!(mode, "100644" | "100755") {
        return Err(CheckpointError::SymlinkOrSpecialFile(rel.to_owned()));
    }
    let blob_oid = validate_hex_oid(oid)?;
    Ok((mode.to_owned(), blob_oid.to_owned()))
}

fn tree_entry_for_path(
    top: &Path,
    hooks_dir: &Path,
    tree_oid: &str,
    rel: &str,
    limits: &CheckpointLimits,
    deadline: Instant,
) -> Result<Option<TreeBlob>, CheckpointError> {
    let mut ls = hardened_git_cmd(top, hooks_dir, None)?;
    ls.args(["ls-tree", "-z", tree_oid, "--", rel]);
    let raw = run_git_checked(ls, None, deadline, MAX_META_STDOUT_BYTES)?;
    let Some(entry) = raw.split(|&b| b == 0).find(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let (mode, blob_oid) = parse_ls_tree_entry(entry, rel)?;

    let mut sz = hardened_git_cmd(top, hooks_dir, None)?;
    sz.args(["cat-file", "-s", &blob_oid]);
    let sz_raw = run_git_checked(sz, None, deadline, MAX_META_STDOUT_BYTES)?;
    let size: u64 = String::from_utf8_lossy(&sz_raw)
        .trim()
        .parse()
        .map_err(|_| CheckpointError::GitFailed("invalid blob size".into()))?;
    if size > limits.max_file_bytes {
        return Err(CheckpointError::FileTooLarge {
            path: rel.to_owned(),
            bytes: size,
            limit: limits.max_file_bytes,
        });
    }
    let mut read_cmd = hardened_git_cmd(top, hooks_dir, None)?;
    read_cmd.args(["cat-file", "blob", &blob_oid]);
    let bytes = run_git_checked(read_cmd, None, deadline, limits.max_file_bytes)?;
    Ok(Some(TreeBlob { mode, bytes }))
}

fn check_divergence(
    top: &Path,
    hooks_dir: &Path,
    paths: &[String],
    verified_expected: &str,
    limits: &CheckpointLimits,
    deadline: Instant,
) -> Result<(), CheckpointError> {
    for rel in paths {
        check_deadline(deadline)?;
        let expected =
            tree_entry_for_path(top, hooks_dir, verified_expected, rel, limits, deadline)?;
        let abs = top.join(rel);
        let opened = open_regular_nofollow(&abs, rel)?;
        match (expected, opened) {
            (Some(exp), Some(file)) => {
                let meta = file.metadata()?;
                if !workspace_mode_matches(&meta, &exp.mode) {
                    return Err(CheckpointError::WorkspaceDiverged);
                }
                let mut buf = Vec::new();
                file.take(limits.max_file_bytes.saturating_add(1))
                    .read_to_end(&mut buf)?;
                if buf != exp.bytes {
                    return Err(CheckpointError::WorkspaceDiverged);
                }
            }
            (None, None) => {}
            _ => return Err(CheckpointError::WorkspaceDiverged),
        }
    }
    Ok(())
}

/// Restores the bounded target paths (`restore_paths`, or `record.captured_paths`
/// when `None`) from `record.tree_oid`.
///
/// Concurrency policy: assumes a single active writer to the workspace during
/// restoration. Preflights provenance, submodule boundaries, budgets, target
/// blobs, destination safety and optional divergence (`expected_current_tree_oid`)
/// using no-follow opens before mutating disk, then writes atomically via
/// same-directory temporary files and re-verifies destinations immediately
/// before rename or removal.
pub fn restore_checkpoint(
    worktree_root: &Path,
    record: &CheckpointRecord,
    expected_current_tree_oid: Option<&str>,
    restore_paths: Option<&[PathBuf]>,
    limits: &CheckpointLimits,
) -> Result<Vec<String>, CheckpointError> {
    let deadline = Instant::now() + limits.command_timeout;
    let hooks_dir = empty_hooks_dir()?;
    // Only a rejected worktree at this stage is a pre-write provenance failure.
    // Later path errors must still leave the recovery journal pending.
    let info = match resolve_worktree_info(worktree_root, hooks_dir.path(), deadline) {
        Err(CheckpointError::InvalidPath(reason)) => {
            return Err(CheckpointError::ProvenanceMismatch(reason));
        }
        other => other?,
    };
    let excluded = [info.git_dir.as_path(), info.common_dir.as_path()];
    let verified_tree = verify_provenance(
        &info.top,
        &info.common_dir,
        hooks_dir.path(),
        record,
        deadline,
    )?;

    let raw_paths: Vec<PathBuf> = match restore_paths {
        Some(custom) => custom.to_vec(),
        None => record.captured_paths.iter().map(PathBuf::from).collect(),
    };
    if raw_paths.len() > limits.max_files {
        return Err(CheckpointError::BudgetExceeded {
            detail: format!(
                "{} restore paths exceeds max_files {}",
                raw_paths.len(),
                limits.max_files
            ),
        });
    }
    let mut safe_paths = Vec::with_capacity(raw_paths.len());
    for p in &raw_paths {
        safe_paths.push(validate_rel_path_excluding(&info.top, p, &excluded)?);
    }

    let verified_expected = match expected_current_tree_oid {
        Some(oid) => Some(verify_tree_oid(&info.top, hooks_dir.path(), oid, deadline)?),
        None => None,
    };

    // Enforce submodule boundary across index, HEAD, checkpoint tree and expected tree.
    let mut check_trees: Vec<&str> = vec![verified_tree.as_str()];
    if let Some(ref head) = info.head_oid {
        check_trees.push(head.as_str());
    }
    if let Some(ref exp) = verified_expected {
        check_trees.push(exp.as_str());
    }
    reject_submodules(
        &info.top,
        hooks_dir.path(),
        &check_trees,
        &safe_paths,
        deadline,
    )?;

    if let Some(ref expected_oid) = verified_expected {
        check_divergence(
            &info.top,
            hooks_dir.path(),
            &safe_paths,
            expected_oid,
            limits,
            deadline,
        )?;
    }

    // Preflight: fetch and budget-check ALL target blobs and destinations before mutating disk.
    let mut plan: Vec<(String, Option<TreeBlob>)> = Vec::with_capacity(safe_paths.len());
    let mut total_bytes: u64 = 0;
    for rel in &safe_paths {
        check_deadline(deadline)?;
        let abs = info.top.join(rel);
        let _ = require_regular_if_exists(&abs, rel)?;
        let blob = tree_entry_for_path(
            &info.top,
            hooks_dir.path(),
            &verified_tree,
            rel,
            limits,
            deadline,
        )?;
        if let Some(ref b) = blob {
            total_bytes = total_bytes.saturating_add(b.bytes.len() as u64);
            if total_bytes > limits.max_total_bytes {
                return Err(CheckpointError::BudgetExceeded {
                    detail: format!(
                        "{total_bytes} restore bytes exceeds max_total_bytes {}",
                        limits.max_total_bytes
                    ),
                });
            }
        }
        plan.push((rel.clone(), blob));
    }

    let mut restored = Vec::with_capacity(plan.len());
    for (rel, blob) in plan {
        check_deadline(deadline)?;
        validate_rel_path_excluding(&info.top, Path::new(&rel), &excluded)?;
        let abs = info.top.join(&rel);
        match blob {
            Some(b) => {
                let parent = ensure_parent_dirs_nofollow(&info.top, &rel, &excluded)?;
                let _ = require_regular_if_exists(&abs, &rel)?;
                write_staged_atomic(&parent, &abs, &rel, &b.bytes, |tmp| {
                    apply_file_mode(tmp, &abs, &b.mode)
                })?;
                restored.push(rel);
            }
            None => {
                if let Some(parent) = abs.parent().filter(|p| p.exists()) {
                    cleanup_staged_temp(parent, &rel)?;
                }
                remove_regular_if_exists(&abs, &rel)?;
                restored.push(rel);
            }
        }
    }
    Ok(restored)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BlobFingerprint {
    mode: String,
    sha256: [u8; 32],
}

fn workspace_file_matches_fingerprint(
    expected: Option<&BlobFingerprint>,
    opened: Option<&(bool, [u8; 32])>,
) -> bool {
    match (expected, opened) {
        (Some(exp), Some((is_exec, digest))) => {
            let mode_ok = cfg!(not(unix)) || ((exp.mode == "100755") == *is_exec);
            mode_ok && *digest == exp.sha256
        }
        (None, None) => true,
        _ => false,
    }
}

fn read_workspace_fingerprint(
    abs: &Path,
    rel: &str,
    max_file_bytes: u64,
) -> Result<Option<(bool, [u8; 32])>, CheckpointError> {
    match open_regular_nofollow(abs, rel)? {
        Some(file) => {
            let meta = file.metadata()?;
            let is_exec = workspace_mode_matches(&meta, "100755");
            let mut buf = Vec::new();
            file.take(max_file_bytes.saturating_add(1))
                .read_to_end(&mut buf)?;
            Ok(Some((is_exec, sha256_bytes(&buf))))
        }
        None => Ok(None),
    }
}

pub(super) fn verify_target_before_write(
    abs: &Path,
    rel: &str,
    target_fp: Option<&BlobFingerprint>,
    max_file_bytes: u64,
) -> Result<(), CheckpointError> {
    let current = read_workspace_fingerprint(abs, rel, max_file_bytes)?;
    if !workspace_file_matches_fingerprint(target_fp, current.as_ref()) {
        return Err(CheckpointError::WorkspaceDiverged);
    }
    Ok(())
}

/// Atomically rolls back an interrupted `Pending` revert to `backup` in a single unified
/// preflight-and-restore pass.
///
/// Preflights provenance and verifies every path in `paths` currently matches either `backup`
/// or `target`, failing closed with [`CheckpointError::WorkspaceDiverged`] if any path matches
/// neither. Only paths that differ from `backup` are rewritten, and each path is re-verified
/// immediately before replacement under the single-writer concurrency policy.
pub fn rollback_pending_checkpoint(
    worktree_root: &Path,
    backup: &CheckpointRecord,
    target: &CheckpointRecord,
    paths: &[PathBuf],
    limits: &CheckpointLimits,
) -> Result<Vec<String>, CheckpointError> {
    let deadline = Instant::now() + limits.command_timeout;
    let hooks_dir = empty_hooks_dir()?;
    let info = resolve_worktree_info(worktree_root, hooks_dir.path(), deadline)?;
    let excluded = [info.git_dir.as_path(), info.common_dir.as_path()];
    let backup_tree = verify_provenance(
        &info.top,
        &info.common_dir,
        hooks_dir.path(),
        backup,
        deadline,
    )?;
    let target_tree = verify_provenance(
        &info.top,
        &info.common_dir,
        hooks_dir.path(),
        target,
        deadline,
    )?;

    if paths.len() > limits.max_files {
        return Err(CheckpointError::BudgetExceeded {
            detail: format!(
                "{} rollback paths exceeds max_files {}",
                paths.len(),
                limits.max_files
            ),
        });
    }
    let mut seen = BTreeSet::new();
    let mut safe_paths = Vec::with_capacity(paths.len());
    for raw in paths {
        let rel = validate_rel_path_excluding(&info.top, raw, &excluded)?;
        if seen.insert(rel.clone()) {
            safe_paths.push(rel);
        }
    }

    let mut check_trees: Vec<&str> = vec![backup_tree.as_str(), target_tree.as_str()];
    if let Some(ref head) = info.head_oid {
        check_trees.push(head.as_str());
    }
    reject_submodules(
        &info.top,
        hooks_dir.path(),
        &check_trees,
        &safe_paths,
        deadline,
    )?;

    let mut plan: Vec<(String, Option<TreeBlob>, Option<BlobFingerprint>)> = Vec::new();
    let mut total_bytes: u64 = 0;
    for rel in safe_paths {
        check_deadline(deadline)?;
        let abs = info.top.join(&rel);
        if let Some(parent) = abs.parent().filter(|p| p.exists()) {
            cleanup_staged_temp(parent, &rel)?;
        }
        let current = read_workspace_fingerprint(&abs, &rel, limits.max_file_bytes)?;
        let b_backup = tree_entry_for_path(
            &info.top,
            hooks_dir.path(),
            &backup_tree,
            &rel,
            limits,
            deadline,
        )?;
        let b_target = tree_entry_for_path(
            &info.top,
            hooks_dir.path(),
            &target_tree,
            &rel,
            limits,
            deadline,
        )?;
        let backup_fp = b_backup.as_ref().map(|b| BlobFingerprint {
            mode: b.mode.clone(),
            sha256: sha256_bytes(&b.bytes),
        });
        let target_fp = b_target.map(|b| BlobFingerprint {
            mode: b.mode,
            sha256: sha256_bytes(&b.bytes),
        });
        let matches_backup =
            workspace_file_matches_fingerprint(backup_fp.as_ref(), current.as_ref());
        let matches_target =
            workspace_file_matches_fingerprint(target_fp.as_ref(), current.as_ref());
        if !matches_backup && !matches_target {
            return Err(CheckpointError::WorkspaceDiverged);
        }
        if !matches_backup {
            if let Some(ref b) = b_backup {
                total_bytes = total_bytes.saturating_add(b.bytes.len() as u64);
                if total_bytes > limits.max_total_bytes {
                    return Err(CheckpointError::BudgetExceeded {
                        detail: format!(
                            "{total_bytes} rollback bytes exceeds max_total_bytes {}",
                            limits.max_total_bytes
                        ),
                    });
                }
            }
            plan.push((rel, b_backup, target_fp));
        }
    }

    let mut restored = Vec::with_capacity(plan.len());
    for (rel, b_backup, target_fp) in plan {
        check_deadline(deadline)?;
        validate_rel_path_excluding(&info.top, Path::new(&rel), &excluded)?;
        let abs = info.top.join(&rel);
        verify_target_before_write(&abs, &rel, target_fp.as_ref(), limits.max_file_bytes)?;
        match b_backup {
            Some(b) => {
                let parent = ensure_parent_dirs_nofollow(&info.top, &rel, &excluded)?;
                let _ = require_regular_if_exists(&abs, &rel)?;
                write_staged_atomic(&parent, &abs, &rel, &b.bytes, |tmp| {
                    apply_file_mode(tmp, &abs, &b.mode)
                })?;
                restored.push(rel);
            }
            None => {
                remove_regular_if_exists(&abs, &rel)?;
                restored.push(rel);
            }
        }
    }
    Ok(restored)
}

pub(super) fn remove_regular_if_exists(abs: &Path, rel: &str) -> Result<(), CheckpointError> {
    if require_regular_if_exists(abs, rel)? {
        std::fs::remove_file(abs)?;
        abs.parent().map_or(Ok(()), sync_dir_durable)?;
    }
    Ok(())
}
