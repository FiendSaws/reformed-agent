//! File tools: read, write, patch, and search

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_core::{tool_schema, JsonSchema, TerminalBackend, ToolError, ToolHandler, ToolSchema};

use std::collections::BinaryHeap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::credential_guard::CredentialGuard;
pub(crate) use hermes_core::file_edit::file_edit_lock;

const DEFAULT_READ_OFFSET: i64 = 1;
const DEFAULT_READ_LIMIT: i64 = 500;
const DEFAULT_SEARCH_OFFSET: i64 = 0;
const DEFAULT_SEARCH_LIMIT: i64 = 50;
pub const DEFAULT_MAX_READ_CHARS: usize = 200_000;
pub const READ_DEDUP_STATUS_MESSAGE: &str =
    "File unchanged since last read; content omitted. Use offset/limit or edit only from known content.";

fn parse_int_param(raw: Option<&Value>, default: i64) -> i64 {
    let Some(v) = raw else {
        return default;
    };
    if let Some(i) = v.as_i64() {
        return i;
    }
    if let Some(u) = v.as_u64() {
        return i64::try_from(u).unwrap_or(i64::MAX);
    }
    if let Some(s) = v.as_str() {
        return s.trim().parse::<i64>().unwrap_or(default);
    }
    default
}

fn normalize_read_pagination(
    offset_raw: Option<&Value>,
    limit_raw: Option<&Value>,
) -> (Option<u64>, Option<u64>) {
    normalize_read_pagination_with_max_lines(offset_raw, limit_raw, configured_max_read_limit(None))
}

fn configured_hashline_edit_enabled(home_dir: Option<&str>) -> bool {
    let home = home_dir
        .map(PathBuf::from)
        .unwrap_or_else(hermes_config::paths::hermes_home);
    load_tool_output_config_without_env_side_effects(&home)
        .tools_config
        .hashline_edit
}

fn configured_max_read_limit(home_dir: Option<&str>) -> i64 {
    let home = home_dir
        .map(PathBuf::from)
        .unwrap_or_else(hermes_config::paths::hermes_home);
    let config = load_tool_output_config_without_env_side_effects(&home);
    i64::try_from(config.tool_output.max_lines)
        .unwrap_or(i64::MAX)
        .max(1)
}

fn load_tool_output_config_without_env_side_effects(home: &Path) -> hermes_config::GatewayConfig {
    let mut config = hermes_config::GatewayConfig::default();
    let gateway_json_path = home.join("gateway.json");
    if gateway_json_path.exists() {
        if let Ok(json_config) = hermes_config::loader::load_from_json(&gateway_json_path) {
            config = json_config;
        }
    }

    for config_path in [home.join("config.yaml"), home.join("cli-config.yaml")] {
        if !config_path.exists() {
            continue;
        }
        if let Ok(yaml_config) = hermes_config::load_user_config_file(&config_path) {
            config = hermes_config::merge_configs(&yaml_config, &config);
        }
    }

    config
}

fn normalize_read_pagination_with_max_lines(
    offset_raw: Option<&Value>,
    limit_raw: Option<&Value>,
    max_lines: i64,
) -> (Option<u64>, Option<u64>) {
    let offset = offset_raw.map(|_| {
        let normalized = parse_int_param(offset_raw, DEFAULT_READ_OFFSET).max(1);
        // Tool schema is 1-indexed while backend slicing is 0-indexed.
        normalized.saturating_sub(1) as u64
    });
    let max_lines = max_lines.max(1);
    let limit = limit_raw
        .map(|_| parse_int_param(limit_raw, DEFAULT_READ_LIMIT).clamp(1, max_lines) as u64);
    (offset, limit)
}

fn normalize_search_pagination(
    offset_raw: Option<&Value>,
    limit_raw: Option<&Value>,
) -> (Option<usize>, Option<usize>) {
    let offset =
        offset_raw.map(|_| parse_int_param(offset_raw, DEFAULT_SEARCH_OFFSET).max(0) as usize);
    let limit = limit_raw.map(|_| parse_int_param(limit_raw, DEFAULT_SEARCH_LIMIT).max(1) as usize);
    (offset, limit)
}

pub fn is_blocked_device_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    matches!(
        raw.as_ref(),
        "/dev/zero"
            | "/dev/random"
            | "/dev/urandom"
            | "/dev/stdin"
            | "/dev/stdout"
            | "/dev/stderr"
            | "/dev/tty"
            | "/dev/console"
            | "/dev/fd/0"
            | "/dev/fd/1"
            | "/dev/fd/2"
    ) || matches!(
        raw.as_ref(),
        "/proc/self/fd/0" | "/proc/self/fd/1" | "/proc/self/fd/2"
    ) || RegexLikeProcFd::matches(&raw)
}

struct RegexLikeProcFd;

impl RegexLikeProcFd {
    fn matches(raw: &str) -> bool {
        let Some(rest) = raw.strip_prefix("/proc/") else {
            return false;
        };
        let Some((pid, fd)) = rest.split_once("/fd/") else {
            return false;
        };
        !pid.is_empty() && pid.chars().all(|c| c.is_ascii_digit()) && matches!(fd, "0" | "1" | "2")
    }
}

fn expand_user_path(path: &str) -> Option<PathBuf> {
    if path == "~" {
        return Some(hermes_config::paths::user_home_dir());
    }
    path.strip_prefix("~/").map(|rest| {
        let rest = rest.trim_start_matches('/');
        let home = hermes_config::paths::user_home_dir();
        if rest.is_empty() {
            home
        } else {
            home.join(rest)
        }
    })
}

/// Resolve file-tool paths the same way the Python tool facade did:
/// user expansion first, absolute paths unchanged, then live terminal cwd,
/// then `TERMINAL_CWD`, then process cwd for relative paths.
pub fn resolve_tool_path(
    input: &str,
    terminal_cwd: Option<&Path>,
    live_cwd: Option<&Path>,
) -> PathBuf {
    let expanded = expand_user_path(input).unwrap_or_else(|| PathBuf::from(input));
    if expanded.is_absolute() {
        return hermes_config::file_safety::normalize_path_lexical(&expanded);
    }

    let base = live_cwd
        .or(terminal_cwd)
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    hermes_config::file_safety::normalize_path_lexical(&base.join(expanded))
}

pub fn content_looks_like_internal_read_status(content: &str) -> bool {
    if !content.contains(READ_DEDUP_STATUS_MESSAGE) {
        return false;
    }
    content.chars().count() <= READ_DEDUP_STATUS_MESSAGE.chars().count() + 128
}

/// Past this many entries a listing points to a glob search instead.
const DIR_LISTING_MAX_ENTRIES: usize = 500;
/// Raw directory scan cap before aborting to prevent unbounded `read_dir` work.
const DIR_LISTING_MAX_SCAN_ENTRIES: usize = 4_096;
/// Aggregate symlink hop/probe budgets shared across every symlink in one listing.
const DIR_LISTING_MAX_HOPS: usize = 256;
const DIR_LISTING_MAX_PROBES: usize = 2_048;

fn escape_listing_text(text: &str) -> String {
    if text.chars().any(char::is_control) {
        // Control characters in a header or entry name must not split one row across lines.
        format!("{text:?}")
    } else {
        text.to_owned()
    }
}

fn listing_truncation_notice(shown: usize, total: usize) -> String {
    format!(
        "\nShowing {shown} of {total} entries. Use search_files with target='files' and a glob to narrow it."
    )
}

fn is_listing_entry_protected(
    entry: &std::fs::DirEntry,
    canonical_dir: &Path,
    file_type: std::fs::FileType,
    guard: &CredentialGuard,
    safety: &hermes_config::file_safety::ReadSafetyGuard,
    budget: &mut hermes_config::file_safety::ReadChainBudget,
) -> Result<bool, ToolError> {
    let entry_path = entry.path();
    if !file_type.is_symlink() {
        let resolved_entry = canonical_dir.join(entry.file_name());
        return Ok(guard.is_protected_file(&entry_path)
            || guard.is_protected_file(&resolved_entry)
            || safety.is_resolved_entry_blocked(&entry_path, file_type.is_dir())
            || safety.is_resolved_entry_blocked(&resolved_entry, file_type.is_dir()));
    }
    let (block_error, chain, shared_exhausted) =
        safety.check_read_chain_with_budget(&entry_path, budget);
    if shared_exhausted {
        return Err(ToolError::ExecutionFailed(
            block_error.expect("limit exhaustion produces a block error"),
        ));
    }
    Ok(block_error.is_some() || chain.iter().any(|hop| guard.is_protected_file(hop)))
}

