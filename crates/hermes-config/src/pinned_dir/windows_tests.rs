use super::*;

fn make_junction(dir: &Path, link_rel: &str, target_rel: &str) {
    let made = std::process::Command::new("cmd")
        .current_dir(dir)
        .args(["/D", "/C", "mklink", "/J", link_rel, target_rel])
        .output()
        .unwrap();
    assert!(made.status.success());
}

fn open_dir_handle(path: &Path, flags: u32) -> File {
    OpenOptions::new()
        .access_mode(DIR_ACCESS)
        .share_mode(SHARE_ALL)
        .custom_flags(flags)
        .open(path)
        .unwrap()
}

#[test]
fn windows_pinned_dir_rejects_reparse_points_and_os_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let (base, outside) = (tmp.path().join("base"), tmp.path().join("outside"));
    std::fs::create_dir_all(&base).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(base.join("plain"), b"ok").unwrap();
    let junction = base.join("junc");
    make_junction(tmp.path(), r"base\junc", "outside");

    assert!(PinnedDir::open_existing(Path::new("bad\0path")).is_err());
    assert!(PinnedDir::open_existing(&junction).is_err());
    assert!(matches!(
        PinnedDir::open_existing_checked(&junction),
        PinnedDirOpen::Link
    ));

    std::fs::create_dir(outside.join("home")).unwrap();
    assert!(matches!(
        PinnedDir::open_existing_checked(&junction.join("home")),
        PinnedDirOpen::Link
    ));
    let root = PinnedDir::open_existing(&base).unwrap().unwrap();
    assert!(root.open_child_dir("junc").is_err());
    assert!(matches!(
        root.open_child_dir_checked(OsStr::new("junc")),
        PinnedDirOpen::Link
    ));
    assert!(root.read_regular_file("junc").is_err());
    assert!(root.lock_existing_regular_file("junc").is_err());
    let bad_name = root.open_child_dir("bad*name").err().unwrap();
    assert!(bad_name.to_string().contains("NtCreateFile failed"));

    let entries = root.list_entries_with_stats().unwrap();
    assert!(entries
        .iter()
        .any(|e| e.name == "junc" && e.kind == PinnedEntryKind::Other && e.is_link));
    drop(root);

    let junc_handle = open_dir_handle(
        &junction,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    );
    assert!(ensure_non_reparse_regular_file(&junc_handle).is_err());
    drop(junc_handle);

    let dir_handle = open_dir_handle(&outside, FILE_FLAG_BACKUP_SEMANTICS);
    assert!(ensure_non_reparse_regular_file(&dir_handle).is_err());
    drop(dir_handle);

    assert!(nt_open_result(0, null_mut()).is_err());
    assert!(finish_dir_enum(
        Vec::<PinnedDirEntry>::new(),
        io::Error::from_raw_os_error(5)
    )
    .is_err());
    std::fs::remove_dir(&junction).unwrap();
}
