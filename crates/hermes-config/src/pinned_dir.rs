//! Read-only, handle-pinned, no-follow directory inspection.
//!
//! Opens existing directories without creating them or changing permissions,
//! and opens child directories, `.lock` files, and candidate regular files
//! strictly relative to the pinned directory handle so pathname swaps cannot
//! redirect inspection.

use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::time::SystemTime;

/// Entry kind observed without following symlinks or reparse points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinnedEntryKind {
    RegularFile,
    Directory,
    Other,
}

/// One entry listed from a [`PinnedDir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedDirEntry {
    pub name: OsString,
    pub kind: PinnedEntryKind,
}

/// Entry metadata observed without following symlinks or reparse points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedEntryStat {
    pub name: OsString,
    pub kind: PinnedEntryKind,
    pub is_link: bool,
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// Result of opening a directory without following symlinks or reparse points.
pub enum PinnedDirOpen {
    Opened(PinnedDir),
    Missing,
    Link,
    Other(io::Error),
}

fn validate_single_os_name(name: &OsStr) -> io::Result<()> {
    let bytes = name.as_encoded_bytes();
    let invalid = bytes.is_empty()
        || bytes == b"."
        || bytes == b".."
        || bytes.iter().any(|&b| matches!(b, b'/' | b'\\' | 0));
    if invalid {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "pinned child name must be a single path component",
        ));
    }
    Ok(())
}

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as imp;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

pub use imp::PinnedDir;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_dir_inspects_existing_entries_without_creating_or_following_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist");
        assert!(PinnedDir::open_existing(&missing).unwrap().is_none());
        assert!(!missing.exists());

        let file_path = tmp.path().join("not-a-dir");
        std::fs::write(&file_path, b"hi").unwrap();
        assert!(PinnedDir::open_existing(&file_path).is_err());

        let root = PinnedDir::open_existing(tmp.path()).unwrap().unwrap();
        assert!(root.open_child_dir("missing").unwrap().is_none());
        assert!(root.open_child_dir("../escape").is_err());
        assert!(root.open_child_dir("not-a-dir").is_err());
        assert!(root.lock_existing_regular_file(".lock").unwrap().is_none());
        assert!(!tmp.path().join(".lock").exists());

        std::fs::write(tmp.path().join(".lock"), b"").unwrap();
        let lock = root.lock_existing_regular_file(".lock").unwrap().unwrap();
        drop(lock);

        let child_dir = tmp.path().join("sub");
        std::fs::create_dir(&child_dir).unwrap();
        assert!(root.lock_existing_regular_file("sub").is_err());
        assert!(root.read_regular_file("sub").is_err());
        assert!(root.read_regular_file("missing").is_err());
        assert_eq!(root.read_regular_file("not-a-dir").unwrap(), b"hi");
        assert!(root.open_child_dir("sub").unwrap().is_some());

        let (e1, e2) = std::thread::scope(|s| {
            let t1 = s.spawn(|| root.list_entries().unwrap());
            let t2 = s.spawn(|| root.list_entries().unwrap());
            (t1.join().unwrap(), t2.join().unwrap())
        });
        for entries in [e1, e2] {
            assert!(entries
                .iter()
                .any(|e| e.name == "sub" && e.kind == PinnedEntryKind::Directory));
            assert!(entries
                .iter()
                .any(|e| e.name == "not-a-dir" && e.kind == PinnedEntryKind::RegularFile));
        }
    }

    #[test]
    fn pinned_dir_checked_open_and_stats_cover_all_outcomes() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(matches!(
            PinnedDir::open_existing_checked(&tmp.path().join("missing")),
            PinnedDirOpen::Missing
        ));
        let file_path = tmp.path().join("file.txt");
        std::fs::write(&file_path, b"hi").unwrap();
        assert!(matches!(
            PinnedDir::open_existing_checked(&file_path),
            PinnedDirOpen::Other(_)
        ));
        std::fs::create_dir(tmp.path().join("sub")).unwrap();

        let mut opened = false;
        if let PinnedDirOpen::Opened(root) = PinnedDir::open_existing_checked(tmp.path()) {
            opened = true;
            assert!(matches!(
                root.open_child_dir_checked(OsStr::new("missing")),
                PinnedDirOpen::Missing
            ));
            assert!(matches!(
                root.open_child_dir_checked(OsStr::new("bad\0name")),
                PinnedDirOpen::Other(_)
            ));
            assert!(matches!(
                root.open_child_dir_checked(OsStr::new("file.txt")),
                PinnedDirOpen::Other(_)
            ));
            assert!(matches!(
                root.open_child_dir_checked(OsStr::new("sub")),
                PinnedDirOpen::Opened(_)
            ));
            let stats = root.list_entries_with_stats().unwrap();
            assert!(stats.iter().any(|e| {
                e.name == "file.txt" && e.len == 2 && !e.is_link && e.modified.is_some()
            }));
        }
        assert!(opened);
    }

    #[test]
    fn validate_single_os_name_rejects_empty_dots_separators_and_nul() {
        for bad in ["", ".", "..", "a/b", "a\\b", "bad\0name"] {
            let err = validate_single_os_name(OsStr::new(bad)).expect_err(bad);
            assert_eq!(err.kind(), ErrorKind::InvalidInput);
        }
        assert!(validate_single_os_name(OsStr::new("valid-file.txt")).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn pinned_dir_unix_rejects_symlinks_and_covers_fdopendir_and_readdir_errors() {
        use std::os::unix::io::IntoRawFd;

        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        assert!(PinnedDir::open_existing(&link).is_err());
        assert!(matches!(
            PinnedDir::open_existing_checked(&link),
            PinnedDirOpen::Link
        ));
        let root = PinnedDir::open_existing(tmp.path()).unwrap().unwrap();
        assert!(root.open_child_dir("link").is_err());
        assert!(matches!(
            root.open_child_dir_checked(OsStr::new("link")),
            PinnedDirOpen::Link
        ));
        assert!(root.read_regular_file("link").is_err());
        assert!(root.lock_existing_regular_file("link").is_err());
        let entries = root.list_entries_with_stats().unwrap();
        assert!(entries
            .iter()
            .any(|e| e.name == "link" && e.kind == PinnedEntryKind::Other && e.is_link));

        let raw_fd = std::fs::File::open(tmp.path()).unwrap().into_raw_fd();
        assert!(unix::RawDirGuard::from_raw(raw_fd, std::ptr::null_mut()).is_err());
        assert!(unix::finish_readdir(Vec::<PinnedEntryStat>::new(), libc::EIO).is_err());
    }
}