fn format_listing_row(meta: &std::fs::Metadata, mut name: String, path: &Path) -> String {
    if meta.is_dir() {
        name.push('/');
    } else if meta.is_symlink() {
        let target = std::fs::read_link(path);
        let target = target.map_or_else(|_| "?".into(), |t| t.display().to_string());
        name = format!("{name} -> {target}");
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| jiff::Timestamp::try_from(t).ok())
        .map(|t| {
            t.to_zoned(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default();
    format!(
        "{:>10}  {mtime}  {}",
        meta.len(),
        escape_listing_text(&name)
    )
}

type ListingRank = (bool, String, std::ffi::OsString);

fn collect_listing_entries(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    canonical_dir: &Path,
    guard: &CredentialGuard,
    safety: &hermes_config::file_safety::ReadSafetyGuard,
    max_scan: usize,
    budget: &mut hermes_config::file_safety::ReadChainBudget,
) -> Result<(BinaryHeap<ListingRank>, usize, usize), ToolError> {
    let mut first: BinaryHeap<ListingRank> = BinaryHeap::with_capacity(DIR_LISTING_MAX_ENTRIES);
    let (mut total, mut dirs) = (0, 0);
    for (idx, entry_res) in entries.enumerate() {
        if idx >= max_scan {
            return Err(ToolError::ExecutionFailed(format!(
                "Directory listing aborted: exceeded scan limit of {max_scan} entries; \
                 use search_files with target='files' and a glob to narrow it."
            )));
        }
        if let Some((entry, file_type)) = entry_res
            .ok()
            .and_then(|e| e.file_type().ok().map(|ft| (e, ft)))
        {
            if is_listing_entry_protected(&entry, canonical_dir, file_type, guard, safety, budget)?
            {
                continue;
            }
            let is_dir = file_type.is_dir();
            let file_name = entry.file_name();
            let rank = (!is_dir, file_name.to_string_lossy().into_owned(), file_name);
            total += 1;
            dirs += usize::from(is_dir);
            if first.len() < DIR_LISTING_MAX_ENTRIES {
                first.push(rank);
            } else if let Some(mut last) = first.peek_mut().filter(|last| rank < **last) {
                *last = rank;
            }
        }
    }
    Ok((first, total, dirs))
}

fn format_listing_body(
    listing: &mut String,
    stated: impl Iterator<Item = (std::fs::Metadata, String, PathBuf)>,
    total: usize,
) {
    let mut shown = 0;
    for (meta, name, path) in stated {
        let row = format_listing_row(&meta, name, &path);
        let next_shown = shown + 1;
        let notice_len = if next_shown < total {
            listing_truncation_notice(next_shown, total).len()
        } else {
            0
        };
        if listing.len() + 1 + row.len() + notice_len > DEFAULT_MAX_READ_CHARS {
            break;
        }
        listing.push('\n');
        listing.push_str(&row);
        shown = next_shown;
    }
    if shown < total {
        listing.push_str(&listing_truncation_notice(shown, total));
    }
}

/// `ls -la` for `path` when it is a directory on a local terminal (upstream
/// `directory_listing`): directories first, then by name, capped at
/// [`DIR_LISTING_MAX_ENTRIES`] and at the read budget in whole rows.
#[cfg(test)]
fn local_directory_listing(path: &str) -> Result<Option<String>, ToolError> {
    local_directory_listing_with(path, |p| std::fs::canonicalize(p))
}

fn local_directory_listing_for_guards(
    path: &str,
    guard: &CredentialGuard,
    safety: &hermes_config::file_safety::ReadSafetyGuard,
) -> Result<Option<String>, ToolError> {
    local_directory_listing_with_guards(path, guard, safety, |p| std::fs::canonicalize(p))
}

#[cfg(test)]
fn local_directory_listing_with(
    path: &str,
    canonicalize: impl FnOnce(&Path) -> std::io::Result<PathBuf>,
) -> Result<Option<String>, ToolError> {
    let guard = CredentialGuard::new();
    let safety = hermes_config::file_safety::ReadSafetyGuard::new();
    local_directory_listing_with_guards(path, &guard, &safety, canonicalize)
}

fn format_collected_listing(
    dir: &Path,
    canonical_dir: &Path,
    first: BinaryHeap<ListingRank>,
    total: usize,
    dirs: usize,
) -> String {
    let mut listing = format!(
        "{}: {total} entries ({dirs} dirs, {} other). size  mtime  name",
        escape_listing_text(&dir.display().to_string()),
        total - dirs
    );
    let stated = first
        .into_sorted_vec()
        .into_iter()
        .filter_map(|(_, name, file_name)| {
            let path = canonical_dir.join(file_name);
            Some((std::fs::symlink_metadata(&path).ok()?, name, path))
        });
    format_listing_body(&mut listing, stated, total);
    listing
}

fn local_directory_listing_with_guards(
    path: &str,
    guard: &CredentialGuard,
    safety: &hermes_config::file_safety::ReadSafetyGuard,
    canonicalize: impl FnOnce(&Path) -> std::io::Result<PathBuf>,
) -> Result<Option<String>, ToolError> {
    let local = crate::credential_guard::local_write_path(Path::new(path)).ok_or_else(|| {
        ToolError::ExecutionFailed(format!(
            "Access denied: '{path}' cannot be verified across home directories"
        ))
    })?;
    let dir = hermes_config::file_safety::canonical_local_io_path(&local);
    check_read_target_chain(&dir, guard, safety, path)?;
    let Ok(canonical_dir) = canonicalize(&dir) else {
        return Ok(None);
    };
    if guard.is_protected_file(&canonical_dir)
        || safety.is_resolved_entry_blocked(&canonical_dir, true)
    {
        return Err(ToolError::ExecutionFailed(format!(
            "Access denied: '{}' resolves to a protected directory",
            dir.display()
        )));
    }
    let Ok(entries) = std::fs::read_dir(&canonical_dir) else {
        return Ok(None);
    };
    let mut budget = hermes_config::file_safety::ReadChainBudget::new(
        DIR_LISTING_MAX_HOPS,
        DIR_LISTING_MAX_PROBES,
    );
    let (first, total, dirs) = collect_listing_entries(
        entries,
        &canonical_dir,
        guard,
        safety,
        DIR_LISTING_MAX_SCAN_ENTRIES,
        &mut budget,
    )?;
    Ok(Some(format_collected_listing(
        &dir,
        &canonical_dir,
        first,
        total,
        dirs,
    )))
}

/// The window of at most `page` lines starting `n` lines from the end.
/// `reader` is read twice, rewound between the passes: the first counts lines,
/// the second keeps the window, which stops once it passes `max_chars`
/// characters. Only the window is held, but a line in it is read whole before
/// `max_chars` is tested. Line ends are those of [`str::lines`], and only the
/// window must be UTF-8. A file truncated in place between the passes gives a
/// shorter window, not an error.
fn tail_window<R: std::io::BufRead + std::io::Seek>(
    mut reader: R,
    n: u64,
    page: u64,
    max_chars: Option<usize>,
) -> std::io::Result<Vec<String>> {
    let mut total = 0u64;
    while reader.skip_until(b'\n')? > 0 {
        total += 1;
    }
    reader.rewind()?;
    for _ in 0..total.saturating_sub(n) {
        if reader.skip_until(b'\n')? == 0 {
            break;
        }
    }
    let (mut lines, mut chars, mut line) = (Vec::new(), 0, Vec::new());
    while (lines.len() as u64) < page && reader.read_until(b'\n', &mut line)? > 0 {
        if line.pop_if(|b| *b == b'\n').is_some() {
            line.pop_if(|b| *b == b'\r');
        }
        let text = String::from_utf8(std::mem::take(&mut line))
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        chars += text.chars().count();
        lines.push(text);
        if max_chars.is_some_and(|max| chars > max) {
            break;
        }
    }
    Ok(lines)
}

fn check_target_no_fs(
    target: &Path,
    guard: &CredentialGuard,
    device_label: &str,
) -> Result<(), ToolError> {
    if is_blocked_device_path(target) {
        return Err(ToolError::ExecutionFailed(format!(
            "Refusing to read device file '{device_label}'"
        )));
    }
    guard.check_read_access(target)
}

fn check_read_target_chain(
    target: &Path,
    guard: &CredentialGuard,
    safety: &hermes_config::file_safety::ReadSafetyGuard,
    device_label: &str,
) -> Result<(), ToolError> {
    check_target_no_fs(target, guard, device_label)?;
    let (block_error, chain) = safety.check_read_chain(target);
    if let Some(error) = block_error {
        return Err(ToolError::ExecutionFailed(error));
    }
    for hop in &chain {
        check_target_no_fs(hop, guard, device_label)?;
    }
    Ok(())
}

#[cfg(test)]
fn check_read_path_access(path: &str, is_local: bool) -> Result<String, ToolError> {
    check_read_path_access_for(path, is_local, cfg!(windows))
}

fn resolve_local_read_path(
    raw: &Path,
    path: &str,
    windows: bool,
    guard: &CredentialGuard,
    safety: &hermes_config::file_safety::ReadSafetyGuard,
) -> Result<String, ToolError> {
    let mapped = hermes_config::file_safety::canonical_local_io_path_for(raw, windows);
    if mapped != raw {
        check_read_target_chain(&mapped, guard, safety, path)?;
    }
    let resolved = if windows
        && matches!(
            mapped.to_string_lossy().as_bytes(),
            [l, b':', b'\\' | b'/', ..] if l.is_ascii_alphabetic()
        ) {
        mapped.clone()
    } else {
        crate::credential_guard::local_write_path(&mapped).ok_or_else(|| {
            ToolError::ExecutionFailed(format!(
                "Access denied: '{path}' cannot be verified across home directories"
            ))
        })?
    };
    let resolved_io = hermes_config::file_safety::canonical_local_io_path_for(&resolved, windows);
    if resolved != mapped {
        check_read_target_chain(&resolved, guard, safety, path)?;
    }
    if resolved_io != resolved && resolved_io != mapped {
        check_read_target_chain(&resolved_io, guard, safety, path)?;
    }
    Ok(resolved_io.to_string_lossy().into_owned())
}

#[cfg(test)]
fn check_read_path_access_for(
    path: &str,
    is_local: bool,
    windows: bool,
) -> Result<String, ToolError> {
    let guard = CredentialGuard::new();
    let safety = hermes_config::file_safety::ReadSafetyGuard::new();
    check_read_path_access_with(path, is_local, windows, &guard, &safety)
}

pub(crate) fn check_read_path_access_with(
    path: &str,
    is_local: bool,
    windows: bool,
    guard: &CredentialGuard,
    safety: &hermes_config::file_safety::ReadSafetyGuard,
) -> Result<String, ToolError> {
    let raw = Path::new(path);
    check_read_target_chain(raw, guard, safety, path)?;
    if is_local {
        return resolve_local_read_path(raw, path, windows, guard, safety);
    }
    if let Some(expanded) = expand_user_path(path) {
        check_read_target_chain(&expanded, guard, safety, path)?;
    }
    Ok(path.to_owned())
}

#[derive(Clone, Copy)]
struct TailSpec {
    n: u64,
    page: u64,
    max_chars: Option<usize>,
}

/// The tail a negative `offset` asks for: the last N lines, which `limit`
/// still bounds per page.
fn tail_spec(params: &Value, limit: Option<u64>, unbounded: bool) -> Option<TailSpec> {
    let n = Some(parse_int_param(params.get("offset"), DEFAULT_READ_OFFSET))
        .filter(|n| *n < 0)
        .map(i64::unsigned_abs)?;
    Some(TailSpec {
        n,
        page: n.min(limit.unwrap_or(u64::MAX)),
        max_chars: unbounded.then_some(DEFAULT_MAX_READ_CHARS),
    })
}

/// The part of extracted document `text` that a tail, or `offset` and `limit`,
/// asks for.
fn document_window(
    text: &str,
    tail: Option<TailSpec>,
    offset: Option<u64>,
    limit: Option<u64>,
) -> String {
    if let Some(spec) = tail {
        // Extracted text is valid UTF-8 in memory, so its window cannot fail.
        let window = std::io::Cursor::new(text.as_bytes());
        return tail_window(window, spec.n, spec.page, spec.max_chars)
            .unwrap_or_default()
            .join("\n");
    }
    let skip = usize::try_from(offset.unwrap_or(0)).unwrap_or(usize::MAX);
    let take = limit.map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX));
    text.lines()
        .skip(skip)
        .take(take)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Credits a read of `content` to the file at `path`, if it is tracked.
async fn note_read_credit(
    params: &Value,
    path: &str,
    offset: Option<u64>,
    limit: Option<u64>,
    content: &str,
) {
    if let Some(file) = crate::file_state::tracked_file(path).await {
        crate::file_state::note_read(params, &file, offset, limit, content).await;
    }
}

/// The text of a local document `read_file` extracts (PDF, Office,
/// OpenDocument, EPUB or notebook) at `effective_path`, the path the read
/// guards passed. `None` leaves the read to the ordinary path: not local, not
/// a document, not a regular file, or a notebook that is not valid JSON.
async fn read_local_document(
    is_local: bool,
    effective_path: &str,
    raw_path: &str,
) -> Result<Option<String>, ToolError> {
    let Some(kind) = super::doc_extract::document_kind(effective_path).filter(|_| is_local) else {
        return Ok(None);
    };
    let (file, shown) = (PathBuf::from(effective_path), raw_path.to_owned());
    let extracted =
        tokio::task::spawn_blocking(move || super::doc_extract::extract_file(&file, kind, &shown))
            .await
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
    match extracted {
        Ok(text) => Ok(text),
        Err(_) if kind == super::doc_extract::Kind::Notebook => Ok(None),
        Err(e) => Err(ToolError::ExecutionFailed(format!(
            "Cannot read '{raw_path}': document extraction failed: {e}. Use terminal utilities to inspect or convert the file."
        ))),
    }
}

// ---------------------------------------------------------------------------
// ReadFileHandler
// ---------------------------------------------------------------------------

trait LocalDirLister:
    FnOnce(
        &str,
        &CredentialGuard,
        &hermes_config::file_safety::ReadSafetyGuard,
    ) -> Result<Option<String>, ToolError>
    + Send
    + 'static
{
}

impl<F> LocalDirLister for F where
    F: FnOnce(
            &str,
            &CredentialGuard,
            &hermes_config::file_safety::ReadSafetyGuard,
        ) -> Result<Option<String>, ToolError>
        + Send
        + 'static
{
}

/// Tool for reading file contents via the terminal backend.
pub struct ReadFileHandler {
    backend: Arc<dyn TerminalBackend>,
}

impl ReadFileHandler {
    pub fn new(backend: Arc<dyn TerminalBackend>) -> Self {
        Self { backend }
    }

    async fn read_tail_content(
        &self,
        effective_path: &str,
        raw_path: &str,
        is_local: bool,
        spec: TailSpec,
    ) -> Result<String, ToolError> {
        let local = is_local
            .then(|| crate::credential_guard::local_write_path(Path::new(effective_path)))
            .flatten();
        let window = if let Some(file) = local {
            // Read a local file from disk in blocks, off the async workers.
            tokio::task::spawn_blocking(move || {
                let reader = std::io::BufReader::new(std::fs::File::open(&file)?);
                tail_window(reader, spec.n, spec.page, spec.max_chars)
            })
            .await
            .map_err(std::io::Error::other)
            .and_then(|window| window)
        } else {
            // Other backends can only return the whole file.
            let whole = self
                .backend
                .read_file(effective_path, None, None)
                .await
                .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
            tail_window(
                std::io::Cursor::new(whole),
                spec.n,
                spec.page,
                spec.max_chars,
            )
        };
        let lines = window.map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to read file '{raw_path}': {e}"))
        })?;
        Ok(lines.join("\n"))
    }
    async fn run_read_preflight(
        path: &str,
        is_local: bool,
        lister: impl LocalDirLister,
    ) -> Result<(String, Option<String>), ToolError> {
        let raw_path = path.to_owned();
        tokio::task::spawn_blocking(move || {
            let guard = CredentialGuard::new();
            let safety = hermes_config::file_safety::ReadSafetyGuard::new();
            let effective_path =
                check_read_path_access_with(&raw_path, is_local, cfg!(windows), &guard, &safety)?;
            let listing = if is_local {
                lister(&effective_path, &guard, &safety)?
            } else {
                None
            };
            Ok((effective_path, listing))
        })
        .await
        .unwrap_or_else(|e| Err(ToolError::ExecutionFailed(e.to_string())))
    }

    #[cfg(test)]
    pub(crate) async fn execute_hashline_preflight_read(
        path: &str,
        is_hashline_local: bool,
        enabled: bool,
    ) -> Result<String, ToolError> {
        Self::execute_hashline_preflight_read_with(
            path,
            is_hashline_local,
            enabled,
            local_directory_listing_for_guards,
        )
        .await
    }

    async fn execute_hashline_preflight_read_with(
        path: &str,
        is_hashline_local: bool,
        enabled: bool,
        lister: impl LocalDirLister,
    ) -> Result<String, ToolError> {
        crate::hashline::require_hashline_enabled_and_local(is_hashline_local, enabled)?;
        let (effective_path, listing) =
            Self::run_read_preflight(path, is_hashline_local, lister).await?;
        if listing.is_some() {
            return Err(ToolError::InvalidParams(format!(
                "hashline addressing requires a regular file, not a directory: '{path}'"
            )));
        }
        crate::hashline::execute_hashline_read(
            &effective_path,
            path,
            is_hashline_local,
            enabled,
            DEFAULT_MAX_READ_CHARS,
        )
        .await
    }

    async fn execute_with(
        &self,
        params: Value,
        lister: impl LocalDirLister,
    ) -> Result<String, ToolError> {
        let addressing = crate::hashline::parse_addressing_mode(&params)?;
        let path = params
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'path' parameter".into()))?;
        let is_local = crate::terminal_requirements::non_local_terminal_backend().is_none();
        if addressing == crate::hashline::AddressingMode::Hashline {
            let is_hashline_local = self.backend.is_local_backend() && is_local;
            let enabled = configured_hashline_edit_enabled(None);
            return Self::execute_hashline_preflight_read_with(
                path,
                is_hashline_local,
                enabled,
                lister,
            )
            .await;
        }
        let (effective_path, listing) = Self::run_read_preflight(path, is_local, lister).await?;
        if let Some(listing) = listing {
            return Ok(listing);
        }
        let unbounded = params.get("limit").is_none();
        let (offset, limit) = normalize_read_pagination(params.get("offset"), params.get("limit"));
        // A negative offset asks for the last N lines; limit still bounds the page.
        let tail = tail_spec(&params, limit, unbounded);
        // `raw` reads a document's file as it is, such as a notebook's JSON.
        let extract = is_local && params.get("raw").and_then(Value::as_bool) != Some(true);
        let document = read_local_document(extract, &effective_path, path).await?;
        let content = match (&document, tail) {
            (Some(text), _) => document_window(text, tail, offset, limit),
            (None, Some(spec)) => {
                self.read_tail_content(&effective_path, path, is_local, spec)
                    .await?
            }
            (None, None) => self
                .backend
                .read_file(&effective_path, offset, limit)
                .await
                .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?,
        };
        if unbounded && content.chars().count() > DEFAULT_MAX_READ_CHARS {
            return Err(ToolError::ExecutionFailed(format!(
                "Read safety limit exceeded for '{path}'; use offset and limit to read smaller chunks"
            )));
        }
        // A tail earns no read credit: checking its view would load the whole file.
        // Nor does extracted text, so write_file cannot replace a document with it.
        if tail.is_none() && document.is_none() {
            note_read_credit(&params, &effective_path, offset, limit, &content).await;
        }
        Ok(content)
    }
}

