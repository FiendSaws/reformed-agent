use std::ffi::OsString;
use std::fs;

use super::*;
#[cfg(not(target_os = "macos"))]
use tempfile::tempdir;

// macOS exposes its temporary directory through the /var symlink.
#[cfg(target_os = "macos")]
fn tempdir() -> std::io::Result<tempfile::TempDir> {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)
}

#[tokio::test]
async fn missing_home_reports_zero_usage_in_text_and_json() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("does-not-exist");
    let text = handle(missing.clone(), &[]).await;
    assert!(text.contains("0 B across 0 file(s)"));
    assert!(text.contains("Expired temp uploads (>86400s): 0 B (0 file(s))"));
    assert!(!text.contains("Skipped "));
    assert!(!text.contains("Partial totals"));

    let raw = handle(missing, &["--json"]).await;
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
    assert_eq!(classify_top_level("hermes-backup-notes.txt"), 6);
    assert_eq!(classify_top_level("archive.tar.gz"), 6);
}

#[test]
fn pre_epoch_uploads_retain_fractional_times_for_expiry() {
    let home = tempdir().unwrap();
    let uploads = home.path().join("uploads");
    fs::create_dir(&uploads).unwrap();
    let cutoff = SystemTime::UNIX_EPOCH - Duration::from_millis(172_800_500);
    for (name, time) in [
        ("old", cutoff - Duration::from_millis(250)),
        ("equal", cutoff),
    ] {
        fs::File::create(uploads.join(name))
            .unwrap()
            .set_modified(time)
            .unwrap();
    }
    let report = collect_storage_usage_at(home.path(), cutoff + Duration::from_secs(3600), 3600);
    assert_eq!(report.total_files, 2);
    assert_eq!(report.expired_temp_uploads.files, 1);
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
    for (path, mtime) in [
        (&stale_upload, old_mtime),
        (&fresh_upload, fresh_mtime),
        (&stale_tmp, old_mtime),
    ] {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    }

    let report = collect_storage_usage_at(home.path(), now, 3600);
    assert_eq!(report.total_bytes, 448);
    assert_eq!(report.total_files, 3);
    assert_eq!(
        report.expired_temp_uploads,
        ExpiredUploadsSummary {
            bytes: 256,
            files: 1,
            ttl_seconds: 3600,
        }
    );
    let text = format_report(&report);
    assert!(text.contains("Expired temp uploads (>3600s): 256 B (1 file(s))"));
    let mut exact_totals = WalkTotals::default();
    let cutoff = now - Duration::from_secs(3600);
    record_file(10, Some(cutoff), Some(cutoff), &mut exact_totals);
    assert_eq!((exact_totals.files, exact_totals.bytes), (1, 10));
    assert_eq!(
        (exact_totals.expired_files, exact_totals.expired_bytes),
        (0, 0)
    );
}

