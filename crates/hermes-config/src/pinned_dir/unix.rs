use super::{
    validate_single_os_name, PinnedDirEntry, PinnedDirOpen, PinnedEntryKind, PinnedEntryStat,
};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::path::Path;
use std::ptr::NonNull;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn directory_flags(mut flags: libc::c_int) -> libc::c_int {
    flags |= libc::O_DIRECTORY;
    flags |= libc::O_NOFOLLOW;
    flags |= libc::O_CLOEXEC;
    flags
}

pub struct PinnedDir {
    dir: File,
}

pub(super) struct RawDirGuard(NonNull<libc::DIR>);

impl RawDirGuard {
    pub(super) fn from_raw(dup_fd: RawFd, raw: *mut libc::DIR) -> io::Result<Self> {
        if let Some(ptr) = NonNull::new(raw) {
            return Ok(Self(ptr));
        }
        let err = io::Error::last_os_error();
        // SAFETY: `fdopendir` returned null, so `dup_fd` was not consumed.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::close(dup_fd);
        }
        Err(err)
    }
}

impl Drop for RawDirGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid owned `DIR*` returned by `fdopendir`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::closedir(self.0.as_ptr());
        }
    }
}

fn ensure_regular_file(file: &File) -> io::Result<()> {
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "pinned target is not a regular file",
        ));
    }
    Ok(())
}

fn openat_file_os(parent: RawFd, name: &OsStr, flags: libc::c_int) -> io::Result<Option<File>> {
    validate_single_os_name(name)?;
    let cname = CString::new(name.as_bytes()).expect("validated no interior NUL");
    // SAFETY: `parent` is a live directory fd and `cname` is NUL-terminated.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let fd = unsafe { libc::openat(parent, cname.as_ptr(), flags) };
    if fd < 0 {
        let err = io::Error::last_os_error();
        return if err.kind() == ErrorKind::NotFound {
            Ok(None)
        } else {
            Err(err)
        };
    }
    // SAFETY: `fd >= 0` is a freshly opened owned descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}

fn openat_file(parent: RawFd, name: &str, flags: libc::c_int) -> io::Result<Option<File>> {
    openat_file_os(parent, OsStr::new(name), flags)
}

fn unix_mtime(st: &libc::stat) -> Option<SystemTime> {
    let secs = Duration::from_secs(st.st_mtime.unsigned_abs());
    let whole = if st.st_mtime.is_negative() {
        UNIX_EPOCH.checked_sub(secs)?
    } else {
        UNIX_EPOCH.checked_add(secs)?
    };
    // stat stores a non-negative fraction even for times before the epoch.
    whole.checked_add(Duration::from_nanos(st.st_mtime_nsec.try_into().ok()?))
}

fn stat_entry(parent: RawFd, name: &CStr) -> io::Result<PinnedEntryStat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `parent` is a valid directory fd, `name` is NUL-terminated, `st` is writable.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let rc = unsafe {
        libc::fstatat(
            parent,
            name.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    let st = (rc == 0)
        .then(|| {
            // SAFETY: `fstatat` succeeded and initialized `st`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe { st.assume_init() }
        })
        .ok_or_else(io::Error::last_os_error)?;
    let mode = st.st_mode & libc::S_IFMT;
    let (kind, is_link, len, modified) = match mode {
        libc::S_IFREG => (
            PinnedEntryKind::RegularFile,
            false,
            u64::try_from(st.st_size).unwrap_or(0),
            unix_mtime(&st),
        ),
        libc::S_IFDIR => (PinnedEntryKind::Directory, false, 0, None),
        _ => (PinnedEntryKind::Other, mode == libc::S_IFLNK, 0, None),
    };
    Ok(PinnedEntryStat {
        name: OsString::from_vec(name.to_bytes().to_vec()),
        kind,
        is_link,
        len,
        modified,
    })
}

fn read_errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn clear_errno() {
    #[cfg(target_os = "linux")]
    // SAFETY: `__errno_location` returns the thread-local errno pointer on Linux.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        *libc::__errno_location() = 0;
    }
    #[cfg(target_os = "macos")]
    // SAFETY: `__error` returns the thread-local errno pointer on macOS.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        *libc::__error() = 0;
    }
}

pub(super) fn finish_readdir<T>(entries: Vec<T>, err_code: i32) -> io::Result<Vec<T>> {
    if err_code == 0 {
        Ok(entries)
    } else {
        Err(io::Error::from_raw_os_error(err_code))
    }
}

fn open_raw_dir(parent: RawFd) -> io::Result<RawDirGuard> {
    // Independent open file descriptions keep concurrent readdir offsets separate.
    // SAFETY: `parent` is a valid directory fd and `c"."` is NUL-terminated.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let dup_fd = unsafe { libc::openat(parent, c".".as_ptr(), directory_flags(libc::O_RDONLY)) };
    let dup_fd = (dup_fd >= 0)
        .then_some(dup_fd)
        .ok_or_else(io::Error::last_os_error)?;
    // SAFETY: `dup_fd` is an owned descriptor passed to `fdopendir`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let raw = unsafe { libc::fdopendir(dup_fd) };
    RawDirGuard::from_raw(dup_fd, raw)
}