#[async_trait]
impl ToolHandler for ReadFileHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        self.execute_with(params, local_directory_listing_for_guards)
            .await
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "path".into(),
            json!({
                "type": "string",
                "description": "The file to read, or a directory to list with each entry's size"
            }),
        );
        props.insert(
            "offset".into(),
            json!({
                "type": "integer",
                "description": "Line number to start reading from (1-indexed); negative reads the last N lines"
            }),
        );
        props.insert(
            "limit".into(),
            json!({
                "type": "integer",
                "description": "Maximum number of lines to read"
            }),
        );
        props.insert(
            "raw".into(),
            json!({
                "type": "boolean",
                "description": "true reads a document's file as it is, without text extraction: a Jupyter notebook's JSON, to edit it"
            }),
        );
        props.insert(
            "addressing".into(),
            json!({
                "type": "string",
                "enum": ["default", "hashline"],
                "description": "Optional addressing mode ('hashline' requires [tools] hashline_edit = true on the local backend)"
            }),
        );

        tool_schema(
            "read_file",
            "Read file contents with optional offset and line limit, or list a directory. Returns the file content as a string with line numbers. PDF, Word (.docx), Excel (.xlsx), PowerPoint (.pptx), OpenDocument (.odt, .ods, .odp), EPUB and Jupyter notebook files are read as their extracted text, which offset and limit page; raw: true reads a notebook's JSON instead, as editing it needs.",
            JsonSchema::object(props, vec!["path".into()]),
        )
    }
}

