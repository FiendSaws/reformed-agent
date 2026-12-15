//! Local storage usage breakdown for `/backup storage [--json]`.

use std::fs;
use std::path::Path;

use serde::Serialize;

const USAGE: &str = "Usage: /backup storage [--json]";
const MAX_WALK_DEPTH: usize = 32;

const CATEGORIES: [&str; 6] = [
    "chats",
    "backups",
    "uploads",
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
pub(crate) struct StorageUsageReport {
    pub(crate) home: String,
    pub(crate) total_bytes: u64,
    pub(crate) total_files: usize,
    pub(crate) skipped_links: usize,
    pub(crate) buckets: Vec<StorageBucket>,
}

pub(super) fn handle(home: &Path, args: &[&str]) -> String {
    let json = match args {
        [] => false,
        ["--json"] => true,
        _ => return USAGE.into(),
    };
    let report = collect_storage_usage(home);
    if json {
        return serde_json::to_string_pretty(&report)
            .unwrap_or_else(|e| format!("Could not serialize storage usage: {e}"));
    }
    format_report(&report)
}

pub(crate) fn collect_storage_usage(home: &Path) -> StorageUsageReport {
    let mut buckets: Vec<StorageBucket> = CATEGORIES
        .iter()
        .map(|&category| StorageBucket {
            category,
            bytes: 0,
            files: 0,
        })
        .collect();
    let mut skipped_links = 0usize;

    let Ok(entries) = fs::read_dir(home) else {
        return StorageUsageReport {
            home: home.display().to_string(),
            total_bytes: 0,
            total_files: 0,
            skipped_links: 0,
            buckets,
        };
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let idx = classify_top_level(&name.to_string_lossy());
        let (bytes, files, links) = measure_entry(&path, 0);
        buckets[idx].bytes = buckets[idx].bytes.saturating_add(bytes);
        buckets[idx].files = buckets[idx].files.saturating_add(files);
        skipped_links = skipped_links.saturating_add(links);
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
        buckets,
    }
}

fn classify_top_level(name: &str) -> usize {
    match name {
        "state.db"
        | "state.db-wal"
        | "state.db-shm"
        | "desktop_admissions.db"
        | "desktop_admissions.db-wal"
        | "desktop_admissions.db-shm"
        | "sessions"
        | "session_archives" => 0,
        "state-snapshots" | "backups" => 1,
        "attachments" | "media" | "voice" | "uploads" => 2,
        "logs" | "traces" => 3,
        "skills" | "plugins" => 4,
        _ => 5,
    }
}

fn measure_entry(path: &Path, depth: usize) -> (u64, usize, usize) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return (0, 0, 0);
    };
    let ft = meta.file_type();
    if ft.is_symlink() {
        return (0, 0, 1);
    }
    if ft.is_file() {
        return (meta.len(), 1, 0);
    }
    if !ft.is_dir() || depth >= MAX_WALK_DEPTH {
        return (0, 0, 0);
    }
    let Ok(entries) = fs::read_dir(path) else {
        return (0, 0, 0);
    };
    let mut bytes = 0u64;
    let mut files = 0usize;
    let mut links = 0usize;
    for entry in entries.flatten() {
        let (b, f, l) = measure_entry(&entry.path(), depth + 1);
        bytes = bytes.saturating_add(b);
        files = files.saturating_add(f);
        links = links.saturating_add(l);
    }
    (bytes, files, links)
}

fn format_report(report: &StorageUsageReport) -> String {
    let mut out = format!(
        "Local storage usage ({}): {} across {} file(s)",
        report.home,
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
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn missing_home_reports_zero_usage_in_text_and_json() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        let text = handle(&missing, &[]);
        assert!(text.contains("0 B across 0 file(s)"));

        let raw = handle(&missing, &["--json"]);
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["total_bytes"], 0);
        assert_eq!(parsed["total_files"], 0);
        assert_eq!(parsed["skipped_links"], 0);
        assert_eq!(parsed["buckets"].as_array().unwrap().len(), 6);
    }

    #[test]
    fn categorizes_all_six_buckets_and_totals_accurately() {
        let home = tempdir().unwrap();
        fs::write(home.path().join("state.db"), vec![b'a'; 100]).unwrap();
        fs::create_dir_all(home.path().join("state-snapshots/snap-1")).unwrap();
        fs::write(
            home.path().join("state-snapshots/snap-1/manifest.json"),
            vec![b'b'; 200],
        )
        .unwrap();
        fs::create_dir_all(home.path().join("uploads")).unwrap();
        fs::write(home.path().join("uploads/pic.png"), vec![b'c'; 300]).unwrap();
        fs::create_dir_all(home.path().join("logs")).unwrap();
        fs::write(home.path().join("logs/run.log"), vec![b'd'; 400]).unwrap();
        fs::create_dir_all(home.path().join("skills/demo")).unwrap();
        fs::write(home.path().join("skills/demo/SKILL.md"), vec![b'e'; 500]).unwrap();
        fs::write(home.path().join("config.yaml"), vec![b'f'; 600]).unwrap();

        let report = collect_storage_usage(home.path());
        assert_eq!(report.total_bytes, 2100);
        assert_eq!(report.total_files, 6);
        assert_eq!(report.skipped_links, 0);
        assert_eq!(
            report.buckets[0],
            StorageBucket {
                category: "chats",
                bytes: 100,
                files: 1
            }
        );
        assert_eq!(
            report.buckets[1],
            StorageBucket {
                category: "backups",
                bytes: 200,
                files: 1
            }
        );
        assert_eq!(
            report.buckets[2],
            StorageBucket {
                category: "uploads",
                bytes: 300,
                files: 1
            }
        );
        assert_eq!(
            report.buckets[3],
            StorageBucket {
                category: "logs",
                bytes: 400,
                files: 1
            }
        );
        assert_eq!(
            report.buckets[4],
            StorageBucket {
                category: "skills_and_plugins",
                bytes: 500,
                files: 1
            }
        );
        assert_eq!(
            report.buckets[5],
            StorageBucket {
                category: "other",
                bytes: 600,
                files: 1
            }
        );

        let text = handle(home.path(), &[]);
        assert!(text.contains("2.1 KiB across 6 file(s)"));
        assert!(text.contains("skills_and_plugins"));

        let json: serde_json::Value =
            serde_json::from_str(&handle(home.path(), &["--json"])).unwrap();
        assert_eq!(json["total_bytes"], 2100);
        assert_eq!(json["total_files"], 6);
    }

    #[test]
    fn invalid_arguments_return_usage() {
        let home = tempdir().unwrap();
        assert_eq!(handle(home.path(), &["--bad"]), USAGE);
        assert_eq!(handle(home.path(), &["--json", "extra"]), USAGE);
    }

    #[test]
    fn format_bytes_covers_all_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1.00 MiB");
        assert_eq!(format_bytes(1024 * 1024 * 1024), "1.00 GiB");
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_counted_as_skipped_and_never_followed() {
        let home = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let secret = outside.path().join("outside.bin");
        fs::write(&secret, vec![b'z'; 4096]).unwrap();
        std::os::unix::fs::symlink(&secret, home.path().join("link.bin")).unwrap();

        let report = collect_storage_usage(home.path());
        assert_eq!(report.total_bytes, 0);
        assert_eq!(report.total_files, 0);
        assert_eq!(report.skipped_links, 1);
        assert!(format_report(&report).contains("Skipped 1 symbolic link(s)."));
    }
}
