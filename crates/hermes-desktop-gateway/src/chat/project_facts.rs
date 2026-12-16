//! Bounded machine/project facts (`machine.facts`) and confined workspace tree
//! & git-repo discovery (`projects.tree`) RPC handlers.

use std::collections::{BTreeMap, VecDeque};
use std::fs::Metadata;
use std::path::{Component, Path, PathBuf};

use serde_json::{json, Map, Value};

use super::{ready, registered_method_names, Handler, Request, RpcError, INVALID_PARAMS};

const MAX_ROOT_LEN: usize = 4096;
const MAX_SUBPATH_LEN: usize = 1024;
const DEFAULT_MAX_DEPTH: usize = 3;
const MAX_ALLOWED_DEPTH: usize = 6;
const DEFAULT_MAX_ENTRIES: usize = 200;
const MAX_ALLOWED_ENTRIES: usize = 500;

/// Methods served by this area.
pub(super) const METHODS: &[(&str, Handler)] = &[
    ("machine.facts", |r| ready(machine_facts(&r))),
    ("projects.tree", |r| ready(projects_tree(&r))),
];

fn invalid(msg: impl Into<String>) -> RpcError {
    (INVALID_PARAMS, msg.into())
}

fn machine_facts(req: &Request) -> Result<Value, RpcError> {
    let methods = registered_method_names(req.conn.canonical);
    let mut capabilities: BTreeMap<&'static str, Vec<&'static str>> = BTreeMap::new();
    for method in &methods {
        let group = method.split('.').next().unwrap_or(method);
        capabilities.entry(group).or_default().push(method);
    }
    let logical_cpus = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    Ok(json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "family": std::env::consts::FAMILY,
        "logical_cpus": logical_cpus,
        "gateway_version": hermes_core::version::PACKAGE_VERSION,
        "gateway_version_label": hermes_core::version::version_label(),
        "gateway_git_sha": hermes_core::version::build_git_sha(),
        "total_methods": methods.len(),
        "capabilities": capabilities,
    }))
}

fn parse_bounded_usize(
    params: &Map<String, Value>,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, RpcError> {
    let Some(val) = params.get(key) else {
        return Ok(default);
    };
    if val.is_null() {
        return Ok(default);
    }
    let Some(raw) = val.as_u64() else {
        return Err(invalid(format!("{key} must be a non-negative integer")));
    };
    if raw < min as u64 || raw > max as u64 {
        return Err(invalid(format!("{key} must be within {min}..={max}")));
    }
    Ok(raw as usize)
}

pub(super) fn validate_path_input(
    trimmed: &str,
    max_len: usize,
    msg: &'static str,
) -> Result<(), RpcError> {
    if trimmed.is_empty() || trimmed.len() > max_len || trimmed.contains('\0') {
        return Err(invalid(msg));
    }
    Ok(())
}

fn resolve_root(
    default_workspace: Option<&Path>,
    params: &Map<String, Value>,
) -> Result<PathBuf, RpcError> {
    let raw_path = match params.get("root") {
        None | Some(Value::Null) => default_workspace
            .map(Path::to_path_buf)
            .ok_or_else(|| invalid("root must be a non-empty directory path"))?,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            validate_path_input(trimmed, MAX_ROOT_LEN, "root must be a valid non-empty path")?;
            PathBuf::from(trimmed)
        }
        Some(_) => return Err(invalid("root must be a string")),
    };
    let canon = std::fs::canonicalize(&raw_path)
        .map_err(|_| invalid("root directory does not exist or cannot be resolved"))?;
    if !canon.is_dir() {
        return Err(invalid("root must be a directory"));
    }
    Ok(canon)
}

fn resolve_subpath(
    canon_root: &Path,
    params: &Map<String, Value>,
) -> Result<(PathBuf, String), RpcError> {
    let Some(val) = params.get("subpath") else {
        return Ok((canon_root.to_path_buf(), String::new()));
    };
    if val.is_null() {
        return Ok((canon_root.to_path_buf(), String::new()));
    }
    let Some(raw) = val.as_str() else {
        return Err(invalid("subpath must be a string"));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok((canon_root.to_path_buf(), String::new()));
    }
    validate_path_input(
        trimmed,
        MAX_SUBPATH_LEN,
        "subpath is too long or contains NUL",
    )?;
    let rel = Path::new(trimmed);
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => parts.push(seg.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(invalid("subpath must be relative and cannot escape root"));
            }
        }
    }
    let canon_target = std::fs::canonicalize(canon_root.join(rel))
        .map_err(|_| invalid("subpath does not exist or cannot be resolved"))?;
    if !canon_target.starts_with(canon_root) {
        return Err(invalid("subpath escapes root"));
    }
    if !canon_target.is_dir() {
        return Err(invalid("subpath must be a directory"));
    }
    Ok((canon_target, parts.join("/")))
}