// ---------------------------------------------------------------------------
// WriteFileHandler
// ---------------------------------------------------------------------------

/// Tool for writing content to files via the terminal backend.
pub struct WriteFileHandler {
    backend: Arc<dyn TerminalBackend>,
}

impl WriteFileHandler {
    pub fn new(backend: Arc<dyn TerminalBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolHandler for WriteFileHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let path = params
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'path' parameter".into()))?;

        let content = params
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'content' parameter".into()))?;

        if content_looks_like_internal_read_status(content) {
            return Err(ToolError::ExecutionFailed(
                "Write denied: content appears to be internal read_file status text".into(),
            ));
        }

        CredentialGuard::new().check_write_access(Path::new(path), content)?;

        let failed = |e: hermes_core::AgentError| ToolError::ExecutionFailed(e.to_string());
        match crate::file_state::tracked_file(path).await {
            // The check and the write share the file's edit lock, so no other
            // tool's edit lands between them.
            Some(file) => {
                let edit_lock = file_edit_lock(&file).await;
                let _turn = edit_lock.lock().await;
                if let Some(refusal) = crate::file_state::write_refusal(&params, path, &file).await
                {
                    return Err(ToolError::ExecutionFailed(refusal));
                }
                self.backend
                    .write_file(path, content)
                    .await
                    .map_err(failed)?;
                crate::file_state::note_write(&params, &file, content).await;
            }
            None => self
                .backend
                .write_file_for_tool(path, content)
                .await
                .map_err(failed)?,
        }

        Ok(format!(
            "Successfully wrote {} bytes to {}",
            content.len(),
            path
        ))
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "path".into(),
            json!({
                "type": "string",
                "description": "The file path to write to"
            }),
        );
        props.insert(
            "content".into(),
            json!({
                "type": "string",
                "description": "The content to write to the file"
            }),
        );

        tool_schema(
            "write_file",
            "Write content to a file. Creates the file and parent directories if they don't exist. Overwrites existing content.",
            JsonSchema::object(props, vec!["path".into(), "content".into()]),
        )
    }
}

// ---------------------------------------------------------------------------
// PatchHandler
// ---------------------------------------------------------------------------

/// Backend trait for file patching operations.
#[async_trait]
pub trait PatchBackend: Send + Sync {
    /// Whether this backend operates directly on the local host filesystem.
    fn is_local_backend(&self) -> bool {
        false
    }

    /// Apply a patch to a file using fuzzy matching.
    async fn patch_file(
        &self,
        path: &str,
        old_string: &str,
        new_string: &str,
        replace_all: bool,
    ) -> Result<String, ToolError>;

    /// Apply parsed V4A operations, all or nothing, adding each path changed
    /// to `written`, also when a later one fails. Refused unless the backend
    /// applies them where it patches, so none lands on the host by default.
    async fn apply_v4a(
        &self,
        _operations: &[crate::v4a_patch::PatchOperation],
        _written: &mut Vec<String>,
    ) -> Result<String, ToolError> {
        Err(ToolError::ExecutionFailed(
            "this patch backend does not support V4A patches".into(),
        ))
    }
}

/// Tool for patching files with fuzzy matching (find-and-replace).
pub struct PatchHandler {
    backend: Arc<dyn PatchBackend>,
}

impl PatchHandler {
    pub fn new(backend: Arc<dyn PatchBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolHandler for PatchHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let addressing = crate::hashline::parse_addressing_mode(&params)?;
        if addressing == crate::hashline::AddressingMode::Hashline {
            let is_local = self.backend.is_local_backend()
                && crate::terminal_requirements::non_local_terminal_backend().is_none();
            let enabled = configured_hashline_edit_enabled(None);
            return crate::hashline::execute_hashline_patch(&params, is_local, enabled).await;
        }
        use crate::backends::file::v4a_apply;
        if let Some(body) = v4a_apply::v4a_body(&params)? {
            return v4a_apply::execute(self.backend.as_ref(), &params, body).await;
        }
        let path = params
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'path' parameter".into()))?;

        let old_string = params
            .get("old_string")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'old_string' parameter".into()))?;

        let new_string = params
            .get("new_string")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let replace_all = params
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Enforce the same path and content rules as `write_file` before any
        // backend runs; `LocalPatchBackend` re-checks inside its edit lock.
        let absolute = crate::credential_guard::local_write_path(Path::new(path))
            .unwrap_or_else(|| PathBuf::from(path));
        CredentialGuard::new().check_write_access(&absolute, new_string)?;
        let Some(absolute) = absolute.to_str() else {
            return Err(ToolError::InvalidParams(format!(
                "Invalid path '{}': it is not valid UTF-8",
                absolute.display()
            )));
        };

        let file = crate::file_state::tracked_file(absolute).await;
        let warning = match &file {
            Some(file) => crate::file_state::patch_warning(&params, path, file).await,
            None => None,
        };
        let reply = self
            .backend
            .patch_file(absolute, old_string, new_string, replace_all)
            .await?;
        if let Some(file) = &file {
            crate::file_state::note_patch(&params, file).await;
        }
        Ok(match warning {
            Some(warning) => format!("{reply}\n\n{warning}"),
            None => reply,
        })
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "path".into(),
            json!({
                "type": "string",
                "description": "The file path to patch"
            }),
        );
        props.insert(
            "old_string".into(),
            json!({
                "type": "string",
                "description": "The text to find in the file (fuzzy matching supported)"
            }),
        );
        props.insert(
            "new_string".into(),
            json!({
                "type": "string",
                "description": "The replacement text (use empty string to delete)"
            }),
        );
        props.insert("replace_all".into(), json!({
            "type": "boolean",
            "description": "Replace all occurrences instead of requiring a unique match (default: false)",
            "default": false
        }));
        props.insert("mode".into(), json!({
            "type": "string",
            "enum": ["replace", "patch"],
            "description": "'replace' (default): path + old_string + new_string. 'patch': a V4A patch in `patch`.",
            "default": "replace"
        }));
        props.insert("patch".into(), json!({
            "type": "string",
            "description": "V4A patch, sent instead of path, old_string and new_string. Format:\n*** Begin Patch\n*** Update File: path/to/file\n@@ context hint @@\n context line\n-removed line\n+added line\n*** End Patch"
        }));
        for (name, schema) in [
            (
                "addressing",
                json!({
                    "type": "string",
                    "enum": ["default", "hashline"],
                    "description": "Optional addressing mode ('hashline' requires [tools] hashline_edit = true on the local backend)"
                }),
            ),
            (
                "file_revision",
                json!({
                    "type": "string",
                    "description": "SHA-256 hex file_revision returned by a hashline read_file call"
                }),
            ),
            (
                "start",
                json!({
                    "type": "string",
                    "description": "Inclusive start line anchor (L<1-based>:<4-hex>) for hashline mode"
                }),
            ),
            (
                "end",
                json!({
                    "type": "string",
                    "description": "Inclusive end line anchor (L<1-based>:<4-hex>) for hashline mode"
                }),
            ),
            (
                "replacement_lines",
                json!({
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Replacement lines for hashline mode (without embedded newlines)"
                }),
            ),
        ] {
            props.insert(name.into(), schema);
        }

        // Neither shape's fields are required on their own: a V4A call sends only `patch`.
        tool_schema(
            "patch",
            "Apply targeted find-and-replace edits to a file using fuzzy matching. Minor whitespace/indentation differences won't break matching. For multi-file or bulk edits, send only `patch` instead: a V4A patch that can update, add, delete and move files; nothing is written unless every operation applies.",
            JsonSchema::object(props, Vec::new()),
        )
    }
}

// ---------------------------------------------------------------------------
// SearchFilesHandler
// ---------------------------------------------------------------------------

/// Backend trait for file search operations.
#[async_trait]
pub trait SearchBackend: Send + Sync {
    /// Search file contents by regex pattern.
    // One argument per field of the `search_files` tool schema; a request struct would be
    // a redesign of the backend contract, not a lint fix.
    #[allow(clippy::too_many_arguments)]
    async fn search_content(
        &self,
        pattern: &str,
        path: &str,
        file_glob: Option<&str>,
        max_results: Option<usize>,
        offset: Option<usize>,
        output_mode: Option<&str>,
        context: Option<usize>,
    ) -> Result<String, ToolError>;

    /// Search files by name (glob pattern).
    async fn search_files(
        &self,
        pattern: &str,
        path: &str,
        max_results: Option<usize>,
        offset: Option<usize>,
    ) -> Result<String, ToolError>;
}

/// Tool for searching files by content or filename.
pub struct SearchFilesHandler {
    backend: Arc<dyn SearchBackend>,
}

impl SearchFilesHandler {
    pub fn new(backend: Arc<dyn SearchBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolHandler for SearchFilesHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let pattern = params
            .get("pattern")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'pattern' parameter".into()))?;

        let path = params.get("path").and_then(|v| v.as_str()).unwrap_or(".");

        let target = params
            .get("target")
            .and_then(|v| v.as_str())
            .unwrap_or("content");

        let file_glob = params.get("file_glob").and_then(|v| v.as_str());

        let (offset, max_results) =
            normalize_search_pagination(params.get("offset"), params.get("limit"));
        let output_mode = params.get("output_mode").and_then(|v| v.as_str());
        let context = params
            .get("context")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);