fn collect_entry(
    entries: &mut Vec<PinnedEntryStat>,
    entry: io::Result<PinnedEntryStat>,
) -> io::Result<()> {
    match entry {
        Ok(stat) => entries.push(stat),
        // A rotating log or SQLite sidecar can vanish between readdir and fstatat.
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    Ok(())
}

impl PinnedDir {
    pub fn open_existing(path: &Path) -> io::Result<Option<Self>> {
        let flags = directory_flags(0);
        match OpenOptions::new().read(true).custom_flags(flags).open(path) {
            Ok(dir) => Ok(Some(Self { dir })),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub fn open_child_dir(&self, name: &str) -> io::Result<Option<Self>> {
        self.open_child_dir_os(OsStr::new(name))
    }

    fn open_child_dir_os(&self, name: &OsStr) -> io::Result<Option<Self>> {
        let flags = directory_flags(libc::O_RDONLY);
        let Some(dir) = openat_file_os(self.dir.as_raw_fd(), name, flags)? else {
            return Ok(None);
        };
        Ok(Some(Self { dir }))
    }

    pub fn open_child_dir_checked(&self, name: &OsStr) -> PinnedDirOpen {
        match self.open_child_dir_os(name) {
            Ok(Some(dir)) => PinnedDirOpen::Opened(dir),
            Ok(None) => PinnedDirOpen::Missing,
            Err(err) if err.kind() == ErrorKind::InvalidInput => PinnedDirOpen::Other(err),
            Err(err) => self.classify_child_open_error(name, err),
        }
    }

    fn classify_child_open_error(&self, name: &OsStr, err: io::Error) -> PinnedDirOpen {
        if err.raw_os_error() == Some(libc::ELOOP) || self.child_is_symlink(name) {
            return PinnedDirOpen::Link;
        }
        PinnedDirOpen::Other(err)
    }

    fn child_is_symlink(&self, name: &OsStr) -> bool {
        let Ok(cname) = CString::new(name.as_bytes()) else {
            return false;
        };
        stat_entry(self.dir.as_raw_fd(), &cname).is_ok_and(|s| s.is_link)
    }

    pub fn lock_existing_regular_file(&self, name: &str) -> io::Result<Option<File>> {
        let flags = libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        let Some(file) = openat_file(self.dir.as_raw_fd(), name, flags)? else {
            return Ok(None);
        };
        ensure_regular_file(&file)?;
        file.lock()?;
        Ok(Some(file))
    }

    pub fn list_entries(&self) -> io::Result<Vec<PinnedDirEntry>> {
        Ok(self
            .list_entries_with_stats()?
            .into_iter()
            .map(|e| PinnedDirEntry {
                name: e.name,
                kind: e.kind,
            })
            .collect())
    }

    pub fn list_entries_with_stats(&self) -> io::Result<Vec<PinnedEntryStat>> {
        let guard = open_raw_dir(self.dir.as_raw_fd())?;
        let mut entries = Vec::new();
        loop {
            clear_errno();
            // SAFETY: `guard.0` is an exclusively owned `DIR*`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let ent = unsafe { libc::readdir(guard.0.as_ptr()) };
            if ent.is_null() {
                return finish_readdir(entries, read_errno());
            }
            // SAFETY: `d_name` is a NUL-terminated entry name inside the returned `dirent`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let cname = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
            let bytes = cname.to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            collect_entry(&mut entries, stat_entry(self.dir.as_raw_fd(), cname))?;
        }
    }

    pub fn read_regular_file(&self, name: &str) -> io::Result<Vec<u8>> {
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        let mut file = openat_file(self.dir.as_raw_fd(), name, flags)?
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "entry disappeared"))?;
        ensure_regular_file(&file)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_flags_preserve_existing_options() {
        let flags = directory_flags(libc::O_NONBLOCK);
        assert_eq!(
            flags,
            libc::O_NONBLOCK | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC
        );
        assert_eq!(directory_flags(flags), flags);
    }

    #[test]
    fn invalid_component_cannot_be_classified_as_a_link() {
        let root = tempfile::tempdir().unwrap();
        let dir = PinnedDir::open_existing(root.path()).unwrap().unwrap();
        assert!(!dir.child_is_symlink(OsStr::new("bad\0name")));
    }

    #[test]
    fn disappearing_file_preserves_siblings_but_other_stat_errors_propagate() {
        let root = tempfile::tempdir().unwrap();
        let dir = File::open(root.path()).unwrap();
        let mut entries = Vec::new();
        for name in [c"first", c"vanished", c"last"] {
            if name != c"vanished" {
                std::fs::write(root.path().join(name.to_str().unwrap()), b"test").unwrap();
            }
            collect_entry(&mut entries, stat_entry(dir.as_raw_fd(), name)).unwrap();
        }
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "first");
        assert_eq!(entries[1].name, "last");
        let err = collect_entry(&mut entries, Err(ErrorKind::PermissionDenied.into())).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    }
}
