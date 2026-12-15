use super::*;
use tempfile::tempdir;

#[test]
fn missing_home_reports_zero_usage_in_text_and_json() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("does-not-exist");
    let text = handle(&missing, &[]);
    assert!(text.contains("0 B across 0 file(s)"));
    assert!(text.contains("Expired temp uploads (>86400s): 0 B (0 file(s))"));

    let raw = handle(&missing, &["--json"]);
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed["total_bytes"], 0);
    assert_eq!(parsed["total_files"], 0);
    assert_eq!(parsed["skipped_links"], 0);
    assert_eq!(parsed["expired_temp_uploads"]["bytes"], 0);
    assert_eq!(parsed["expired_temp_uploads"]["files"], 0);
    assert_eq!(
        parsed["expired_temp_uploads"]["ttl_seconds"],
        DEFAULT_TEMP_UPLOAD_TTL_SECS
    );
    assert_eq!(parsed["buckets"].as_array().unwrap().len(), 7);
}

fn seed_all_seven_buckets(home: &Path) {
    let files: &[(&str, usize)] = &[
        ("sessions.db", 100),
        ("state.db-wal", 50),
        ("state-snapshots/snap-1/manifest.json", 200),
        ("hermes-backup-20261215.tar.gz", 25),
        ("uploads/pic.png", 300),
        ("pastes/paste_1.txt", 40),
        ("cache/images/thumb.png", 120),
        ("models_dev_cache.json", 30),
        ("logs/run.log", 400),
        ("daemon.log", 10),
        ("skills/demo/SKILL.md", 500),
        ("config.yaml", 600),
    ];
    for &(rel, len) in files {
        let path = home.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![b'x'; len]).unwrap();
    }
}

#[test]
fn categorizes_all_seven_buckets_including_sqlite_cache_and_pastes() {
    let home = tempdir().unwrap();
    seed_all_seven_buckets(home.path());

    let report = collect_storage_usage(home.path());
    assert_eq!(report.total_bytes, 2375);
    assert_eq!(report.total_files, 12);
    assert_eq!(report.skipped_links, 0);
    let summary: Vec<(&str, u64, usize)> = report
        .buckets
        .iter()
        .map(|b| (b.category, b.bytes, b.files))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("sessions", 150, 2),
            ("backups", 225, 2),
            ("uploads", 340, 2),
            ("cache", 150, 2),
            ("logs", 410, 2),
            ("skills_and_plugins", 500, 1),
            ("other", 600, 1),
        ]
    );

    let text = render_for_home(home.path(), false);
    assert!(text.contains("2.3 KiB across 12 file(s)"));
    assert!(text.contains("skills_and_plugins") && text.contains("cache"));
    let json: serde_json::Value =
        serde_json::from_str(&render_for_home(home.path(), true)).unwrap();
    assert_eq!(json["total_bytes"], 2375);
    assert_eq!(json["total_files"], 12);
}

#[test]
fn detects_expired_temp_uploads_without_double_counting_totals() {
    let home = tempdir().unwrap();
    let uploads = home.path().join("uploads");
    let tmp_dir = home.path().join("tmp");
    fs::create_dir_all(&uploads).unwrap();
    fs::create_dir_all(&tmp_dir).unwrap();

    let stale_upload = uploads.join("old.bin");
    let fresh_upload = uploads.join("new.bin");
    let stale_tmp = tmp_dir.join("stale.tmp");
    fs::write(&stale_upload, vec![b'x'; 256]).unwrap();
    fs::write(&fresh_upload, vec![b'y'; 128]).unwrap();
    fs::write(&stale_tmp, vec![b'z'; 64]).unwrap();

    let now = SystemTime::now();
    let old_mtime = now - Duration::from_secs(7200);
    let fresh_mtime = now - Duration::from_secs(60);
    fs::File::options()
        .write(true)
        .open(&stale_upload)
        .unwrap()
        .set_modified(old_mtime)
        .unwrap();
    fs::File::options()
        .write(true)
        .open(&fresh_upload)
        .unwrap()
        .set_modified(fresh_mtime)
        .unwrap();
    fs::File::options()
        .write(true)
        .open(&stale_tmp)
        .unwrap()
        .set_modified(old_mtime)
        .unwrap();

    let report = collect_storage_usage_at(home.path(), now, 3600);
    assert_eq!(report.total_bytes, 448);
    assert_eq!(report.total_files, 3);
    assert_eq!(
        report.expired_temp_uploads,
        ExpiredUploadsSummary {
            bytes: 320,
            files: 2,
            ttl_seconds: 3600,
        }
    );
    let text = format_report(&report);
    assert!(text.contains("Expired temp uploads (>3600s): 320 B (2 file(s))"));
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

#[test]
fn walk_entry_handles_missing_paths_depth_cap_and_reparse_attr() {
    let dir = tempdir().unwrap();
    let mut totals = WalkTotals::default();
    walk_entry(&dir.path().join("missing"), 0, None, &mut totals);
    assert_eq!(totals.files, 0);
    assert_eq!(totals.bytes, 0);

    let nested = dir.path().join("nested");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("deep.bin"), vec![b'd'; 99]).unwrap();
    walk_entry(&nested, MAX_WALK_DEPTH, None, &mut totals);
    assert_eq!(totals.files, 0);
    assert_eq!(totals.bytes, 0);

    assert!(is_reparse_point_attr(0x400));
    assert!(!is_reparse_point_attr(0x20));
}

#[test]
fn format_report_sanitizes_control_characters_and_shows_skipped_links() {
    let report = StorageUsageReport {
        home: "home\x1b[31m".into(),
        total_bytes: 0,
        total_files: 0,
        skipped_links: 2,
        expired_temp_uploads: ExpiredUploadsSummary {
            bytes: 0,
            files: 0,
            ttl_seconds: DEFAULT_TEMP_UPLOAD_TTL_SECS,
        },
        buckets: vec![],
    };
    let text = format_report(&report);
    assert!(!text.contains('\x1b'));
    assert!(text.contains("home?[31m"));
    assert!(text.contains("Skipped 2 symbolic link(s)."));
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