#[tokio::test]
async fn invalid_arguments_return_usage() {
    let home = tempdir().unwrap();
    assert_eq!(handle(home.path().into(), &["--bad"]).await, USAGE);
    assert_eq!(
        handle(home.path().into(), &["--json", "extra"]).await,
        USAGE
    );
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
fn walk_pinned_entry_handles_missing_child_and_depth_cap() {
    let dir = tempdir().unwrap();
    let nested = dir.path().join("nested");
    let too_deep = nested.join("sub");
    fs::create_dir_all(&too_deep).unwrap();
    fs::write(nested.join("deep.bin"), vec![b'd'; 99]).unwrap();
    fs::write(too_deep.join("skip.bin"), vec![b's'; 77]).unwrap();

    let PinnedDirOpen::Opened(root) = PinnedDir::open_existing_checked(dir.path()) else {
        panic!("expected opened dir");
    };
    let mut totals = WalkTotals::default();
    let missing_entry = PinnedEntryStat {
        name: OsString::from("vanished"),
        kind: PinnedEntryKind::Directory,
        is_link: false,
        len: 0,
        modified: None,
    };
    walk_pinned_entry(
        &root,
        &missing_entry,
        Path::new(&missing_entry.name),
        0,
        None,
        &mut totals,
    );
    let nested_entry = PinnedEntryStat {
        name: OsString::from("nested"),
        kind: PinnedEntryKind::Directory,
        is_link: false,
        len: 0,
        modified: None,
    };
    walk_pinned_entry(
        &root,
        &nested_entry,
        Path::new(&nested_entry.name),
        MAX_WALK_DEPTH,
        None,
        &mut totals,
    );
    assert_eq!((totals.files, totals.bytes, totals.links), (0, 0, 0));

    walk_pinned_entry(
        &root,
        &nested_entry,
        Path::new(&nested_entry.name),
        MAX_WALK_DEPTH - 1,
        None,
        &mut totals,
    );
    assert_eq!((totals.files, totals.bytes, totals.links), (1, 99, 0));

    assert_eq!(totals.skipped_directories, 3);
    let other = PinnedEntryStat {
        kind: PinnedEntryKind::Other,
        ..nested_entry
    };
    walk_pinned_entry(&root, &other, Path::new(&other.name), 0, None, &mut totals);
    assert_eq!(
        (
            totals.files,
            totals.bytes,
            totals.links,
            totals.skipped_directories
        ),
        (1, 99, 0, 3)
    );
    let json: serde_json::Value = serde_json::from_str(&render_for_home(dir.path(), true)).unwrap();
    assert_eq!(json["total_bytes"], 176);
    assert_eq!(json["total_files"], 2);
    assert_eq!(json["skipped_directories"], 0);
}

#[test]
fn reports_incomplete_scan_instead_of_silent_zero() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("not-a-directory");
    fs::write(&file, b"test").unwrap();
    let report = collect_storage_usage(&file);
    assert_eq!(report.skipped_directories, 1);
    assert!(format_report(&report).contains("Partial totals. Directories skipped: 1."));
}

#[test]
fn a_top_level_file_named_uploads_is_not_an_expiring_upload() {
    let home = tempdir().unwrap();
    fs::write(home.path().join("uploads"), b"data").unwrap();
    let report = collect_storage_usage_at(
        home.path(),
        SystemTime::now() + Duration::from_secs(7200),
        3600,
    );
    assert_eq!(report.total_files, 1);
    assert_eq!(report.expired_temp_uploads.files, 0);
}

#[test]
fn session_history_and_kanban_uploads_are_not_expiring_temporary_files() {
    let home = tempdir().unwrap();
    for path in [
        "trajectories/history",
        "alpha/kanban/attachments/board/task/file",
        "alpha/kanban/state",
        "pastes/saved",
        "media/saved",
        "attachments/saved",
        "voice/saved",
    ] {
        let file = home.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, b"data").unwrap();
    }
    let report = collect_storage_usage_at(
        home.path(),
        SystemTime::now() + Duration::from_secs(7200),
        3600,
    );
    assert_eq!(report.total_bytes, 28);
    assert_eq!(report.buckets[0].files, 1);
    assert_eq!(report.buckets[2].files, 5);
    assert_eq!(report.buckets[6].files, 1);
    assert_eq!(report.expired_temp_uploads.files, 0);
}

#[test]
fn format_report_sanitizes_control_characters_and_shows_skipped_links() {
    let report = StorageUsageReport {
        home: "home\x1b[31m".into(),
        total_bytes: 0,
        total_files: 0,
        skipped_links: 2,
        skipped_directories: 0,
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
fn unreadable_directory_is_counted_without_losing_sibling_totals() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempdir().unwrap();
    let dir = PinnedDir::open_existing(home.path()).unwrap().unwrap();
    let permissions = fs::metadata(home.path()).unwrap().permissions();
    fs::set_permissions(home.path(), fs::Permissions::from_mode(0o000)).unwrap();
    let mut totals = WalkTotals {
        files: 1,
        bytes: 7,
        ..Default::default()
    };
    let can_read = dir.list_entries_with_stats().is_ok();
    walk_directory(&dir, Path::new(""), 0, None, &mut totals);
    fs::set_permissions(home.path(), permissions).unwrap();
    // Privileged test runners may still list a mode-000 directory.
    assert_eq!(totals.skipped_directories, usize::from(!can_read));
    assert_eq!((totals.files, totals.bytes), (1, 7));
}

#[cfg(unix)]
#[test]
fn unix_home_rejects_linked_ancestors_and_counts_literal_backslashes() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("real/home");
    let nested = home.join(r"folder\name");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("payload"), b"abc").unwrap();
    let report = collect_storage_usage(&home);
    assert_eq!(
        (
            report.total_bytes,
            report.total_files,
            report.skipped_directories
        ),
        (3, 1, 0)
    );
    let alias = temp.path().join("alias");
    std::os::unix::fs::symlink(temp.path().join("real"), &alias).unwrap();
    let report = collect_storage_usage(&alias.join("home"));
    assert_eq!((report.total_bytes, report.skipped_links), (0, 1));
}