fn has_git_marker(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir.join(".git")).is_ok()
}

fn symlink_within_root(path: &Path, canon_root: &Path) -> bool {
    std::fs::canonicalize(path).is_ok_and(|target| target.starts_with(canon_root))
}

struct WalkState {
    entries: Vec<Value>,
    git_repos: Vec<String>,
    skipped_symlinks: usize,
    truncated: bool,
    queue: VecDeque<(PathBuf, String, usize)>,
}

struct WalkItem {
    name: String,
    path: PathBuf,
    meta: Metadata,
}

fn read_sorted_children(dir: &Path) -> Vec<WalkItem> {
    let mut children: Vec<WalkItem> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).ok()?;
            Some(WalkItem {
                name: entry.file_name().to_string_lossy().into_owned(),
                path,
                meta,
            })
        })
        .collect();
    children.sort_by(|a, b| a.name.cmp(&b.name));
    children
}

struct WalkLimits<'a> {
    canon_root: &'a Path,
    max_depth: usize,
    max_entries: usize,
}

fn record_entry(
    state: &mut WalkState,
    limits: &WalkLimits<'_>,
    item: WalkItem,
    rel_dir: &str,
    depth: usize,
) -> bool {
    let ft = item.meta.file_type();
    if ft.is_symlink() && !symlink_within_root(&item.path, limits.canon_root) {
        state.skipped_symlinks += 1;
        return false;
    }
    if state.entries.len() >= limits.max_entries {
        state.truncated = true;
        return true;
    }
    let rel_path = if rel_dir.is_empty() {
        item.name.clone()
    } else {
        format!("{rel_dir}/{}", item.name)
    };
    let next_depth = depth + 1;
    if ft.is_symlink() {
        state.entries.push(json!({
            "path": rel_path,
            "name": item.name,
            "kind": "symlink",
            "depth": next_depth,
        }));
    } else if ft.is_dir() {
        let is_git_repo = has_git_marker(&item.path);
        if is_git_repo {
            state.git_repos.push(rel_path.clone());
        }
        state.entries.push(json!({
            "path": rel_path,
            "name": item.name,
            "kind": "dir",
            "depth": next_depth,
            "is_git_repo": is_git_repo,
        }));
        if next_depth < limits.max_depth {
            state.queue.push_back((item.path, rel_path, next_depth));
        }
    } else {
        state.entries.push(json!({
            "path": rel_path,
            "name": item.name,
            "kind": "file",
            "depth": next_depth,
            "size_bytes": item.meta.len(),
        }));
    }
    false
}

fn walk_tree(limits: &WalkLimits<'_>, start_dir: &Path) -> WalkState {
    let mut state = WalkState {
        entries: Vec::new(),
        git_repos: Vec::new(),
        skipped_symlinks: 0,
        truncated: false,
        queue: VecDeque::new(),
    };
    if has_git_marker(start_dir) {
        state.git_repos.push(".".to_string());
    }
    if limits.max_depth == 0 {
        return state;
    }
    state
        .queue
        .push_back((start_dir.to_path_buf(), String::new(), 0usize));

    while let Some((dir, rel_dir, depth)) = state.queue.pop_front() {
        for item in read_sorted_children(&dir) {
            if item.name == ".git" {
                continue;
            }
            if record_entry(&mut state, limits, item, &rel_dir, depth) {
                return state;
            }
        }
    }
    state
}

fn projects_tree(req: &Request) -> Result<Value, RpcError> {
    let max_depth = parse_bounded_usize(
        &req.params,
        "max_depth",
        DEFAULT_MAX_DEPTH,
        0,
        MAX_ALLOWED_DEPTH,
    )?;
    let max_entries = parse_bounded_usize(
        &req.params,
        "max_entries",
        DEFAULT_MAX_ENTRIES,
        1,
        MAX_ALLOWED_ENTRIES,
    )?;
    let canon_root = resolve_root(req.chat.workspace_dir.as_deref(), &req.params)?;
    let (start_dir, subpath) = resolve_subpath(&canon_root, &req.params)?;
    let limits = WalkLimits {
        canon_root: &canon_root,
        max_depth,
        max_entries,
    };
    let walk = walk_tree(&limits, &start_dir);
    Ok(json!({
        "root": canon_root.display().to_string(),
        "subpath": subpath,
        "max_depth": max_depth,
        "max_entries": max_entries,
        "entry_count": walk.entries.len(),
        "truncated": walk.truncated,
        "skipped_symlinks": walk.skipped_symlinks,
        "git_repos": walk.git_repos,
        "entries": walk.entries,
    }))
}