        match target {
            "content" => {
                self.backend
                    .search_content(
                        pattern,
                        path,
                        file_glob,
                        max_results,
                        offset,
                        output_mode,
                        context,
                    )
                    .await
            }
            "files" => {
                self.backend
                    .search_files(pattern, path, max_results, offset)
                    .await
            }
            other => Err(ToolError::InvalidParams(format!(
                "Unknown target: '{}'. Use 'content' or 'files'.",
                other
            ))),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "pattern".into(),
            json!({
                "type": "string",
                "description": "Regex pattern to search for (content) or glob pattern (files)"
            }),
        );
        props.insert(
            "path".into(),
            json!({
                "type": "string",
                "description": "Directory or file to search in (default: '.')"
            }),
        );
        props.insert("target".into(), json!({
            "type": "string",
            "description": "Search target: 'content' for file contents or 'files' for filenames",
            "enum": ["content", "files"],
            "default": "content"
        }));
        props.insert(
            "file_glob".into(),
            json!({
                "type": "string",
                "description": "Filter files by glob pattern when searching content (e.g. '*.py')"
            }),
        );
        props.insert(
            "limit".into(),
            json!({
                "type": "integer",
                "description": "Maximum number of results to return"
            }),
        );
        props.insert(
            "offset".into(),
            json!({
                "type": "integer",
                "description": "Starting index for paginated search results"
            }),
        );
        props.insert(
            "output_mode".into(),
            json!({
                "type": "string",
                "description": "Search output format when target='content'",
                "enum": ["content", "files_only", "count"],
                "default": "content"
            }),
        );
        props.insert(
            "context".into(),
            json!({
                "type": "integer",
                "description": "Include this many surrounding lines around each content match"
            }),
        );

        tool_schema(
            "search_files",
            "Search file contents or find files by name. Uses ripgrep-backed regex search for content and glob patterns for filenames.",
            JsonSchema::object(props, vec!["pattern".into()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_core::{AgentError, CommandOutput};

    /// Counts its writes; optional fixed read payload for oversized-read tests.
    #[derive(Default)]
    struct MockBackend(std::sync::atomic::AtomicUsize, Option<String>);
    #[async_trait]
    impl TerminalBackend for MockBackend {
        async fn execute_command(
            &self,
            _cmd: &str,
            _timeout: Option<u64>,
            _workdir: Option<&str>,
            _bg: bool,
            _pty: bool,
        ) -> Result<CommandOutput, AgentError> {
            Ok(CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        async fn read_file(
            &self,
            path: &str,
            _offset: Option<u64>,
            _limit: Option<u64>,
        ) -> Result<String, AgentError> {
            Ok(self
                .1
                .clone()
                .unwrap_or_else(|| format!("contents of {}", path)))
        }
        async fn write_file(&self, _path: &str, _content: &str) -> Result<(), AgentError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        async fn file_exists(&self, _path: &str) -> Result<bool, AgentError> {
            Ok(true)
        }
    }

    #[tokio::test]
    async fn test_read_file_handler() {
        let handler = ReadFileHandler::new(Arc::new(MockBackend::default()));
        let result = handler
            .execute(json!({"path": "/tmp/test.txt"}))
            .await
            .unwrap();
        assert!(result.contains("/tmp/test.txt"));
    }

    #[tokio::test]
    async fn test_write_file_handler() {
        let handler = WriteFileHandler::new(Arc::new(MockBackend::default()));
        let result = handler
            .execute(json!({"path": "/tmp/test.txt", "content": "hello"}))
            .await
            .unwrap();
        assert!(result.contains("Successfully wrote"));
    }

    #[tokio::test]
    async fn test_read_file_schema() {
        let handler = ReadFileHandler::new(Arc::new(MockBackend::default()));
        let schema = handler.schema();
        assert_eq!(schema.name, "read_file");
    }

    #[tokio::test]
    async fn test_write_file_schema() {
        let handler = WriteFileHandler::new(Arc::new(MockBackend::default()));
        let schema = handler.schema();
        assert_eq!(schema.name, "write_file");
    }

    #[test]
    fn read_pagination_normalizes_invalid_values() {
        let default_max_lines = hermes_config::DEFAULT_TOOL_OUTPUT_MAX_LINES as i64;
        let (offset, limit) = normalize_read_pagination_with_max_lines(
            Some(&json!(0)),
            Some(&json!(0)),
            default_max_lines,
        );
        assert_eq!(offset, Some(0));
        assert_eq!(limit, Some(1));

        let (offset, limit) = normalize_read_pagination_with_max_lines(
            Some(&json!(-10)),
            Some(&json!(-5)),
            default_max_lines,
        );
        assert_eq!(offset, Some(0));
        assert_eq!(limit, Some(1));

        let (offset, limit) = normalize_read_pagination_with_max_lines(
            Some(&json!("bad")),
            Some(&json!("bad")),
            default_max_lines,
        );
        assert_eq!(offset, Some(0));
        assert_eq!(limit, Some(500));

        let (offset, limit) = normalize_read_pagination_with_max_lines(
            Some(&json!(2)),
            Some(&json!(999_999)),
            default_max_lines,
        );
        assert_eq!(offset, Some(1));
        assert_eq!(limit, Some(2000));
    }

    #[test]
    fn read_pagination_clamps_to_configured_tool_output_lines() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("config.yaml"),
            "tool_output:\n  max_lines: 50\n",
        )
        .expect("config.yaml");

        let home = tmp.path().to_str().expect("utf-8 tempdir");
        let max_lines = configured_max_read_limit(Some(home));
        let (offset, limit) = normalize_read_pagination_with_max_lines(
            Some(&json!(1)),
            Some(&json!(1000)),
            max_lines,
        );

        assert_eq!(max_lines, 50);
        assert_eq!(offset, Some(0));
        assert_eq!(limit, Some(50));
    }

    #[test]
    fn search_pagination_normalizes_invalid_values() {
        let (offset, limit) = normalize_search_pagination(Some(&json!(-10)), Some(&json!(-5)));
        assert_eq!(offset, Some(0));
        assert_eq!(limit, Some(1));

        let (offset, limit) = normalize_search_pagination(Some(&json!("bad")), Some(&json!("bad")));
        assert_eq!(offset, Some(0));
        assert_eq!(limit, Some(50));

        let (offset, limit) = normalize_search_pagination(Some(&json!(3)), Some(&json!(0)));
        assert_eq!(offset, Some(3));
        assert_eq!(limit, Some(1));
    }

    #[test]
    fn blocked_device_detection_matches_python_guard() {
        for path in [
            "/dev/zero",
            "/dev/random",
            "/dev/urandom",
            "/dev/stdin",
            "/dev/tty",
            "/dev/console",
            "/dev/stdout",
            "/dev/stderr",
            "/dev/fd/0",
            "/dev/fd/1",
            "/dev/fd/2",
            "/proc/self/fd/0",
            "/proc/12345/fd/2",
        ] {
            assert!(is_blocked_device_path(Path::new(path)), "{path}");
        }

        for path in [
            "/dev/null",
            "/dev/sda1",
            "/proc/self/fd/3",
            "/proc/self/maps",
            "/tmp/test.py",
            "/home/user/.bashrc",
        ] {
            assert!(!is_blocked_device_path(Path::new(path)), "{path}");
        }
    }

    #[tokio::test]
    async fn read_file_handler_rejects_device_paths_before_backend_io() {
        let handler = ReadFileHandler::new(Arc::new(MockBackend::default()));
        let err = handler
            .execute(json!({"path": "/dev/zero"}))
            .await
            .expect_err("device path should be rejected");
        assert!(err.to_string().contains("device file"));
    }

    #[tokio::test]
    async fn read_file_handler_rejects_oversized_unbounded_reads() {
        let handler = ReadFileHandler::new(Arc::new(MockBackend(
            Default::default(),
            Some("x".repeat(DEFAULT_MAX_READ_CHARS + 1)),
        )));
        let err = handler
            .execute(json!({"path": "/tmp/huge.txt"}))
            .await
            .expect_err("oversized read should be rejected");
        let msg = err.to_string();
        assert!(msg.contains("safety limit"));
        assert!(msg.contains("offset and limit"));

        let bounded = handler
            .execute(json!({"path": "/tmp/huge.txt", "limit": 1}))
            .await
            .expect("explicit limit delegates to backend");
        assert_eq!(bounded.len(), DEFAULT_MAX_READ_CHARS + 1);
    }

    #[test]
    fn internal_read_status_write_guard_is_status_dominated_only() {
        assert!(content_looks_like_internal_read_status(
            READ_DEDUP_STATUS_MESSAGE
        ));
        assert!(content_looks_like_internal_read_status(&format!(
            "Note: {READ_DEDUP_STATUS_MESSAGE}\n\n(continuing.)"
        )));
        let documented = format!(
            "# Skill reference\n\n    {READ_DEDUP_STATUS_MESSAGE}\n\n{}",
            "This is documentation content. ".repeat(200)
        );
        assert!(!content_looks_like_internal_read_status(&documented));
    }

    #[tokio::test]
    async fn write_file_handler_rejects_internal_read_status_text() {
        let handler = WriteFileHandler::new(Arc::new(MockBackend::default()));
        let err = handler
            .execute(json!({"path": "/tmp/out.txt", "content": READ_DEDUP_STATUS_MESSAGE}))
            .await
            .expect_err("status text should be rejected");
        assert!(err.to_string().contains("internal read_file status text"));
    }

    #[test]
    fn resolve_tool_path_prefers_live_cwd_then_terminal_cwd() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let start = tmp.path().join("start");
        let live = tmp.path().join("worktree");
        std::fs::create_dir_all(&start).expect("start");
        std::fs::create_dir_all(&live).expect("live");

        assert_eq!(
            resolve_tool_path("nested/file.txt", Some(&start), Some(&live)),
            live.join("nested/file.txt")
        );
        assert_eq!(
            resolve_tool_path("a/../b/file.txt", Some(&start), None),
            start.join("b/file.txt")
        );

        let absolute = tmp.path().join("already-absolute.txt");
        assert_eq!(
            resolve_tool_path(absolute.to_str().unwrap(), Some(&start), Some(&live)),
            absolute
        );
    }

    /// Writes files the way the local terminal backend does.
    struct DiskBackend;
    #[async_trait]
    impl TerminalBackend for DiskBackend {
        async fn execute_command(
            &self,
            _cmd: &str,
            _timeout: Option<u64>,
            _workdir: Option<&str>,
            _bg: bool,
            _pty: bool,
        ) -> Result<CommandOutput, AgentError> {
            Ok(CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        async fn read_file(
            &self,
            path: &str,
            _offset: Option<u64>,
            _limit: Option<u64>,
        ) -> Result<String, AgentError> {
            tokio::fs::read_to_string(path)
                .await
                .map_err(|e| AgentError::Io(e.to_string()))
        }
        async fn write_file(&self, path: &str, content: &str) -> Result<(), AgentError> {
            tokio::fs::write(path, content)
                .await
                .map_err(|e| AgentError::Io(e.to_string()))
        }
        async fn file_exists(&self, path: &str) -> Result<bool, AgentError> {
            Ok(Path::new(path).exists())
        }
    }

    /// Reads `path` whole through `backend` and settles the read as the
    /// registry does for a view shown unaltered, so `write_file` may replace it.
    async fn read_whole(backend: Arc<dyn TerminalBackend>, path: &str) {
        let mut params = json!({ "path": path });
        crate::file_state::prepare_call("read_file", &mut params);
        let content = ReadFileHandler::new(backend)
            .execute(params.clone())
            .await
            .unwrap();
        crate::file_state::delivered("read_file", &params, true, &content, false);
    }

    /// Runs `read_file` with `TERMINAL_ENV` set to `terminal`, holding the lock
    /// the tests that set it take: tail reads and listings depend on it. A local
    /// terminal gets a backend that only answers `contents of <path>`, so a local
    /// read that reaches the backend shows; another reads the disk.
    fn read_on(terminal: Option<&str>, params: Value) -> Result<String, ToolError> {
        let _lock = crate::test_env::lock_env();
        match terminal {
            Some(name) => std::env::set_var("TERMINAL_ENV", name),
            None => std::env::remove_var("TERMINAL_ENV"),
        }
        let backend: Arc<dyn TerminalBackend> = match terminal {
            None => Arc::new(MockBackend::default()),
            Some(_) => Arc::new(DiskBackend),
        };
        let result = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(ReadFileHandler::new(backend).execute(params));
        std::env::remove_var("TERMINAL_ENV");
        result
    }

    #[test]
    fn a_negative_offset_reads_the_last_lines_locally_and_through_the_backend() {
        let tmp = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = tmp.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let log = file("app.log", b"a\nb\nc\nd\ne\n");
        let crlf = file("crlf.log", b"a\r\nb\r\nc");
        let empty = file("empty.log", b"");
        let not_utf8 = file("bad.log", b"ok\n\xff\n");
        let wide = "w".repeat(DEFAULT_MAX_READ_CHARS / 2 + 1);
        let big = file("big.log", format!("{wide}\n{wide}\n{wide}\n").as_bytes());
        let gone = tmp.path().join("gone.log").to_str().unwrap().to_owned();

        for terminal in [None, Some("docker")] {
            let read = |path: &str, offset: Value| {
                read_on(terminal, json!({"path": path, "offset": offset}))
            };
            assert_eq!(read(&log, json!(-2)).unwrap(), "d\ne");
            assert_eq!(read(&log, json!("-3")).unwrap(), "c\nd\ne");
            // The window starts N lines from the end; limit still bounds the page.
            let page = read_on(terminal, json!({"path": log, "offset": -3, "limit": 2}));
            assert_eq!(page.unwrap(), "c\nd");
            // A file shorter than the tail is read whole.
            assert_eq!(read(&log, json!(-10)).unwrap(), "a\nb\nc\nd\ne");
            assert_eq!(read(&crlf, json!(-2)).unwrap(), "b\nc");
            assert_eq!(read(&empty, json!(-3)).unwrap(), "");
            assert!(read(&not_utf8, json!(-1)).is_err(), "{terminal:?}");
            assert!(read(&gone, json!(-1)).is_err(), "{terminal:?}");
            // An unbounded tail keeps the read safety limit; a bounded one may pass it.
            let err = read(&big, json!(-3)).unwrap_err().to_string();
            assert!(err.contains("Read safety limit exceeded"), "{err}");
            let one = read_on(terminal, json!({"path": big, "offset": -2, "limit": 1}));
            assert_eq!(one.unwrap(), wide);
        }
    }

    #[test]
    fn a_tail_keeps_characters_that_straddle_read_blocks() {
        // A 2-byte buffer splits every multi-byte character across 2 reads.
        let text = "é\n日本語\r\n🙂x";
        let reader = std::io::BufReader::with_capacity(2, std::io::Cursor::new(text));
        let window = tail_window(reader, 2, 2, None).unwrap();
        assert_eq!(window, vec!["日本語".to_owned(), "🙂x".to_owned()]);
    }

    #[test]
    fn a_tail_read_earns_no_read_credit() {
        // Checking the view would load the whole file, so a tail is not noted.
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("f.log");
        std::fs::write(&file, "a\nb\n").unwrap();
        let path = file.to_str().unwrap();
        let mut params = json!({ "path": path, "offset": -5 });
        crate::file_state::prepare_call("read_file", &mut params);
        let content = read_on(None, params.clone()).unwrap();
        assert_eq!(content, "a\nb");
        crate::file_state::delivered("read_file", &params, true, &content, false);

        // The lock is released before the assertions, so a failure does not poison it.
        let lock = crate::test_env::lock_env();
        let handler = WriteFileHandler::new(Arc::new(DiskBackend));
        let write = handler.execute(json!({ "path": path, "content": "c\n" }));
        let written = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(write);
        drop(lock);
        assert!(written.is_err(), "a tail let write_file replace the file");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "a\nb\n");
    }

    /// Reads `now` until rewound, then `after`: a file truncated in place
    /// between the passes.
    struct Truncated {
        now: std::io::Cursor<&'static str>,
        after: &'static str,
    }
    impl std::io::Read for Truncated {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            std::io::Read::read(&mut self.now, buf)
        }
    }
    impl std::io::Seek for Truncated {
        fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
            self.now = std::io::Cursor::new(self.after);
            std::io::Seek::seek(&mut self.now, pos)
        }
    }

    #[test]
    fn a_file_truncated_between_passes_gives_a_shorter_window() {
        let truncated = |now, after| {
            let now = std::io::Cursor::new(now);
            std::io::BufReader::new(Truncated { now, after })
        };
        let window = tail_window(truncated("a\nb\nc\nd\n", "a\nb\nc\n"), 2, 2, None);
        assert_eq!(window.unwrap(), vec!["c".to_owned()]);
        let window = tail_window(truncated("a\nb\nc\nd\n", ""), 2, 2, None);
        assert!(window.unwrap().is_empty());
    }

    #[test]
    fn a_directory_path_lists_its_entries() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("zsub")).unwrap();
        std::fs::write(tmp.path().join("a.txt"), "abc").unwrap();
        let dir = json!({ "path": tmp.path().to_str().unwrap() });
        // Only a local terminal lists; another backend is handed the path.
        assert!(read_on(Some("docker"), dir.clone()).is_err());
        let listing = read_on(None, dir).unwrap();