#[cfg(unix)]
#[test]
fn unix_root_child_and_replaced_directory_symlinks_are_rejected_and_counted() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(home.join("sub")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.bin"), vec![b'z'; 4096]).unwrap();

    let root_link = tmp.path().join("home-link");
    std::os::unix::fs::symlink(&outside, &root_link).unwrap();
    let root_report = collect_storage_usage(&root_link);
    assert_eq!(
        (
            root_report.total_bytes,
            root_report.total_files,
            root_report.skipped_links
        ),
        (0, 0, 1)
    );

    std::os::unix::fs::symlink(outside.join("secret.bin"), home.join("link.bin")).unwrap();
    let child_report = collect_storage_usage(&home);
    assert_eq!(
        (
            child_report.total_bytes,
            child_report.total_files,
            child_report.skipped_links
        ),
        (0, 0, 1)
    );

    let PinnedDirOpen::Opened(pinned) = PinnedDir::open_existing_checked(&home) else {
        panic!("expected opened home");
    };
    let sub_entry = pinned
        .list_entries_with_stats()
        .unwrap()
        .into_iter()
        .find(|e| e.name == "sub")
        .unwrap();
    fs::remove_dir(home.join("sub")).unwrap();
    std::os::unix::fs::symlink(&outside, home.join("sub")).unwrap();
    let mut totals = WalkTotals::default();
    walk_pinned_entry(&pinned, &sub_entry, Path::new("sub"), 0, None, &mut totals);
    assert_eq!((totals.bytes, totals.files, totals.links), (0, 0, 1));
}

#[cfg(windows)]
fn make_junction(base: &Path, link_rel: &str, target_rel: &str) {
    let out = std::process::Command::new("cmd")
        .current_dir(base)
        .args(["/D", "/C", "mklink", "/J", link_rel, target_rel])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[cfg(windows)]
#[test]
fn windows_root_child_and_replaced_directory_junctions_are_rejected_and_counted() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(home.join("sub")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.bin"), vec![b'z'; 4096]).unwrap();

    make_junction(tmp.path(), "home-junc", "outside");
    let root_junc = tmp.path().join("home-junc");
    let root_report = collect_storage_usage(&root_junc);
    assert_eq!(
        (
            root_report.total_bytes,
            root_report.total_files,
            root_report.skipped_links
        ),
        (0, 0, 1)
    );

    make_junction(tmp.path(), r"home\child-junc", "outside");
    let child_report = collect_storage_usage(&home);
    assert_eq!(
        (
            child_report.total_bytes,
            child_report.total_files,
            child_report.skipped_links
        ),
        (0, 0, 1)
    );

    let PinnedDirOpen::Opened(pinned) = PinnedDir::open_existing_checked(&home) else {
        panic!("expected opened home");
    };
    let sub_entry = pinned
        .list_entries_with_stats()
        .unwrap()
        .into_iter()
        .find(|e| e.name == "sub")
        .unwrap();
    fs::remove_dir(home.join("sub")).unwrap();
    make_junction(tmp.path(), r"home\sub", "outside");
    let mut totals = WalkTotals::default();
    walk_pinned_entry(&pinned, &sub_entry, Path::new("sub"), 0, None, &mut totals);
    assert_eq!((totals.bytes, totals.files, totals.links), (0, 0, 1));
    drop(pinned);

    let _ = fs::remove_dir(&root_junc);
    let _ = fs::remove_dir(home.join("child-junc"));
    let _ = fs::remove_dir(home.join("sub"));
}
