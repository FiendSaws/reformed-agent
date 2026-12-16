//! Local storage usage breakdown for `reformed storage [--json]` and
//! `/backup storage|status [--json]`.

use std::path::Path;
use std::time::{Duration, SystemTime};

use hermes_config::pinned_dir::{PinnedDir, PinnedDirOpen, PinnedEntryKind, PinnedEntryStat};
use serde::Serialize;

const USAGE: &str = "Usage: /backup storage [--json]";
const MAX_WALK_DEPTH: usize = 32;
pub(crate) const DEFAULT_TEMP_UPLOAD_TTL_SECS: u64 = 24 * 60 * 60;

const CATEGORIES: [&str; 7] = [
    "sessions",
    "backups",
    "uploads",
    "cache",
    "logs",
    "skills_and_plugins",
    "other",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct StorageBucket {
    pub(crate) category: &'static str,
    pub(crate) bytes: u64,
    pub(crate) files: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ExpiredUploadsSummary {
    pub(crate) bytes: u64,
    pub(crate) files: usize,
    pub(crate) ttl_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct StorageUsageReport {
    pub(crate) home: String,
    pub(crate) total_bytes: u64,
    pub(crate) total_files: usize,
    pub(crate) skipped_links: usize,
    pub(crate) skipped_directories: usize,
    pub(crate) expired_temp_uploads: ExpiredUploadsSummary,
    pub(crate) buckets: Vec<StorageBucket>,
}

#[derive(Default)]
struct WalkTotals {
    bytes: u64,
    files: usize,
    links: usize,
    skipped_directories: usize,
    buckets: [(u64, usize); CATEGORIES.len()],
    expired_bytes: u64,
    expired_files: usize,
}

pub(super) async fn handle(home: std::path::PathBuf, args: &[&str]) -> String {
    let json = match args {
        [] => false,
        ["--json"] => true,
        _ => return USAGE.into(),
    };
    tokio::task::spawn_blocking(move || render_for_home(&home, json))
        .await
        .unwrap_or_else(|err| format!("Storage scan stopped: {err}"))
}

pub(super) fn render_for_home(home: &Path, json: bool) -> String {
    let report = collect_storage_usage(home);
    render_report(&report, json)
}

pub(crate) fn render_report(report: &StorageUsageReport, json: bool) -> String {
    if json {
        serde_json::to_string_pretty(report).unwrap_or_default()
    } else {
        format_report(report)
    }
}

pub(crate) fn collect_storage_usage(home: &Path) -> StorageUsageReport {
    collect_storage_usage_at(home, SystemTime::now(), DEFAULT_TEMP_UPLOAD_TTL_SECS)
}

pub(crate) fn collect_storage_usage_at(
    home: &Path,
    now: SystemTime,
    temp_upload_ttl_secs: u64,
) -> StorageUsageReport {
    let mut totals = WalkTotals::default();
    let cutoff = now.checked_sub(Duration::from_secs(temp_upload_ttl_secs));
    match PinnedDir::open_existing_checked(home) {
        PinnedDirOpen::Opened(root) => walk_directory(&root, Path::new(""), 0, cutoff, &mut totals),
        PinnedDirOpen::Link => totals.links = 1,
        PinnedDirOpen::Missing => {}
        PinnedDirOpen::Other(_) => totals.skipped_directories = 1,
    }
    StorageUsageReport {
        home: home.display().to_string(),
        total_bytes: totals.bytes,
        total_files: totals.files,
        skipped_links: totals.links,
        skipped_directories: totals.skipped_directories,
        expired_temp_uploads: ExpiredUploadsSummary {
            bytes: totals.expired_bytes,
            files: totals.expired_files,
            ttl_seconds: temp_upload_ttl_secs,
        },
        buckets: CATEGORIES
            .into_iter()
            .zip(totals.buckets)
            .map(|(category, (bytes, files))| StorageBucket {
                category,
                bytes,
                files,
            })
            .collect(),
    }
}

fn classify_top_level(name: &str) -> usize {
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "sessions" | "session_archives" | "trajectories"
    ) || is_sqlite_file(&lower)
    {
        0
    } else if matches!(lower.as_str(), "state-snapshots" | "backups")
        || (lower.starts_with("hermes-backup-") && lower.ends_with(".tar.gz"))
    {
        1
    } else if matches!(
        lower.as_str(),
        "attachments" | "media" | "voice" | "uploads" | "pastes"
    ) {
        2
    } else if matches!(
        lower.as_str(),
        "cache" | "models_dev_cache.json" | "compression" | "chrome-debug" | "tmp"
    ) {
        3
    } else if matches!(lower.as_str(), "logs" | "traces" | "eval-reports")
        || lower.ends_with(".log")
    {
        4
    } else if matches!(
        lower.as_str(),
        "skills" | "plugins" | "optional-skills" | "hooks"
    ) {
        5
    } else {
        6
    }
}

fn is_sqlite_file(lower: &str) -> bool {
    [
        ".db",
        ".db-wal",
        ".db-shm",
        ".db-journal",
        ".sqlite",
        ".sqlite3",
        ".sqlite-wal",
        ".sqlite-shm",
        ".sqlite-journal",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
}

fn walk_directory(
    dir: &PinnedDir,
    relative: &Path,
    depth: usize,
    cutoff: Option<SystemTime>,
    totals: &mut WalkTotals,
) {
    let Ok(entries) = dir.list_entries_with_stats() else {
        totals.skipped_directories += 1;
        return;
    };
    for entry in entries {
        // The relative path is for classification only. Open through the pinned handle.
        walk_pinned_entry(
            dir,
            &entry,
            &relative.join(&entry.name),
            depth,
            cutoff,
            totals,
        );
    }
}

fn record_file(
    len: u64,
    modified: Option<SystemTime>,
    expiry_cutoff: Option<SystemTime>,
    totals: &mut WalkTotals,
) {
    totals.bytes = totals.bytes.saturating_add(len);
    totals.files = totals.files.saturating_add(1);
    if let (Some(cutoff), Some(mtime)) = (expiry_cutoff, modified) {
        if mtime < cutoff {
            totals.expired_bytes = totals.expired_bytes.saturating_add(len);
            totals.expired_files = totals.expired_files.saturating_add(1);
        }
    }
}

fn walk_pinned_entry(
    parent: &PinnedDir,
    entry: &PinnedEntryStat,
    relative: &Path,
    depth: usize,
    expiry_cutoff: Option<SystemTime>,
    totals: &mut WalkTotals,
) {
    if entry.is_link {
        totals.links = totals.links.saturating_add(1);
        return;
    }
    if entry.kind == PinnedEntryKind::RegularFile {
        let top = relative.iter().next().unwrap_or_default().to_string_lossy();
        let category = if relative.starts_with("alpha/kanban/attachments") {
            2
        } else {
            classify_top_level(&top)
        };
        let (bytes, files) = &mut totals.buckets[category];
        *bytes = bytes.saturating_add(entry.len);
        *files += 1;
        // This is an age threshold for files in uploads, not a deletion policy.
        let cutoff = expiry_cutoff.filter(|_| depth > 0 && top.eq_ignore_ascii_case("uploads"));
        record_file(entry.len, entry.modified, cutoff, totals);
        return;
    }
    if entry.kind != PinnedEntryKind::Directory {
        return;
    }
    if depth >= MAX_WALK_DEPTH {
        totals.skipped_directories += 1;
        return;
    }
    match parent.open_child_dir_checked(&entry.name) {
        PinnedDirOpen::Opened(child) => {
            walk_directory(&child, relative, depth + 1, expiry_cutoff, totals)
        }
        PinnedDirOpen::Link => totals.links = totals.links.saturating_add(1),
        PinnedDirOpen::Missing | PinnedDirOpen::Other(_) => totals.skipped_directories += 1,
    }
}

fn format_report(report: &StorageUsageReport) -> String {
    let mut out = format!(
        "Local storage usage ({}): {} across {} file(s)",
        super::printable(&report.home),
        format_bytes(report.total_bytes),
        report.total_files
    );
    for bucket in &report.buckets {
        out.push_str(&format!(
            "\n  {:<18} {:>10} ({} file(s))",
            bucket.category,
            format_bytes(bucket.bytes),
            bucket.files
        ));
    }
    out.push_str(&format!(
        "\nExpired temp uploads (>{}s): {} ({} file(s))",
        report.expired_temp_uploads.ttl_seconds,
        format_bytes(report.expired_temp_uploads.bytes),
        report.expired_temp_uploads.files
    ));
    if report.skipped_links > 0 {
        out.push_str(&format!(
            "\nSkipped {} symbolic link(s).",
            report.skipped_links
        ));
    }
    if report.skipped_directories > 0 {
        out.push_str(&format!(
            "\nPartial totals. Directories skipped: {}.",
            report.skipped_directories
        ));
    }
    out
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.2} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;
