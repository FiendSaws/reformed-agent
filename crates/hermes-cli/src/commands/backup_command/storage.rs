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
    pub(crate) expired_temp_uploads: ExpiredUploadsSummary,
    pub(crate) buckets: Vec<StorageBucket>,
}

#[derive(Default)]
struct WalkTotals {
    bytes: u64,
    files: usize,
    links: usize,
    expired_bytes: u64,
    expired_files: usize,
}

pub(super) fn handle(home: &Path, args: &[&str]) -> String {
    let json = match args {
        [] => false,
        ["--json"] => true,
        _ => return USAGE.into(),
    };
    let report = collect_storage_usage(home);
    render_report(&report, json)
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
    let mut buckets: Vec<StorageBucket> = CATEGORIES
        .iter()
        .map(|&category| StorageBucket {
            category,
            bytes: 0,
            files: 0,
        })
        .collect();
    let mut skipped_links = 0usize;
    let mut expired_bytes = 0u64;
    let mut expired_files = 0usize;
    let cutoff = now.checked_sub(Duration::from_secs(temp_upload_ttl_secs));

    match PinnedDir::open_existing_checked(home) {
        PinnedDirOpen::Opened(root) => {
            if let Ok(entries) = root.list_entries_with_stats() {
                for entry in entries {
                    let name = entry.name.to_string_lossy();
                    let idx = classify_top_level(&name);
                    let entry_cutoff = is_temp_upload_entry(&name).then_some(cutoff).flatten();
                    let mut totals = WalkTotals::default();
                    walk_pinned_entry(&root, &entry, 0, entry_cutoff, &mut totals);
                    buckets[idx].bytes = buckets[idx].bytes.saturating_add(totals.bytes);
                    buckets[idx].files = buckets[idx].files.saturating_add(totals.files);
                    skipped_links = skipped_links.saturating_add(totals.links);
                    expired_bytes = expired_bytes.saturating_add(totals.expired_bytes);
                    expired_files = expired_files.saturating_add(totals.expired_files);
                }
            }
        }
        PinnedDirOpen::Link => skipped_links = 1,
        PinnedDirOpen::Missing | PinnedDirOpen::Other(_) => {}
    }

    let total_bytes = buckets
        .iter()
        .fold(0u64, |acc, b| acc.saturating_add(b.bytes));
    let total_files = buckets
        .iter()
        .fold(0usize, |acc, b| acc.saturating_add(b.files));

    StorageUsageReport {
        home: home.display().to_string(),
        total_bytes,
        total_files,
        skipped_links,
        expired_temp_uploads: ExpiredUploadsSummary {
            bytes: expired_bytes,
            files: expired_files,
            ttl_seconds: temp_upload_ttl_secs,
        },
        buckets,
    }
}

fn classify_top_level(name: &str) -> usize {
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), "sessions" | "session_archives") || is_sqlite_file(&lower) {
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

fn is_temp_upload_entry(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "uploads" | "attachments" | "media" | "voice" | "pastes" | "tmp"
    )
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
    depth: usize,
    expiry_cutoff: Option<SystemTime>,
    totals: &mut WalkTotals,
) {
    if entry.is_link {
        totals.links = totals.links.saturating_add(1);
        return;
    }
    if entry.kind == PinnedEntryKind::RegularFile {
        record_file(entry.len, entry.modified, expiry_cutoff, totals);
        return;
    }
    if entry.kind != PinnedEntryKind::Directory || depth >= MAX_WALK_DEPTH {
        return;
    }
    match parent.open_child_dir_checked(&entry.name) {
        PinnedDirOpen::Opened(child) => {
            if let Ok(children) = child.list_entries_with_stats() {
                for child_entry in &children {
                    walk_pinned_entry(&child, child_entry, depth + 1, expiry_cutoff, totals);
                }
            }
        }
        PinnedDirOpen::Link => totals.links = totals.links.saturating_add(1),
        PinnedDirOpen::Missing | PinnedDirOpen::Other(_) => {}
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