        let rows: Vec<&str> = listing.lines().collect();
        assert!(
            rows[0].ends_with(": 2 entries (1 dirs, 1 other). size  mtime  name"),
            "{listing}"
        );
        // Directories first, then files by name, each with its size.
        assert!(rows[1].ends_with("  zsub/"), "{listing}");
        assert!(rows[2].trim_start().starts_with("3  "), "{listing}");
        assert!(rows[2].ends_with("  a.txt"), "{listing}");
        assert_eq!(rows.len(), 3, "{listing}");
    }

    #[test]
    fn a_long_listing_stops_at_its_entry_cap() {
        let tmp = tempfile::tempdir().unwrap();
        // Upper half first, so a smaller name arrives after the first page fills
        // whether the file system lists in creation order or its reverse.
        let n = DIR_LISTING_MAX_ENTRIES + 1;
        for i in (0..n).map(|i| (i + n / 2) % n) {
            std::fs::write(tmp.path().join(format!("f{i:04}")), "").unwrap();
        }
        std::fs::create_dir(tmp.path().join("zsub")).unwrap();
        let listing = read_on(None, json!({ "path": tmp.path().to_str().unwrap() })).unwrap();
        let rows: Vec<_> = listing.lines().collect();
        assert_eq!(rows.len(), DIR_LISTING_MAX_ENTRIES + 2);
        assert!(rows[1].ends_with("  zsub/"));
        assert!(rows[2].ends_with("  f0000"));
        assert!(rows[DIR_LISTING_MAX_ENTRIES].ends_with("  f0498"));
        assert!(listing.ends_with(
            "\nShowing 500 of 502 entries. Use search_files with target='files' and a glob to narrow it."
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn listing_rows_show_link_targets_and_escape_control_characters() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "").unwrap();
        std::os::unix::fs::symlink("a.txt", tmp.path().join("link")).unwrap();
        std::fs::write(tmp.path().join("two\nrows"), "").unwrap();
        let listing = read_on(None, json!({ "path": tmp.path().to_str().unwrap() })).unwrap();
        let rows: Vec<&str> = listing.lines().collect();
        assert_eq!(rows.len(), 4, "{listing}");
        assert!(rows[2].ends_with("  link -> a.txt"), "{listing}");
        assert!(rows[3].ends_with("  \"two\\nrows\""), "{listing}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_link_into_a_protected_folder_is_not_listed() {
        // The credential guard judges the path as written; the listing, where it leads.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".ssh")).unwrap();
        std::fs::write(tmp.path().join(".ssh/id_test"), "").unwrap();
        std::os::unix::fs::symlink(".ssh", tmp.path().join("keys")).unwrap();
        let link = tmp.path().join("keys");
        let read = read_on(None, json!({ "path": link.to_str().unwrap() }));
        assert!(!read.is_ok_and(|text| text.contains("id_test")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_listing_stops_in_whole_rows_at_the_read_budget() {
        // Each escaped name is about 1,200 characters, so 200 rows pass the budget.
        let tmp = tempfile::tempdir().unwrap();
        let control = "\u{1}".repeat(200);
        for i in 0..200 {
            std::fs::write(tmp.path().join(format!("{i:03}{control}")), "").unwrap();
        }
        let listing = read_on(None, json!({ "path": tmp.path().to_str().unwrap() })).unwrap();
        let (rows, note) = listing.rsplit_once('\n').unwrap();
        assert!(rows.len() <= DEFAULT_MAX_READ_CHARS);
        let shown = rows.lines().count() - 1;
        assert!((100..200).contains(&shown), "{shown}");
        assert!(note.starts_with(&format!("Showing {shown} of 200 entries.")));
    }

    #[test]
    fn read_file_schema_offers_tail_reads_and_listings() {
        let schema =
            serde_json::to_string(&ReadFileHandler::new(Arc::new(MockBackend::default())).schema())
                .unwrap();
        assert!(
            schema.contains("negative reads the last N lines"),
            "{schema}"
        );
        assert!(schema.contains("list a directory"), "{schema}");
    }

    /// Counts its calls and keeps the last path it was given.
    #[derive(Default)]
    struct CountingPatch(
        std::sync::atomic::AtomicUsize,
        std::sync::Mutex<Option<String>>,
    );

    #[async_trait]
    impl PatchBackend for CountingPatch {
        async fn patch_file(
            &self,
            path: &str,
            _old: &str,
            _new: &str,
            _all: bool,
        ) -> Result<String, ToolError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            *self.1.lock().unwrap() = Some(path.to_string());
            Ok("patched".into())
        }
    }

    #[test]
    fn patch_hands_its_backend_the_absolute_path_it_judged() {
        let work = tempfile::tempdir().unwrap();
        let backend = Arc::new(CountingPatch::default());
        let handler = PatchHandler::new(backend.clone());

        crate::test_env::with_env(
            &[
                ("TERMINAL_CWD", Some(work.path())),
                ("HERMES_WRITE_SAFE_ROOT", None),
            ],
            || {
                tokio::runtime::Runtime::new()
                    .unwrap()
                    .block_on(handler.execute(
                        json!({"path": "relative/notes.txt", "old_string": "a", "new_string": "b"}),
                    ))
            },
        )
        .unwrap();

        let expected = work.path().join("relative").join("notes.txt");
        assert_eq!(backend.1.lock().unwrap().as_deref(), expected.to_str());
    }

    #[test]
    fn write_file_then_patch_edit_one_file_under_terminal_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let absolute = tmp.path().join("absolute.md");
        let write = WriteFileHandler::new(Arc::new(hermes_environments::LocalBackend::new(
            30, 100_000,
        )));
        let patch = PatchHandler::new(Arc::new(crate::backends::file::LocalPatchBackend::new()));
        let cases = [
            ("notes.md".to_string(), work.join("notes.md")),
            ("~/notes.md".to_string(), home.join("notes.md")),
            (absolute.to_str().unwrap().to_string(), absolute.clone()),
        ];

        for (path, file) in &cases {
            crate::test_env::with_env(
                &[
                    ("HOME", Some(&home)),
                    ("TERMINAL_CWD", Some(&work)),
                    ("HERMES_WRITE_SAFE_ROOT", None),
                ],
                || {
                    tokio::runtime::Runtime::new().unwrap().block_on(async {
                        write
                            .execute(json!({"path": path, "content": "draft one\n"}))
                            .await
                            .expect("write_file");
                        patch
                            .execute(
                                json!({"path": path, "old_string": "one", "new_string": "two"}),
                            )
                            .await
                    })
                },
            )
            .expect("patch should find the file write_file wrote");

            assert_eq!(
                std::fs::read_to_string(file).unwrap(),
                "draft two\n",
                "{path}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn patch_refuses_a_path_that_is_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join(std::ffi::OsStr::from_bytes(b"work-\xff"));
        std::fs::create_dir_all(&work).unwrap();
        let backend = Arc::new(CountingPatch::default());
        let handler = PatchHandler::new(backend.clone());

        let result = crate::test_env::with_env(
            &[
                ("TERMINAL_CWD", Some(&work)),
                ("HERMES_WRITE_SAFE_ROOT", None),
            ],
            || {
                tokio::runtime::Runtime::new().unwrap().block_on(
                    handler.execute(
                        json!({"path": "notes.txt", "old_string": "a", "new_string": "b"}),
                    ),
                )
            },
        );

        let err = result.expect_err("a path that is not UTF-8 reached the backend");
        assert!(err.to_string().contains("UTF-8"), "{err}");
        assert_eq!(backend.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn patch_enforces_credential_guard_on_paths_and_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let backend = Arc::new(CountingPatch::default());
        let handler = PatchHandler::new(backend.clone());

        crate::test_env::with_env(&[("HERMES_WRITE_SAFE_ROOT", None)], || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                for name in [
                    ".env",
                    "credentials.json",
                    "fixture.pem",
                    "server.key",
                    "credential_guard.rs",
                ] {
                    let path = tmp.path().join(name);
                    let err = handler
                        .execute(json!({"path": path, "old_string": "a", "new_string": "b"}))
                        .await
                        .expect_err("protected or credential path must be refused");
                    assert!(err.to_string().contains("Write denied"), "{name}: {err}");
                }

                let regular = tmp.path().join("notes.md");
                let err = handler
                    .execute(json!({
                        "path": regular,
                        "old_string": "a",
                        "new_string": format!("OPENAI_API_KEY={}-1234567890abcdefghij", "sk")
                    }))
                    .await
                    .expect_err("secret replacement must be refused");
                assert!(err.to_string().contains("detected secret"), "{err}");

                for allowed in ["notes.md", "main.rs"] {
                    let path = tmp.path().join(allowed);
                    handler
                        .execute(json!({"path": path, "old_string": "a", "new_string": "b"}))
                        .await
                        .unwrap_or_else(|e| panic!("{allowed} was refused: {e}"));
                }
            });
        });
        assert_eq!(backend.0.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn patch_refuses_a_protected_path_before_its_backend_runs() {
        let backend = Arc::new(CountingPatch::default());
        let handler = PatchHandler::new(backend.clone());

        let result = handler
            .execute(json!({"path": "/etc/shadow", "old_string": "", "new_string": "x"}))
            .await;

        let err = result.expect_err("the patch was applied");
        assert!(err.to_string().contains("Write denied"), "{err}");
        assert_eq!(backend.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[cfg(unix)]
    #[test]
    fn write_and_patch_refuse_pseudo_filesystem_paths_before_backend_io() {
        let writer = Arc::new(MockBackend::default());
        let write = WriteFileHandler::new(writer.clone());
        let backend = Arc::new(CountingPatch::default());
        let patch = PatchHandler::new(backend.clone());
        let rt = tokio::runtime::Runtime::new().unwrap();

        crate::test_env::with_env(&[("HERMES_WRITE_SAFE_ROOT", None)], || {
            for path in ["/dev/null", "/proc/sysrq-trigger", "/sys/kernel/debug"] {
                let wrote = rt.block_on(write.execute(json!({"path": path, "content": "x"})));
                let patched = rt.block_on(
                    patch.execute(json!({"path": path, "old_string": "a", "new_string": "b"})),
                );
                for err in [wrote.expect_err(path), patched.expect_err(path)] {
                    let err = err.to_string();
                    assert!(err.contains("device or kernel pseudo-filesystem"), "{err}");
                }
            }
            let scratch = json!({"path": "/dev/shm/hermes-scratch.txt", "content": "x"});
            assert!(
                rt.block_on(write.execute(scratch)).is_ok(),
                "/dev/shm stays writable"
            );
        });
        assert_eq!(backend.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        // The /dev/shm write alone reached the backend.
        assert_eq!(writer.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A patch that read the file before a parallel write must not put the
    /// old content back over the write.
    #[test]
    fn write_file_racing_a_patch_is_not_lost() {
        const FILES: usize = 48;
        let tmp = tempfile::tempdir().unwrap();
        let write = Arc::new(WriteFileHandler::new(Arc::new(DiskBackend)));
        let patch = Arc::new(PatchHandler::new(Arc::new(
            crate::backends::file::LocalPatchBackend::new(),
        )));
        let lost: Vec<usize> = crate::test_env::with_env(
            &[("TERMINAL_ENV", None), ("TERMINAL_BACKEND", None)],
            || {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async {
                        let mut calls = tokio::task::JoinSet::new();
                        for i in 0..FILES {
                            let path = tmp.path().join(format!("{i}.txt"));
                            std::fs::write(&path, "old line;\nkeep A\n").unwrap();
                            let path = path.to_str().unwrap().to_owned();
                            read_whole(Arc::new(DiskBackend), &path).await;
                            let params = json!({"path": path, "old_string": "old line;", "new_string": "patched;"});
                            let patch = patch.clone();
                            calls.spawn(async move {
                                patch.execute(params).await.unwrap();
                                None
                            });
                            // The write keeps the patched line, so a write that lands first
                            // keeps its second line under the patch; one the patch beats is
                            // refused as stale, leaving the patched file.
                            let params = json!({"path": path, "content": "old line;\nkeep B\n"});
                            let write = write.clone();
                            calls.spawn(async move {
                                match write.execute(params).await {
                                    Ok(_) => Some((i, true)),
                                    Err(e) => {
                                        assert!(
                                            e.to_string().contains("Refusing to overwrite"),
                                            "{e}"
                                        );
                                        Some((i, false))
                                    }
                                }
                            });
                        }
                        let mut landed = std::collections::HashMap::new();
                        while let Some(result) = calls.join_next().await {
                            if let Some((i, wrote)) = result.unwrap() {
                                landed.insert(i, wrote);
                            }
                        }

                        (0..FILES)
                            .filter(|i| {
                                let text = std::fs::read_to_string(
                                    tmp.path().join(format!("{i}.txt")),
                                )
                                .unwrap();
                                let expected = if landed[i] {
                                    "patched;\nkeep B\n"
                                } else {
                                    "patched;\nkeep A\n"
                                };
                                text != expected
                            })
                            .collect()
                    })
            },
        );
        assert!(lost.is_empty(), "writes lost to a parallel patch: {lost:?}");
    }

    /// write_file waits whilst another edit holds the file, so it cannot land
    /// between a patch's read and write.
    #[test]
    fn write_file_waits_for_the_files_edit_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("f.txt");
        std::fs::write(&path, "before\n").unwrap();
        let write = WriteFileHandler::new(Arc::new(DiskBackend));
        let params = json!({"path": path.to_str().unwrap(), "content": "after\n"});
        crate::test_env::with_env(
            &[("TERMINAL_ENV", None), ("TERMINAL_BACKEND", None)],
            || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async {
                        read_whole(Arc::new(DiskBackend), path.to_str().unwrap()).await;
                        let edit_lock = file_edit_lock(&path).await;
                        let turn = edit_lock.lock().await;
                        let waited = tokio::time::timeout(
                            std::time::Duration::from_millis(200),
                            write.execute(params.clone()),
                        )
                        .await;
                        assert!(
                            waited.is_err(),
                            "write_file ran whilst an edit held the file"
                        );
                        assert_eq!(std::fs::read_to_string(&path).unwrap(), "before\n");
                        drop(turn);
                        write.execute(params).await.unwrap();
                        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
                    });
            },
        );
    }

    #[test]
    fn local_writes_wait_for_the_resolved_file_edit_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("work");
        let home = tmp.path().join("home");
        std::fs::create_dir(&cwd).unwrap();
        std::fs::create_dir(&home).unwrap();
        let backend = Arc::new(hermes_environments::LocalBackend::new(30, 100_000));
        let write = WriteFileHandler::new(backend.clone());

        crate::test_env::with_env(
            &[
                ("HOME", Some(&home)),
                ("TERMINAL_CWD", Some(&cwd)),
                ("HERMES_WRITE_SAFE_ROOT", None),
            ],
            || {
                tokio::runtime::Runtime::new().unwrap().block_on(async {
                    for (input, path) in [
                        ("lock-fixture.txt", cwd.join("lock-fixture.txt")),
                        ("~/lock-fixture.txt", home.join("lock-fixture.txt")),
                    ] {
                        tokio::fs::write(&path, "before\n").await.unwrap();
                        read_whole(backend.clone(), input).await;
                        let edit_lock = file_edit_lock(&path).await;
                        let turn = edit_lock.lock().await;
                        let params = json!({"path": input, "content": "after\n"});
                        let outcome = tokio::time::timeout(
                            std::time::Duration::from_millis(200),
                            write.execute(params.clone()),
                        )
                        .await;
                        assert!(
                            outcome.is_err(),
                            "write used a different edit lock for {input}"
                        );
                        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), "before\n");
                        drop(turn);
                        write.execute(params).await.unwrap();
                        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), "after\n");
                    }
                    let path = cwd.join("lock-fixture.txt");
                    let edit_lock = file_edit_lock(&path).await;
                    let _turn = edit_lock.lock().await;
                    // Custom backends may call the lower-level writer whilst
                    // the file tool owns this lock for them.
                    tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        backend.write_file(path.to_str().unwrap(), "delegated\n"),
                    )
                    .await
                    .expect("lower-level write tried to reacquire the lock")
                    .unwrap();
                    assert_eq!(
                        tokio::fs::read_to_string(&path).await.unwrap(),
                        "delegated\n"
                    );
                });
            },
        );
    }

    /// A file created through a symlinked folder keeps the lock it had before
    /// it existed, so a call that names it by its real path takes turns with it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_new_file_keeps_its_lock_once_created() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, tmp.path().join("link")).unwrap();
        let before = file_edit_lock(&tmp.path().join("link").join("new.txt")).await;
        std::fs::write(real.join("new.txt"), "x").unwrap();
        let after = file_edit_lock(&real.join("new.txt")).await;
        assert!(
            Arc::ptr_eq(&before, &after),
            "creating the file changed its lock"
        );
    }

    /// A symlink to a file not yet created shares the lock of that file, as
    /// writing through the symlink creates it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dangling_symlink_shares_its_targets_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let alias = tmp.path().join("alias.txt");
        let target = tmp.path().join("target.txt");
        std::os::unix::fs::symlink("target.txt", &alias).unwrap();
        let through_alias = file_edit_lock(&alias).await;
        let direct = file_edit_lock(&target).await;
        assert!(
            Arc::ptr_eq(&through_alias, &direct),
            "a symlink and the file it will create got different locks"
        );
        std::fs::write(&target, "x").unwrap();
        let after = file_edit_lock(&alias).await;
        assert!(
            Arc::ptr_eq(&through_alias, &after),
            "creating the file changed its lock"
        );
    }

    struct MockSearchBackend;
    #[async_trait]
    impl SearchBackend for MockSearchBackend {
        async fn search_content(
            &self,
            pattern: &str,
            path: &str,
            file_glob: Option<&str>,
            _max_results: Option<usize>,
            _offset: Option<usize>,
            output_mode: Option<&str>,
            context: Option<usize>,
        ) -> Result<String, ToolError> {
            Ok(format!(
                "content:{pattern}:{path}:{file_glob:?}:{output_mode:?}:{context:?}"
            ))
        }
        async fn search_files(
            &self,
            pattern: &str,
            path: &str,
            _max_results: Option<usize>,
            _offset: Option<usize>,
        ) -> Result<String, ToolError> {
            Ok(format!("files:{pattern}:{path}"))
        }
    }

    #[tokio::test]
    async fn file_tool_param_validation_helpers_and_search_handler_edges() {
        assert_eq!(parse_int_param(Some(&json!(u64::MAX)), 7), i64::MAX);
        assert_eq!(parse_int_param(Some(&json!("42")), 7), 42);
        assert_eq!(parse_int_param(Some(&json!(true)), 7), 7);

        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("gateway.json"), "{}").unwrap();
        let _cfg = load_tool_output_config_without_env_side_effects(tmp.path());

        let mut budget = hermes_config::file_safety::ReadChainBudget::new(
            DIR_LISTING_MAX_HOPS,
            DIR_LISTING_MAX_PROBES,
        );
        let (heap, total, dirs) = collect_listing_entries(
            std::iter::once(Err(std::io::Error::other("simulated"))),
            tmp.path(),
            &CredentialGuard::new(),
            &hermes_config::file_safety::ReadSafetyGuard::new(),
            10,
            &mut budget,
        )
        .unwrap();
        assert!(heap.is_empty() && total == 0 && dirs == 0);

        let mock = MockBackend::default();
        assert_eq!(
            mock.execute_command("true", None, None, false, false)
                .await
                .unwrap()
                .exit_code,
            0
        );
        assert!(mock.file_exists("x").await.unwrap());

        let disk = DiskBackend;
        assert_eq!(
            disk.execute_command("true", None, None, false, false)
                .await
                .unwrap()
                .exit_code,
            0
        );
        assert!(!disk
            .file_exists(tmp.path().join("missing").to_str().unwrap())
            .await
            .unwrap());
        assert!(disk
            .write_file(tmp.path().join("no-such-dir/f.txt").to_str().unwrap(), "x")
            .await
            .is_err());

        let writer = WriteFileHandler::new(Arc::new(MockBackend::default()));
        assert!(writer.execute(json!({"content": "a"})).await.is_err());
        assert!(writer.execute(json!({"path": "a"})).await.is_err());

        let patch = PatchHandler::new(Arc::new(CountingPatch::default()));
        assert!(patch.execute(json!({"old_string": "a"})).await.is_err());
        assert!(patch.execute(json!({"path": "a"})).await.is_err());

        let search = SearchFilesHandler::new(Arc::new(MockSearchBackend));
        assert!(search.execute(json!({})).await.is_err());
        let out = search
            .execute(json!({
                "pattern": "foo",
                "path": "src",
                "target": "content",
                "file_glob": "*.rs",
                "output_mode": "count",
                "context": 2,
            }))
            .await
            .unwrap();
        assert!(out.contains("content:foo:src"));
        assert!(search
            .execute(json!({"pattern": "*.rs", "target": "files"}))
            .await
            .unwrap()
            .contains("files:*.rs"));
        assert!(search
            .execute(json!({"pattern": "x", "target": "bogus"}))
            .await
            .is_err());
    }

    #[test]
    fn patch_replace_all_and_unresolved_tilde_fallback() {
        let patch = PatchHandler::new(Arc::new(CountingPatch::default()));
        let res = crate::test_env::with_env(&[("HOME", None), ("USERPROFILE", None)], || {
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(patch.execute(json!({
                    "path": "~/notes.txt",
                    "old_string": "a",
                    "new_string": "b",
                    "replace_all": true,
                })))
        });
        assert!(res.is_ok());

        let tilde_user = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(patch.execute(json!({
                "path": "~otheruser/notes.txt",
                "old_string": "a",
                "new_string": "b",
            })));
        assert!(matches!(
            tilde_user,
            Err(ToolError::ExecutionFailed(ref msg)) if msg.contains("Write denied")
        ));
    }
}

#[cfg(test)]
#[path = "file_read_guard_tests.rs"]
mod read_guard_tests;
