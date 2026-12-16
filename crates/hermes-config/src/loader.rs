//! Configuration loading from YAML, JSON, and environment variables.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

// Re-export ConfigError for convenience
pub use hermes_core::ConfigError;

use crate::config::{
    DisplayConfig, GatewayConfig, ProxyConfig, TerminalBackendType, TerminalConfig,
    TerminalHomeMode, VertexConfig, WebConfig,
};
use crate::merge::{config_as_json, deep_merge, merge_configs};
use crate::paths;

const MANAGED_SCOPE_ENV: &str = "HERMES_MANAGED_DIR";
#[cfg(not(test))]
const DEFAULT_MANAGED_SCOPE_DIR: &str = "/etc/hermes";

// ---------------------------------------------------------------------------
// ConfigError conversion helpers
// ---------------------------------------------------------------------------

/// Helper function to convert serde_yaml::Error to ConfigError (avoids orphan rule).
fn yaml_to_config_error(e: serde_yaml::Error) -> ConfigError {
    ConfigError::ParseError(e.to_string())
}

/// Helper function to convert serde_json::Error to ConfigError (avoids orphan rule).
fn json_to_config_error(e: serde_json::Error) -> ConfigError {
    ConfigError::ParseError(e.to_string())
}

/// Helper function to convert std::io::Error to ConfigError (avoids orphan rule).
fn io_to_config_error(e: std::io::Error) -> ConfigError {
    ConfigError::ParseError(e.to_string())
}

static ATOMIC_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn target_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn atomic_temp_path(path: &Path) -> Result<PathBuf, ConfigError> {
    let parent = target_parent(path);
    let file_name = path.file_name().ok_or_else(|| {
        ConfigError::ParseError(format!("invalid config path: {}", path.display()))
    })?;
    let nonce = ATOMIC_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(file_name);
    temp_name.push(format!(".tmp.{}.{}", std::process::id(), nonce));
    Ok(parent.join(temp_name))
}

/// The file an atomic write to `path` must replace.
///
/// Renaming onto a symlink replaces the link and leaves its target stale, so a
/// link is followed to the file it names, whether or not that file exists yet.
pub fn resolve_symlink_target(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    // Linux follows at most 40 links, so the 41st read must find the file. A
    // longer chain is a loop, and the write then replaces the first link, as a
    // plain rename would.
    for _ in 0..=40 {
        let Ok(target) = std::fs::read_link(&current) else {
            return current;
        };
        // A relative target is resolved against the link's folder.
        current = current.parent().unwrap_or(Path::new("")).join(target);
    }
    path.to_path_buf()
}

/// `resolve_symlink_target` for a credential write, which must not create
/// the folder a link names: an error when `path` links to a file whose
/// folder is missing, as when the link points into a file system that is not
/// mounted. Creating the folder would put the credential on the file system
/// below the mount point. A path that is not a link is returned as it is.
///
/// shortcut: a link to a file directly in an unmounted mount point passes,
/// as that folder exists on the file system below; telling it apart needs
/// the mount table.
pub fn resolve_credential_link_target(path: &Path) -> std::io::Result<PathBuf> {
    let target = resolve_symlink_target(path);
    if target != path {
        let folder = target_parent(&target);
        if !folder.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "{} links to {}, whose folder does not exist",
                    path.display(),
                    target.display()
                ),
            ));
        }
    }
    Ok(target)
}

#[derive(Clone, Copy)]
enum AtomicWriteMode<'a> {
    PreserveExisting,
    OwnerOnly,
    NoFollowExisting {
        identity: Option<crate::FileIdentity>,
        profile: Option<&'a str>,
    },
}

impl AtomicWriteMode<'_> {
    fn private_temp(self) -> bool {
        match self {
            Self::OwnerOnly => true,
            Self::PreserveExisting => false,
            Self::NoFollowExisting { profile, .. } => {
                #[cfg(unix)]
                let private = profile.is_some() && config_chmod_enabled();
                #[cfg(not(unix))]
                let private = profile.is_some();
                private
            }
        }
    }

    fn check_profile_bytes(self, path: &Path, mut file: &std::fs::File) -> Result<(), ConfigError> {
        use std::io::{Read, Seek};
        // An editor outside the profile lock can write in place whilst the
        // new file is syncing. Recheck the bytes before the final path checks.
        // Such a writer can still race the last check and the rename.
        if let Self::NoFollowExisting {
            profile: Some(original),
            ..
        } = self
        {
            file.rewind().map_err(io_to_config_error)?;
            let mut current = Vec::with_capacity(original.len());
            file.take(original.len() as u64 + 1)
                .read_to_end(&mut current)
                .map_err(io_to_config_error)?;
            if current != original.as_bytes() {
                return Err(ConfigError::MergeConflict(format!(
                    "{} changed during the update",
                    path.display()
                )));
            }
        }
        Ok(())
    }
}

/// Atomically write bytes to a path by writing a sibling temp file then renaming.
///
/// A symlinked `path` keeps its link: the temp file is staged beside the
/// link's target, on the target's filesystem, and renamed over the target.
///
/// A rewritten file keeps its access: on Unix the temp file is created with
/// the existing file's permission bits, set again past the umask before any
/// bytes are written (the owner
/// becomes the writer; where the filesystem refuses the change, the file gets
/// the default mode, as before); on Windows the replacement keeps the
/// existing file's DACL.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    atomic_write_bytes_with_mode(path, bytes, AtomicWriteMode::PreserveExisting, None)
}

/// Refuses to overwrite an existing regular file that has another hard link
/// (and on Unix is accessible beyond its owner), matching
/// `atomic_write_owner_only`'s hard-link guard.
pub fn check_owner_only_hard_links(path: &Path, target: &Path) -> std::io::Result<()> {
    // Another account can hard-link a Unix file it cannot read, and a
    // file already 0600 shows nothing under its other names.
    #[cfg(unix)]
    let exposed = |meta: &std::fs::Metadata| {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o077 != 0
    };
    #[cfg(not(unix))]
    let exposed = |_: &std::fs::Metadata| true;
    if let Some(links) = crate::file_identity(target)
        .map(|id| id.links)
        // A folder's link count counts its subfolders, not other names for it.
        .filter(|&n| {
            n > 1 && std::fs::metadata(target).is_ok_and(|meta| meta.is_file() && exposed(&meta))
        })
    {
        return Err(std::io::Error::other(format!(
            "{} has {links} hard links, so the others would keep the old content and access; not writing it",
            path.display()
        )));
    }
    Ok(())
}

/// Atomically write private bytes to `path`, keeping a symlinked store linked
/// whilst refusing a link whose target folder is missing. The file is
/// owner-only from creation (`0o600` on Unix; on Windows the DACL of
/// [`crate::owner_only`]), and a looser file it replaces, or a link's target,
/// ends owner-only too. A file with more than one hard link is refused, not
/// rewritten: a new file renamed over one name would leave the old content,
/// with its old access, under the others. On Unix a file already `0o600` is
/// rewritten all the same, as its other names show nothing to anyone else and
/// another account can hard-link a file it cannot read.
pub fn atomic_write_owner_only(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    atomic_write_bytes_with_mode(path, bytes, AtomicWriteMode::OwnerOnly, None)
}

/// Atomically write bytes to `path` without following a leaf symlink. When
/// `expected_existing` is `Some`, also requires the file at `path` to still be
/// the one that read opened when the write last checks it.
///
/// The replacement keeps the replaced file's Unix mode bits or Windows DACL;
/// as with any rename, a Unix owner, POSIX ACLs and extended attributes are
/// not carried over and a hard link is split. A swap between the last check
/// and the rename is still written over: the rename never follows a link, so
/// that loses the swapped-in file's update but writes nowhere else.
pub fn atomic_write_bytes_no_follow(
    path: &Path,
    bytes: &[u8],
    expected_existing: Option<NoFollowRead>,
) -> Result<(), ConfigError> {
    let (identity, open) = expected_existing
        .map(|read| (read.identity, read.open))
        .unzip();
    atomic_write_bytes_with_mode(
        path,
        bytes,
        AtomicWriteMode::NoFollowExisting {
            identity,
            profile: None,
        },
        open,
    )
}

/// Remove the file `read` opened, and no other. On Unix, all staging and
/// unlink operations are anchored to directory file descriptors (`openat` /
/// `mkdirat` / `renameat` / `fstatat` / `unlinkat`) inside a verified `0700`
/// staging directory owned by the effective user. On Windows, `path` is opened
/// directly without following reparse points, verified by handle identity, and
/// atomically marked delete-on-close via `SetFileInformationByHandle`.
#[cfg(unix)]
pub fn remove_file_no_follow(path: &Path, read: NoFollowRead) -> Result<(), ConfigError> {
    unix_remove::remove_file_no_follow(path, read)
}

#[cfg(windows)]
fn set_delete_disposition_with(
    mut set_info: impl FnMut(i32, *const std::ffi::c_void, u32) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{
        ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FileDispositionInfo, FileDispositionInfoEx, FILE_DISPOSITION_FLAG_DELETE,
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    };
    let ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    let err = match set_info(
        FileDispositionInfoEx,
        (&raw const ex).cast(),
        std::mem::size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
    ) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };
    let unsupported = matches!(
        err.raw_os_error().map(|code| code as u32),
        Some(ERROR_INVALID_FUNCTION | ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED)
    );
    if !unsupported {
        return Err(err);
    }
    let legacy = FILE_DISPOSITION_INFO { DeleteFile: true };
    set_info(
        FileDispositionInfo,
        (&raw const legacy).cast(),
        std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
    )
}

#[cfg(windows)]
fn set_delete_disposition(handle: std::os::windows::io::RawHandle) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::SetFileInformationByHandle;
    set_delete_disposition_with(|class, ptr, size| {
        // SAFETY: `handle` is open with `DELETE` access and `ptr` is valid for `size` bytes.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { SetFileInformationByHandle(handle, class, ptr, size) } != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
}

#[cfg(windows)]
pub fn remove_file_no_follow(path: &Path, read: NoFollowRead) -> Result<(), ConfigError> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    };
    let handle = std::fs::OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(io_to_config_error)?;
    let same = crate::file_identity::file_identity_and_kind_from_file(&handle).is_some_and(
        |(id, kind)| kind != crate::file_identity::HandleKind::LinkOrDir && id == read.identity,
    ) && crate::file_identity_from_file(&read.open) == Some(read.identity);
    drop(read.open);
    if !same {
        return Err(ConfigError::ParseError(format!(
            "target file changed concurrently at {}; not removing it",
            path.display()
        )));
    }
    set_delete_disposition(handle.as_raw_handle()).map_err(io_to_config_error)
}

#[cfg(unix)]
mod unix_remove {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;

    struct StageDirGuard<'a> {
        parent_fd: RawFd,
        name: &'a CStr,
        armed: bool,
    }

    impl Drop for StageDirGuard<'_> {
        fn drop(&mut self) {
            if self.armed {
                // SAFETY: `parent_fd` outlives this guard and `name` is a valid C string.
                // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                unsafe {
                    libc::unlinkat(self.parent_fd, self.name.as_ptr(), libc::AT_REMOVEDIR);
                }
            }
        }
    }

    struct StageCtx<'a> {
        parent_fd: RawFd,
        stage_fd: RawFd,
        name: &'a CStr,
        aside: &'a Path,
    }

    pub(super) struct StageOps<R, U> {
        pub(super) rename: R,
        pub(super) remove: U,
    }

    pub(super) fn c_bytes(bytes: &[u8]) -> Result<CString, ConfigError> {
        CString::new(bytes).map_err(|_| ConfigError::ParseError("path contains NUL byte".into()))
    }

    pub(super) fn cvt_rc(rc: libc::c_int) -> std::io::Result<()> {
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    pub(super) fn cvt_fd(raw: libc::c_int) -> std::io::Result<OwnedFd> {
        if raw >= 0 {
            // SAFETY: `raw` is a newly opened non-negative file descriptor.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            Ok(unsafe { OwnedFd::from_raw_fd(raw) })
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    pub(super) fn check_parent_stat(uid: u32, euid: u32, mode: u32) -> Result<(), ConfigError> {
        let sticky = (mode & 0o1000) != 0;
        let owned = uid == euid || (sticky && uid == 0);
        let safe_write = (mode & 0o022) == 0 || sticky;
        if owned && safe_write {
            return Ok(());
        }
        Err(ConfigError::ParseError(
            "parent directory is shared or untrusted; refusing staged removal".into(),
        ))
    }

    pub(super) fn check_stage_stat(uid: u32, euid: u32, mode: u32) -> Result<(), ConfigError> {
        if uid == euid && (mode & 0o777) == 0o700 {
            return Ok(());
        }
        Err(ConfigError::ParseError(
            "private staging directory failed ownership or mode verification".into(),
        ))
    }

    fn zeroed_stat() -> libc::stat {
        // SAFETY: `libc::stat` is a plain C struct where all-zero bytes are valid.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { std::mem::zeroed() }
    }

    fn current_euid() -> u32 {
        // SAFETY: `geteuid` has no preconditions.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { libc::geteuid() }
    }

    // `libc::stat` field widths vary across Unix targets (`u32`/`u64` on Linux vs `u16`/`i32` on macOS).
    #[allow(clippy::useless_conversion, clippy::unnecessary_cast)]
    fn fstatat_regular_id(dir_fd: RawFd, name: &CStr) -> Option<(u64, u64)> {
        let mut st = zeroed_stat();
        // SAFETY: `dir_fd` is open, `name` is a valid C string, `st` is a valid out pointer.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { libc::fstatat(dir_fd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0
        {
            return None;
        }
        let mode = u32::from(st.st_mode);
        if (mode & u32::from(libc::S_IFMT)) != u32::from(libc::S_IFREG) {
            return None;
        }
        Some((st.st_dev as u64, st.st_ino as u64))
    }

    fn parent_open_flags() -> libc::c_int {
        let base = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        #[cfg(target_os = "linux")]
        return libc::O_PATH | base;
        #[cfg(any(
            target_os = "macos",
            target_os = "freebsd",
            target_os = "solaris",
            target_os = "illumos"
        ))]
        return libc::O_SEARCH | base;
        #[cfg(not(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "freebsd",
            target_os = "solaris",
            target_os = "illumos"
        )))]
        return libc::O_RDONLY | base;
    }

    #[allow(clippy::useless_conversion)]
    fn open_parent_dir(path: &Path) -> Result<(OwnedFd, PathBuf, CString), ConfigError> {
        let file_name = path.file_name().ok_or_else(|| {
            ConfigError::ParseError(format!("invalid config path: {}", path.display()))
        })?;
        let c_name = c_bytes(file_name.as_bytes())?;
        let real_parent = std::fs::canonicalize(target_parent(path)).map_err(io_to_config_error)?;
        let c_parent = c_bytes(real_parent.as_os_str().as_bytes())?;
        let flags = parent_open_flags();
        // SAFETY: `c_parent` is a valid C string.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let raw_fd = unsafe { libc::open(c_parent.as_ptr(), flags) };
        let fd = cvt_fd(raw_fd).map_err(io_to_config_error)?;
        let mut st = zeroed_stat();
        // SAFETY: `fd` is open and `st` is a valid out pointer.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        cvt_rc(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) }).map_err(io_to_config_error)?;
        check_parent_stat(st.st_uid, current_euid(), u32::from(st.st_mode))?;
        Ok((fd, real_parent, c_name))
    }

    #[allow(clippy::useless_conversion)]
    fn open_verified_stage<'a>(
        parent_fd: RawFd,
        stage_name: &'a CStr,
    ) -> Result<(OwnedFd, StageDirGuard<'a>), ConfigError> {
        // SAFETY: `parent_fd` is open and `stage_name` is a valid C string.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        cvt_rc(unsafe { libc::mkdirat(parent_fd, stage_name.as_ptr(), 0o700) })
            .map_err(io_to_config_error)?;
        let guard = StageDirGuard {
            parent_fd,
            name: stage_name,
            armed: true,
        };
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `parent_fd` is open and `stage_name` is a valid C string.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let stage_fd = cvt_fd(unsafe { libc::openat(parent_fd, stage_name.as_ptr(), flags) })
            .map_err(io_to_config_error)?;
        let mut st = zeroed_stat();
        // SAFETY: `stage_fd` is open and `st` is a valid out pointer.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        cvt_rc(unsafe { libc::fstat(stage_fd.as_raw_fd(), &mut st) })
            .map_err(io_to_config_error)?;
        check_stage_stat(st.st_uid, current_euid(), u32::from(st.st_mode))?;
        Ok((stage_fd, guard))
    }

    fn restore_staged(ctx: &StageCtx<'_>, guard: &mut StageDirGuard<'_>) -> String {
        let target = c"target";
        // SAFETY: `stage_fd` and `parent_fd` are open dir FDs; `target` and `name` are valid C strings.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let linked = unsafe {
            libc::linkat(
                ctx.stage_fd,
                target.as_ptr(),
                ctx.parent_fd,
                ctx.name.as_ptr(),
                0,
            )
        };
        // SAFETY: `stage_fd` is open and `target` is a valid C string.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if linked == 0 && unsafe { libc::unlinkat(ctx.stage_fd, target.as_ptr(), 0) } == 0 {
            return String::new();
        }
        let err = std::io::Error::last_os_error();
        guard.armed = false;
        format!("; it is now at {} ({err})", ctx.aside.display())
    }

    pub(super) type RenameArgs<'a> = (RawFd, &'a CStr, RawFd, &'a CStr);

    pub(super) fn plain_renameat(
        (parent_fd, from, stage_fd, to): RenameArgs<'_>,
    ) -> std::io::Result<()> {
        // SAFETY: both FDs are open directory FDs and both names are valid C strings.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        cvt_rc(unsafe { libc::renameat(parent_fd, from.as_ptr(), stage_fd, to.as_ptr()) })
    }

    #[cfg(target_os = "linux")]
    fn sys_renameat2((parent_fd, from, stage_fd, to): RenameArgs<'_>) -> std::io::Result<()> {
        // SAFETY: both FDs are open directory FDs and both names are valid C strings.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                parent_fd,
                from.as_ptr(),
                stage_fd,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        cvt_rc(rc as libc::c_int)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn renameat2_with(
        args: RenameArgs<'_>,
        rename2: impl FnOnce(RenameArgs<'_>) -> std::io::Result<()>,
        fallback: impl FnOnce(RenameArgs<'_>) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        match rename2(args) {
            Ok(()) => Ok(()),
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(libc::ENOSYS | libc::EOPNOTSUPP | libc::EINVAL)
                ) =>
            {
                fallback(args)
            }
            Err(err) => Err(err),
        }
    }

    pub(super) fn real_renameat(
        parent_fd: RawFd,
        from: &CStr,
        stage_fd: RawFd,
        to: &CStr,
    ) -> std::io::Result<()> {
        let args = (parent_fd, from, stage_fd, to);
        #[cfg(target_os = "linux")]
        return renameat2_with(args, sys_renameat2, plain_renameat);
        #[cfg(not(target_os = "linux"))]
        plain_renameat(args)
    }

    fn real_unlinkat(stage_fd: RawFd, target: &CStr) -> std::io::Result<()> {
        // SAFETY: `stage_fd` is an open directory FD and `target` is a valid C string.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        cvt_rc(unsafe { libc::unlinkat(stage_fd, target.as_ptr(), 0) })
    }

    pub(super) fn remove_file_no_follow(
        path: &Path,
        read: NoFollowRead,
    ) -> Result<(), ConfigError> {
        let ops = StageOps {
            rename: real_renameat,
            remove: real_unlinkat,
        };
        remove_file_no_follow_with(path, read, ops)
    }

    fn concurrent_err(path: &Path, kept: &str) -> ConfigError {
        ConfigError::ParseError(format!(
            "target file changed concurrently at {}; not removing it{kept}",
            path.display()
        ))
    }

    pub(super) fn remove_file_no_follow_with<R, U>(
        path: &Path,
        read: NoFollowRead,
        ops: StageOps<R, U>,
    ) -> Result<(), ConfigError>
    where
        R: FnOnce(RawFd, &CStr, RawFd, &CStr) -> std::io::Result<()>,
        U: FnOnce(RawFd, &CStr) -> std::io::Result<()>,
    {
        let (parent_fd, real_parent, c_name) = open_parent_dir(path)?;
        let matches = |dir_fd: RawFd, name: &CStr| {
            fstatat_regular_id(dir_fd, name) == Some((read.identity.volume, read.identity.file))
                && crate::file_identity_from_file(&read.open) == Some(read.identity)
        };
        if !matches(parent_fd.as_raw_fd(), &c_name) {
            return Err(concurrent_err(path, ""));
        }
        let stage_path = atomic_temp_path(&real_parent.join(path.file_name().unwrap_or_default()))?;
        let stage_name = c_bytes(stage_path.file_name().unwrap_or_default().as_bytes())?;
        let (stage_fd, mut guard) = open_verified_stage(parent_fd.as_raw_fd(), &stage_name)?;
        let target = c"target";
        (ops.rename)(parent_fd.as_raw_fd(), &c_name, stage_fd.as_raw_fd(), target)
            .map_err(io_to_config_error)?;
        let same = matches(stage_fd.as_raw_fd(), target);
        drop(read.open);
        let aside = stage_path.join("target");
        let ctx = StageCtx {
            parent_fd: parent_fd.as_raw_fd(),
            stage_fd: stage_fd.as_raw_fd(),
            name: &c_name,
            aside: &aside,
        };
        if !same {
            return Err(concurrent_err(path, &restore_staged(&ctx, &mut guard)));
        }
        (ops.remove)(stage_fd.as_raw_fd(), target).map_err(|err| {
            let kept = restore_staged(&ctx, &mut guard);
            let msg = format!("failed to remove {}: {err}{kept}", path.display());
            io_to_config_error(std::io::Error::new(err.kind(), msg))
        })
    }
}

/// A regular file read by [`read_regular_file_no_follow`].
///
/// It keeps the file open until the write's last check: a filesystem may give
/// a freed file ID to the next new file (ext4 inodes, FAT directory slots), so
/// a file swapped in after the read could otherwise carry the read file's
/// identity. A filesystem that reports reused or constant IDs for live files,
/// as some FUSE mounts do, defeats the check.
#[derive(Debug)]
pub struct NoFollowRead {
    pub content: String,
    identity: crate::FileIdentity,
    open: std::fs::File,
}

/// Read a regular UTF-8 file without following a leaf symlink. Pass the result
/// to [`atomic_write_bytes_no_follow`] to refuse a write over a swapped file.
pub fn read_regular_file_no_follow(path: &Path) -> Result<NoFollowRead, ConfigError> {
    let (_real_parent, real_path) = verify_no_follow_target(path, None, true)?;
    let (mut file, identity) = open_regular_file_no_follow(&real_path, path)?;
    let mut content = String::new();
    std::io::Read::read_to_string(&mut file, &mut content).map_err(io_to_config_error)?;
    Ok(NoFollowRead {
        content,
        identity,
        open: file,
    })
}

fn open_regular_file_no_follow(
    open_path: &Path,
    display_path: &Path,
) -> Result<(std::fs::File, crate::FileIdentity), ConfigError> {
    open_regular_file_no_follow_as(open_path, display_path, false)
}

/// As [`open_regular_file_no_follow`], also open for writing when `write`.
fn open_regular_file_no_follow_as(
    open_path: &Path,
    display_path: &Path,
    write: bool,
) -> Result<(std::fs::File, crate::FileIdentity), ConfigError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(open_path).map_err(|err| {
        #[cfg(unix)]
        if matches!(err.raw_os_error(), Some(libc::ELOOP) | Some(libc::EMLINK)) {
            return ConfigError::ParseError(format!(
                "refusing to follow symlink at {}",
                display_path.display()
            ));
        }
        io_to_config_error(err)
    })?;
    #[cfg(windows)]
    {
        let id_and_kind = crate::file_identity::file_identity_and_kind_from_file(&file);
        finalize_windows_handle(file, open_path, display_path, id_and_kind)
    }
    #[cfg(unix)]
    {
        let fmeta = file.metadata().map_err(io_to_config_error)?;
        if fmeta.file_type().is_symlink() || !fmeta.is_file() {
            return Err(ConfigError::ParseError(format!(
                "refusing non-regular file at {}",
                display_path.display()
            )));
        }
        let handle_id = crate::file_identity::file_identity_from_metadata(&fmeta);
        Ok((file, handle_id))
    }
}

#[cfg(windows)]
fn finalize_windows_handle(
    file: std::fs::File,
    open_path: &Path,
    display_path: &Path,
    id_and_kind: Option<(crate::FileIdentity, crate::file_identity::HandleKind)>,
) -> Result<(std::fs::File, crate::FileIdentity), ConfigError> {
    use crate::file_identity::HandleKind;
    let (handle_id, kind) = id_and_kind.ok_or_else(|| {
        ConfigError::ParseError(format!(
            "could not read handle identity of {}",
            display_path.display()
        ))
    })?;
    let file = match kind {
        HandleKind::LinkOrDir => {
            return Err(ConfigError::ParseError(format!(
                "refusing to follow symlink at {}",
                display_path.display()
            )))
        }
        HandleKind::Regular => file,
        // A cloud placeholder or deduplicated file redirects nowhere, but
        // only its filter can supply the content: read it through a plain
        // open of the same file.
        HandleKind::OtherReparse => {
            let plain = std::fs::File::open(open_path).map_err(io_to_config_error)?;
            verify_open_file(display_path, &plain, handle_id)?;
            plain
        }
    };
    if !file.metadata().map_err(io_to_config_error)?.is_file() {
        return Err(ConfigError::ParseError(format!(
            "refusing non-regular file at {}",
            display_path.display()
        )));
    }
    Ok((file, handle_id))
}

fn verify_no_follow_target(
    path: &Path,
    expected_existing: Option<crate::FileIdentity>,
    must_exist: bool,
) -> Result<(PathBuf, PathBuf), ConfigError> {
    check_no_follow_leaf(path, None, must_exist)?;
    let file_name = path
        .file_name()
        .ok_or_else(|| ConfigError::ParseError(format!("invalid file path: {}", path.display())))?;
    let real_parent = std::fs::canonicalize(target_parent(path)).map_err(io_to_config_error)?;
    let real_path = real_parent.join(file_name);
    check_no_follow_leaf(&real_path, expected_existing, must_exist)?;
    Ok((real_parent, real_path))
}

fn check_no_follow_leaf(
    path: &Path,
    expected_existing: Option<crate::FileIdentity>,
    must_exist: bool,
) -> Result<(), ConfigError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ConfigError::ParseError(format!(
                    "refusing to follow symlink at {}",
                    path.display()
                )));
            }
            if !meta.is_file() {
                return Err(ConfigError::ParseError(format!(
                    "refusing non-regular file at {}",
                    path.display()
                )));
            }
            if let Some(expected) = expected_existing {
                if crate::file_identity::file_identity_no_follow(path) != Some(expected) {
                    return Err(ConfigError::ParseError(format!(
                        "target file changed concurrently at {}",
                        path.display()
                    )));
                }
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && !must_exist => {
            if expected_existing.is_some() {
                Err(io_to_config_error(err))
            } else {
                Ok(())
            }
        }
        Err(err) => Err(io_to_config_error(err)),
    }
}

fn verify_open_file(
    path: &Path,
    file: &std::fs::File,
    expected: crate::FileIdentity,
) -> Result<(), ConfigError> {
    if crate::file_identity_from_file(file) != Some(expected) {
        return Err(ConfigError::ParseError(format!(
            "target file changed concurrently at {}",
            path.display()
        )));
    }
    Ok(())
}

// Recheck the pathname first and the held identity last. A move on FAT can
// leave a different file with the same ID in the original directory slot.
fn verify_publish_target(
    path: &Path,
    target: &Path,
    real_parent: &Path,
    expected_id: Option<crate::FileIdentity>,
    held: Option<&std::fs::File>,
) -> Result<(), ConfigError> {
    verify_parent_unchanged(path, real_parent)?;
    check_no_follow_leaf(target, expected_id, expected_id.is_some())?;
    if let (Some(identity), Some(file)) = (expected_id, held) {
        verify_open_file(path, file, identity)?;
    }
    Ok(())
}

fn atomic_write_bytes_with_mode(
    path: &Path,
    bytes: &[u8],
    mode: AtomicWriteMode<'_>,
    // The replaced file, held open until the last identity check.
    mut held: Option<std::fs::File>,
) -> Result<(), ConfigError> {
    let owner_only = mode.private_temp();
    let (target_buf, expected_parent, expected_id) = match mode {
        AtomicWriteMode::PreserveExisting => (resolve_symlink_target(path), None, None),
        AtomicWriteMode::OwnerOnly => {
            let resolved = resolve_credential_link_target(path).map_err(io_to_config_error)?;
            (resolved, None, None)
        }
        AtomicWriteMode::NoFollowExisting { identity, .. } => {
            let (real_parent, real_path) =
                verify_no_follow_target(path, identity, identity.is_some())?;
            (real_path, Some(real_parent), identity)
        }
    };
    let target = target_buf.as_path();
    if matches!(mode, AtomicWriteMode::OwnerOnly) {
        check_owner_only_hard_links(path, target)
            .map_err(|e| ConfigError::ParseError(e.to_string()))?;
    }
    let parent = target_parent(target);
    if expected_parent.is_none() {
        std::fs::create_dir_all(parent).map_err(io_to_config_error)?;
    }
    // A name already taken, by another writer or a crashed run whose pid and
    // counter repeat (as in a container), is left alone for a fresh one.
    let mut attempts = 0;
    let (tmp_path, mut file) = loop {
        let tmp_path = atomic_temp_path(target)?;
        let created = match mode {
            AtomicWriteMode::NoFollowExisting { .. } if owner_only => {
                create_profile_temp_file(&tmp_path, target)
            }
            _ => create_temp_file(&tmp_path, target, owner_only),
        };
        match created {
            Ok(file) => break (tmp_path, file),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && attempts < 15 => {
                attempts += 1;
            }
            Err(err) => return Err(io_to_config_error(err)),
        }
    };
    let mut written = false;

    let result = (|| -> Result<(), ConfigError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if owner_only {
                file.set_permissions(std::fs::Permissions::from_mode(0o600))
                    .map_err(io_to_config_error)?;
            } else if let Ok(existing) = std::fs::symlink_metadata(target) {
                if !existing.file_type().is_symlink() {
                    // The umask may have cleared bits the target has.
                    let existing_mode = existing.permissions().mode() & 0o777;
                    warn_keep_mode_failure(
                        file.set_permissions(std::fs::Permissions::from_mode(existing_mode)),
                        existing_mode,
                        target,
                    );
                }
            }
        }
        file.write_all(bytes).map_err(io_to_config_error)?;
        file.sync_all().map_err(io_to_config_error)?;
        drop(file);
        written = true;
        if let Some(ref real_parent) = expected_parent {
            // The rename below skips ReplaceFileW, which could follow a link,
            // so give the new file the replaced file's access list here.
            #[cfg(windows)]
            preserve_access_list(target, &tmp_path, &mut held, path)?;
            if let Some(existing) = &held {
                mode.check_profile_bytes(path, existing)?;
            }
            verify_publish_target(path, target, real_parent, expected_id, held.as_ref())?;
        }
        drop(held.take());
        // On Windows an owner-only file is renamed into place with its own
        // DACL: ReplaceFileW, or a copy, would keep the replaced file's.
        let plain_rename = expected_parent.is_some()
            || (cfg!(windows) && matches!(mode, AtomicWriteMode::OwnerOnly));
        replace_temp_file(&tmp_path, target, plain_rename)?;
        #[cfg(unix)]
        if matches!(mode, AtomicWriteMode::OwnerOnly) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o600))
                .map_err(io_to_config_error)?;
        }
        if matches!(mode, AtomicWriteMode::OwnerOnly) {
            let _ = std::fs::File::open(parent).and_then(|dir| dir.sync_all());
        }
        Ok(())
    })();

    match result {
        // A failed Windows replace can remove the target before the rename
        // fallback fails. With the target gone, the fully written temp file
        // may hold the only copy, so keep it.
        Err(err) if written && !target.exists() => Err(ConfigError::ParseError(format!(
            "{err}; {} was removed and its new content is in {}",
            target.display(),
            tmp_path.display()
        ))),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(err)
        }
        Ok(()) => Ok(()),
    }
}

/// Creates the temp file for a write to `target`. On Unix it is created with
/// `0o600` (when `owner_only`) or the existing target's permission bits (less
/// the umask), so a file staged beside a linked target never starts readable
/// by an account the target shuts out.
fn create_temp_file(
    tmp_path: &Path,
    target: &Path,
    owner_only: bool,
) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if owner_only {
            options.mode(0o600);
        } else if let Ok(existing) = std::fs::metadata(target) {
            options.mode(existing.permissions().mode() & 0o777);
        }
    }
    #[cfg(windows)]
    if owner_only {
        return crate::owner_only::create_new(tmp_path);
    }
    #[cfg(not(unix))]
    let _ = (target, owner_only);
    options.open(tmp_path)
}

/// A profile file is created owner-only. A Windows volume without access
/// lists (FAT, exFAT) is not refused, as it is for credential files.
#[cfg(windows)]
fn create_profile_temp_file(tmp_path: &Path, _target: &Path) -> std::io::Result<std::fs::File> {
    crate::owner_only::create_new_or_plain(tmp_path)
}

#[cfg(not(windows))]
fn create_profile_temp_file(tmp_path: &Path, target: &Path) -> std::io::Result<std::fs::File> {
    create_temp_file(tmp_path, target, true)
}

fn verify_parent_unchanged(path: &Path, real_parent: &Path) -> Result<(), ConfigError> {
    if std::fs::canonicalize(target_parent(path)).ok().as_deref() != Some(real_parent) {
        return Err(ConfigError::ParseError(format!(
            "parent directory changed concurrently for {}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(windows)]
fn preserve_access_list(
    target: &Path,
    tmp_path: &Path,
    held: &mut Option<std::fs::File>,
    display_path: &Path,
) -> Result<(), ConfigError> {
    let wrap = |err| {
        ConfigError::ParseError(format!(
            "could not keep the access list of {}: {err}",
            display_path.display()
        ))
    };
    if held.is_none() {
        *held = open_access_list(target).map_err(wrap)?;
    }
    if let Some(existing) = held.as_ref() {
        copy_dacl(existing, tmp_path).map_err(wrap)?;
    }
    Ok(())
}

fn replace_temp_file(tmp_path: &Path, path: &Path, plain_rename: bool) -> Result<(), ConfigError> {
    replace_temp_file_with(tmp_path, path, plain_rename, |a, b| std::fs::rename(a, b))
}

fn replace_temp_file_with(
    tmp_path: &Path,
    path: &Path,
    plain_rename: bool,
    rename_fn: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), ConfigError> {
    #[cfg(windows)]
    if !plain_rename
        && std::fs::symlink_metadata(path)
            .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_file())
        && replace_file_keeping_acl(tmp_path, path)
    {
        return Ok(());
    }
    match rename_fn(tmp_path, path) {
        Ok(()) => Ok(()),
        Err(err) if !plain_rename && is_cross_device_rename_error(&err) => {
            std::fs::copy(tmp_path, path).map_err(io_to_config_error)?;
            let _ = std::fs::remove_file(tmp_path);
            Ok(())
        }
        Err(err) => Err(ConfigError::ParseError(format!(
            "rename {} -> {}: {err}",
            tmp_path.display(),
            path.display()
        ))),
    }
}

/// Replace `path` with `tmp_path` through `ReplaceFileW`, which keeps the
/// replaced file's DACL. A rename would give the file the folder's inherited
/// ACL with the writer as owner, so a file rewritten from an elevated window
/// could become unreadable to normal runs. On failure the caller renames: if
/// `ReplaceFileW` removed the old file without moving the new one, the rename
/// finishes the job.
#[cfg(windows)]
fn replace_file_keeping_acl(tmp_path: &Path, path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (replaced, replacement) = (wide(path), wide(tmp_path));
    // SAFETY: both names are NUL-terminated UTF-16 buffers that outlive the
    // call; the backup name, exclude and reserved pointers may be null.
    unsafe {
        ReplaceFileW(
            replaced.as_ptr(),
            replacement.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        ) != 0
    }
}

/// Open the file at `path`, without following a link, only to read its access
/// list; None when there is no file. A file the writer may not read still
/// answers, so its access list is kept rather than silently replaced.
#[cfg(windows)]
fn open_access_list(path: &Path) -> std::io::Result<Option<std::fs::File>> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL};
    match std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => Ok(Some(file)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

#[cfg(windows)]
fn dacl_inheritance_flag(
    descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
) -> std::io::Result<u32> {
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorControl, PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    };
    let (mut control, mut revision) = (0u16, 0u32);
    // SAFETY: `descriptor` is a live security descriptor buffer.
    if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(if control & SE_DACL_PROTECTED != 0 {
        PROTECTED_DACL_SECURITY_INFORMATION
    } else {
        UNPROTECTED_DACL_SECURITY_INFORMATION
    })
}

/// Give the file at `to` the DACL of `from`, keeping its protection from
/// inheritance, as `ReplaceFileW` would. A volume without access lists (FAT)
/// reports a null DACL, which leaves nothing to keep.
#[cfg(windows)]
fn copy_dacl(from: &std::fs::File, to: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL, WRITE_DAC,
    };
    let target = std::fs::OpenOptions::new()
        .access_mode(WRITE_DAC | READ_CONTROL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(to)?;
    copy_dacl_between(from, &target)
}

#[cfg(windows)]
fn copy_dacl_between(from: &std::fs::File, target: &std::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
    use windows_sys::Win32::Security::Authorization::{
        GetSecurityInfo, SetSecurityInfo, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

    let mut dacl: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the handle is open for the call; the out pointers are valid and
    // the descriptor is freed below.
    let status = unsafe {
        GetSecurityInfo(
            from.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(status as i32));
    }
    let result = apply_non_null_dacl(dacl, |dacl| {
        let inheritance = dacl_inheritance_flag(descriptor)?;
        // SAFETY: the handle is open with WRITE_DAC; `dacl` points into the
        // live descriptor.
        let status = unsafe {
            SetSecurityInfo(
                target.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | inheritance,
                null_mut(),
                null_mut(),
                dacl,
                null_mut(),
            )
        };
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(status as i32))
        }
    });
    // SAFETY: GetSecurityInfo allocated the descriptor with LocalAlloc.
    unsafe { LocalFree(descriptor.cast()) };
    result
}

#[cfg(windows)]
fn apply_non_null_dacl<T>(
    dacl: *mut T,
    apply: impl FnOnce(*mut T) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if dacl.is_null() {
        return Ok(());
    }
    apply(dacl)
}

fn is_cross_device_rename_error(err: &std::io::Error) -> bool {
    let code = err.raw_os_error();
    #[cfg(unix)]
    if code == Some(18) {
        return true;
    }
    #[cfg(windows)]
    if code == Some(17) {
        return true;
    }
    false
}

#[cfg(unix)]
fn config_chmod_enabled() -> bool {
    let env_opt_out = ["HERMES_SKIP_CHMOD", "HERMES_CONTAINER"]
        .iter()
        .any(|key| std::env::var(key).is_ok_and(|value| !value.trim().is_empty()));
    !env_opt_out && !Path::new("/.dockerenv").exists()
}

#[cfg(unix)]
fn secure_config_file(path: &Path) -> Result<(), ConfigError> {
    if !config_chmod_enabled() {
        return Ok(());
    }
    use std::os::unix::fs::PermissionsExt;

    let (file, _) = open_regular_file_no_follow(path, path)?;
    let mut permissions = file.metadata().map_err(io_to_config_error)?.permissions();
    if permissions.mode() & 0o777 != 0o600 {
        permissions.set_mode(0o600);
        file.set_permissions(permissions)
            .map_err(io_to_config_error)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn secure_config_file(_path: &Path) -> Result<(), ConfigError> {
    Ok(())
}

/// Crash-safe JSON write compatible with upstream `utils.atomic_json_write`.
pub fn atomic_json_write(path: &Path, value: &serde_json::Value) -> Result<(), ConfigError> {
    let bytes = serde_json::to_vec(value).map_err(json_to_config_error)?;
    atomic_write_bytes(path, &bytes)
}

/// Crash-safe pretty JSON write for user-facing state files.
pub fn atomic_json_write_pretty(path: &Path, value: &serde_json::Value) -> Result<(), ConfigError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(json_to_config_error)?;
    atomic_write_bytes(path, &bytes)
}

/// Crash-safe YAML write with optional trailing content, matching Python setup helpers.
pub fn atomic_yaml_write(
    path: &Path,
    value: &serde_yaml::Value,
    extra_content: Option<&str>,
) -> Result<(), ConfigError> {
    let mut yaml = serde_yaml::to_string(value)
        .map(|yaml| normalize_yaml_sequence_indent(&yaml))
        .map_err(yaml_to_config_error)?;
    if let Some(extra) = extra_content {
        yaml.push_str(extra);
    }
    atomic_write_bytes(path, yaml.as_bytes())
}

/// Indents each block sequence two spaces under the key that owns it, the
/// style of the Python setup helpers; serde_yaml writes it at the key's column.
/// Block scalar content moves with its key and is never read as structure.
fn normalize_yaml_sequence_indent(yaml: &str) -> String {
    let mut out = String::with_capacity(yaml.len());
    // (dash column as serde_yaml wrote it, spaces added to that sequence's lines)
    let mut shifts: Vec<(usize, usize)> = Vec::new();
    // Column of a key whose value starts on the next line.
    let mut open_key: Option<usize> = None;
    // Indent of the line that opened the block scalar being read.
    let mut block_scalar: Option<usize> = None;
    for line in yaml.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let in_block = block_scalar.is_some_and(|opener| trimmed.is_empty() || indent > opener);
        if !in_block && !trimmed.is_empty() {
            block_scalar = None;
            let item = trimmed == "-" || trimmed.starts_with("- ");
            while shifts
                .last()
                .is_some_and(|&(dash, _)| indent < dash || (indent == dash && !item))
            {
                shifts.pop();
            }
            if item && open_key == Some(indent) {
                let base = shifts.last().map_or(0, |&(_, shift)| shift);
                shifts.push((indent, base + 2));
            }
            open_key = trimmed
                .ends_with(':')
                .then(|| indent + dash_prefix_width(trimmed));
            if opens_block_scalar(trimmed) {
                block_scalar = Some(indent);
            }
        }
        if !trimmed.is_empty() {
            out.push_str(&" ".repeat(shifts.last().map_or(0, |&(_, shift)| shift)));
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Width of the `- ` markers that open a line, so `- - key:` puts its key at 4.
fn dash_prefix_width(trimmed: &str) -> usize {
    let mut rest = trimmed;
    let mut width = 0;
    while let Some(tail) = rest.strip_prefix("- ") {
        rest = tail;
        width += 2;
    }
    width
}

/// Whether a line ends in a block scalar header such as `key: |`, `- >-` or
/// `key: !tag |`.
fn opens_block_scalar(trimmed: &str) -> bool {
    let Some((head, header)) = trimmed.rsplit_once(' ') else {
        return false;
    };
    let head = match head.rsplit_once(' ') {
        Some((before, tag)) if tag.starts_with('!') => before,
        _ => head,
    };
    let mut chars = header.chars();
    // A key, or sequence indicators alone: `text- |` is a plain value.
    (head.ends_with(':') || head.split(' ').all(|part| part == "-"))
        && matches!(chars.next(), Some('|' | '>'))
        && chars.all(|c| c.is_ascii_digit() || c == '+' || c == '-')
}

// ---------------------------------------------------------------------------
// load_dotenv
// ---------------------------------------------------------------------------

/// Load user and project dotenv files into the process environment.
///
/// Behavior mirrors Python parity:
/// - `$HERMES_HOME/.env` overrides stale shell-exported values.
/// - `./.env` is sanitized and loaded as a fallback source.
/// - When user env exists, project env only fills missing keys.
/// - No file sets a [`STARTUP_ONLY_ENV`] key.
pub fn load_dotenv() {
    load_dotenv_in(&paths::hermes_home());
}

/// [`load_dotenv`] with `home`'s `.env` as the user env file.
fn load_dotenv_in(home: &Path) {
    let env_file = home.join(".env");
    let project_env = std::env::current_dir().ok().map(|p| p.join(".env"));

    if env_file.exists() {
        sanitize_env_file_if_needed(&env_file);
        // User env should override stale shell exports.
        load_dotenv_file(&env_file, true);
    }

    if let Some(project_env) = project_env.filter(|p| p.exists()) {
        sanitize_env_file_if_needed(&project_env);
        // Project env only fills gaps when user env exists; otherwise it can override.
        load_dotenv_file(&project_env, !env_file.exists());
    }

    if let Some(managed_env) = managed_scope_dir()
        .map(|dir| dir.join(".env"))
        .filter(|path| path.exists())
    {
        // Administrator-pinned env always wins over shell/user/project dotenv.
        load_dotenv_file(&managed_env, true);
    }
}

/// Switches only the environment Hermes starts with may set: no `.env` file
/// sets, changes or clears them.
pub const STARTUP_ONLY_ENV: &[&str] = &[REQUIRE_RECORDED_PLUGINS_ENV];
/// Makes plugin discovery load only recorded plugins whose files match.
pub const REQUIRE_RECORDED_PLUGINS_ENV: &str = "HERMES_REQUIRE_RECORDED_PLUGINS";

/// `.env` assignments in `contents`, without the [`STARTUP_ONLY_ENV`] keys in
/// any letter case where variable names ignore it. Each dropped key is
/// logged as a warning.
fn dotenv_assignments(contents: &str) -> impl Iterator<Item = (&str, &str)> {
    contents
        .lines()
        .filter_map(dotenv_assignment)
        .filter(|(key, _)| {
            let startup_only = startup_only_on(key, cfg!(windows));
            if startup_only {
                tracing::warn!("{key} in a .env file is ignored: only the environment Hermes starts with sets it");
            }
            !startup_only
        })
}

/// Whether `key` names a [`STARTUP_ONLY_ENV`] switch, comparing as a platform
/// whose variable names ignore case does when `ignores_case`.
fn startup_only_on(key: &str, ignores_case: bool) -> bool {
    STARTUP_ONLY_ENV.contains(&env_name_key_on(key, ignores_case).as_str())
}

fn load_dotenv_file(path: &Path, override_existing: bool) {
    let contents = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return,
    };

    for (key, value) in dotenv_assignments(&contents) {
        let value = strip_quotes(value.trim());
        if override_existing || std::env::var(key).is_err() {
            // SAFETY: called during startup/config loading.
            unsafe { std::env::set_var(key, value) };
        }
    }
}

/// Split a `.env` line into its trimmed key and raw value. Blank lines,
/// comments and lines without a key give `None`. A leading `export `, as
/// shell files write it, is dropped, as python-dotenv does.
pub fn dotenv_assignment(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if trimmed.starts_with('#') {
        return None;
    }
    let assignment = trimmed
        .strip_prefix("export")
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .map_or(trimmed, str::trim_start);
    let (key, value) = assignment.split_once('=')?;
    let key = key.trim();
    (!key.is_empty()).then_some((key, value))
}

fn sanitize_env_file_if_needed(path: &Path) {
    let Ok(original) = std::fs::read_to_string(path) else {
        return;
    };
    let sanitized = sanitize_env_lines(&original);
    if sanitized != original {
        let _ = atomic_write_bytes(path, sanitized.as_bytes());
    }
}

/// Apply the startup assignment repairs in memory without writing to the profile.
pub fn sanitize_env_lines(contents: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in contents.lines() {
        out.extend(split_concatenated_assignments(line));
    }
    let mut sanitized = out.join("\n");
    if contents.ends_with('\n') {
        sanitized.push('\n');
    }
    sanitized
}

fn split_concatenated_assignments(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return vec![line.to_string()];
    }

    let mut segments = Vec::new();
    let mut current = trimmed.to_string();
    loop {
        let Some((key, value)) = current.split_once('=') else {
            segments.push(current);
            break;
        };
        let key = key.trim();
        if key.is_empty() {
            segments.push(current);
            break;
        }
        if let Some(split_idx) = find_embedded_assignment_start(value) {
            let left = value[..split_idx].trim_end();
            segments.push(format!("{key}={left}"));
            current = value[split_idx..].trim_start().to_string();
            continue;
        }
        segments.push(format!("{key}={}", value.trim()));
        break;
    }
    segments
}

fn find_embedded_assignment_start(value: &str) -> Option<usize> {
    let bytes = value.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_uppercase() {
            let mut j = i + 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit() || bytes[j] == b'_')
            {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                let key = &value[i..j];
                if key.len() >= 4 && key.contains('_') {
                    return Some(i);
                }
            }
        }
        i += 1;
    }
    None
}

/// `s` without one pair of matching surrounding quotes, as a `.env` value is read.
pub fn strip_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn env_truthy(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Whether this run ignores the user's config files (`--ignore-user-config`).
pub fn user_config_ignored() -> bool {
    env_truthy("HERMES_IGNORE_USER_CONFIG")
}

/// Whether the most recent [`load_config`] in this process skipped the managed scope's
/// `config.yaml`: one it could not read, parse, take as a mapping or convert, or whose overlay
/// did not deserialise or validate. A missing file, or one naming nothing, is not skipped.
static MANAGED_CONFIG_SKIPPED: AtomicBool = AtomicBool::new(false);

/// [`MANAGED_CONFIG_SKIPPED`].
pub fn managed_config_skipped() -> bool {
    MANAGED_CONFIG_SKIPPED.load(Ordering::Relaxed)
}

/// Return the active managed-scope directory, if configured.
///
/// Python Hermes treats `$HERMES_MANAGED_DIR` as an optional administrator
/// overlay and falls back to `/etc/hermes` in production. Unit tests skip the
/// default path so a developer machine's real managed install cannot leak into
/// deterministic tests.
pub fn managed_scope_dir() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(MANAGED_SCOPE_ENV)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty() && path.is_dir())
    {
        return Some(path);
    }

    #[cfg(not(test))]
    {
        let path = PathBuf::from(DEFAULT_MANAGED_SCOPE_DIR);
        path.is_dir().then_some(path)
    }

    #[cfg(test)]
    None
}

/// Read the named file directly, even when runtime settings ignore the user layer.
fn read_config_document(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("Failed to read {}: {err}", path.display())),
    }
}

/// Parsing a YAML mapping here also detects duplicate keys. Blank and
/// comment-only documents, like explicit nulls, have no settings.
fn config_mapping(path: &Path, text: &str) -> Result<Option<serde_yaml::Mapping>, String> {
    match serde_yaml::from_str(text) {
        Ok(serde_yaml::Value::Mapping(map)) => {
            // YAML distinguishes e.g. 16 from '16'. The runtime reads both
            // as the same string key, so check that view before a value is lost.
            serde_yaml::from_str::<crate::managed_policy::schema::NoDupJson>(text)
                .map_err(|err| format!("Failed to parse {}: {err}", path.display()))?;
            Ok(Some(map))
        }
        Ok(serde_yaml::Value::Null) => Ok(None),
        Ok(_) => Err(format!(
            "Failed to parse {}: expected a YAML mapping",
            path.display()
        )),
        Err(err) => Err(format!("Failed to parse {}: {err}", path.display())),
    }
}

type ManagedOverlay = (serde_json::Value, std::collections::HashMap<String, String>);

fn try_load_managed_config_overlay() -> Result<Option<ManagedOverlay>, String> {
    let Some(dir) = managed_scope_dir() else {
        return Ok(None);
    };
    let path = dir.join("config.yaml");
    let Some((_, original)) = read_config_views(&path)? else {
        return Ok(None);
    };
    // Normalise values without turning distinct spellings such as 0x10 and
    // '16' into a single managed setting.
    let mut root = serde_yaml::to_value(original)
        .map_err(|err| format!("Failed to convert {}: {err}", path.display()))?;
    let env_sources = collect_normalized_provider_api_key_env_sources(&root);
    expand_env_vars_in_yaml(&mut root);
    if let serde_yaml::Value::Mapping(ref mut map) = root {
        crate::python_yaml_compat::normalize_config_yaml_root(map);
    }
    mark_platform_enabled_explicit(&mut root, "slack");
    mark_platform_enabled_explicit(&mut root, "ntfy");
    let value = serde_json::to_value(root)
        .map_err(|err| format!("Failed to convert {}: {err}", path.display()))?;
    Ok(Some((value, env_sources)))
}

fn load_managed_config_overlay_with_sources() -> Option<ManagedOverlay> {
    try_load_managed_config_overlay().unwrap_or_else(|err| {
        tracing::warn!("managed scope: {err}");
        None
    })
}

// The runtime reads keys as written. Converting parsed YAML to JSON instead
// could fold two differently spelt keys such as 0x10 and '16' into one.
fn config_json(path: &Path, text: &str) -> Result<serde_json::Value, String> {
    serde_yaml::from_str(text).map_err(|err| format!("Failed to parse {}: {err}", path.display()))
}

fn user_config_layer(path: &Path) -> Result<Option<serde_json::Value>, String> {
    if user_config_ignored() {
        return Ok(None);
    }
    Ok(read_config_views(path)?.map(|(_, value)| value))
}

/// Validate both views against the same bytes. The raw mapping retains
/// templates for edits and the runtime view retains the original key names.
fn read_config_views(
    path: &Path,
) -> Result<Option<(serde_yaml::Mapping, serde_json::Value)>, String> {
    let Some(text) = read_config_document(path)? else {
        return Ok(None);
    };
    parse_config_views(path, &text)
}

fn parse_config_views(
    path: &Path,
    text: &str,
) -> Result<Option<(serde_yaml::Mapping, serde_json::Value)>, String> {
    let Some(map) = config_mapping(path, text)? else {
        return Ok(None);
    };
    Ok(Some((map, config_json(path, text)?)))
}

/// Load raw user config plus managed-scope overlay for standalone runtime readers.
///
/// This intentionally returns a raw value instead of [`GatewayConfig`] so
/// narrow subsystems can keep reading upstream-compatible keys that the typed
/// config model does not own, while still honoring administrator-pinned leaves.
pub fn load_effective_config_yaml_value(path: &Path) -> Option<serde_json::Value> {
    let user = user_config_layer(path).unwrap_or_else(|err| {
        tracing::warn!("{err}");
        None
    });
    with_managed_overlay(user, load_managed_config_overlay_with_sources())
}

/// [`load_effective_config_yaml_value`] for a reader that keeps its last good settings.
/// A broken user or managed file must not replace the last successful read.
pub fn try_load_effective_config_yaml_value(
    path: &Path,
) -> Result<Option<serde_json::Value>, String> {
    Ok(with_managed_overlay(
        user_config_layer(path)?,
        try_load_managed_config_overlay()?,
    ))
}

fn with_managed_overlay(
    user: Option<serde_json::Value>,
    managed: Option<ManagedOverlay>,
) -> Option<serde_json::Value> {
    let mut base = user.unwrap_or_else(|| serde_json::json!({}));
    let had_user = base.as_object().is_some_and(|obj| !obj.is_empty());

    if let Some((overlay, _)) = &managed {
        merge_managed_overlay(&mut base, overlay);
    }

    if had_user || managed.is_some() {
        Some(base)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// load_config
// ---------------------------------------------------------------------------

/// Load the full configuration, applying the priority chain:
///
///   managed config/env > env vars > .env > cli-config.yaml > config.yaml > gateway.json > defaults
///
/// If `home_dir` is provided it overrides the `HERMES_HOME` env var.
pub fn load_config(home_dir: Option<&str>) -> Result<GatewayConfig, ConfigError> {
    // Load .env before anything else so env overrides see those values;
    // a given home supplies its own .env.
    match home_dir {
        Some(home) => load_dotenv_in(Path::new(home)),
        None => load_dotenv(),
    }
    load_config_keeping_env(home_dir)
}

/// [`load_config`] without loading any `.env` into the process environment,
/// which start-up has already done: for a read after start-up, such as a tool
/// reading its settings, which must not change values the host manages (the
/// desktop gateway tracks key changes apart from the environment, and a later
/// `.env` load would bring back a key it removed).
pub fn load_config_keeping_env(home_dir: Option<&str>) -> Result<GatewayConfig, ConfigError> {
    // Determine effective hermes home
    let effective_home = home_dir
        .map(|s| s.to_string())
        .or_else(|| std::env::var("HERMES_HOME").ok())
        .unwrap_or_else(|| paths::hermes_home().to_string_lossy().to_string());

    let config_yaml_path = Path::new(&effective_home).join("config.yaml");
    let cli_config_yaml_path = Path::new(&effective_home).join("cli-config.yaml");
    let gateway_json_path = Path::new(&effective_home).join("gateway.json");
    let ignore_user_config = user_config_ignored();

    // Start from defaults
    let mut config = GatewayConfig::default();

    // Layer 1: gateway.json (lowest priority file source)
    if !ignore_user_config && gateway_json_path.exists() {
        match load_from_json(&gateway_json_path) {
            Ok(json_cfg) => config = json_cfg,
            Err(e) => skip_unloadable_config_file(&gateway_json_path, e)?,
        }
    }

    // Layer 2: config.yaml (higher priority file source)
    if !ignore_user_config && config_yaml_path.exists() {
        match load_from_yaml(&config_yaml_path) {
            Ok(yaml_cfg) => {
                config = merge_configs(&yaml_cfg, &config);
            }
            Err(e) => skip_unloadable_config_file(&config_yaml_path, e)?,
        }
    }

    // Layer 2.5: cli-config.yaml (CLI-specific + high-priority overlay)
    if !ignore_user_config && cli_config_yaml_path.exists() {
        match load_from_yaml(&cli_config_yaml_path) {
            Ok(cli_cfg) => {
                config = merge_configs(&cli_cfg, &config);
            }
            Err(e) => skip_unloadable_config_file(&cli_config_yaml_path, e)?,
        }
    }

    bridge_terminal_config_to_env(&config.terminal);
    bridge_web_config_to_env(&config.web);
    bridge_display_config_to_env(&config.display);
    bridge_vertex_config_to_env(&config.vertex);

    // Layer 3: environment variables (highest priority)
    check_terminal_backend_env()?;
    apply_env_overrides(&mut config);
    normalize_platform_aliases(&mut config);
    normalize_provider_secrets(&mut config);

    // Each path stores the record once, so no reader sees `false` for a file being skipped.
    if let Some((overlay, overlay_env_sources)) = &load_managed_config_overlay_with_sources() {
        let mut managed_config = config.clone();
        let applied =
            apply_managed_config_overlay(&mut managed_config, overlay, overlay_env_sources)
                .and_then(|()| {
                    normalize_platform_aliases(&mut managed_config);
                    normalize_provider_secrets(&mut managed_config);
                    validate_config(&managed_config).map_err(|err| err.to_string())
                });
        match applied {
            Ok(()) => {
                MANAGED_CONFIG_SKIPPED.store(false, Ordering::Relaxed);
                config = managed_config;
                bridge_managed_overlay_to_env(&config, overlay);
            }
            Err(err) => {
                MANAGED_CONFIG_SKIPPED.store(true, Ordering::Relaxed);
                skip_unloadable_config("the managed scope config overlay", Some(overlay), &err)?
            }
        }
    } else {
        MANAGED_CONFIG_SKIPPED.store(
            managed_scope_dir()
                .is_some_and(|dir| crate::managed_config::managed_config_yaml(&dir).is_err()),
            Ordering::Relaxed,
        );
    }

    // Record the effective home dir
    config.home_dir = Some(effective_home);

    // Validate
    validate_config(&config)?;

    // Literal credentials in the config files are secrets the process now
    // holds; redaction and the tool registry match them exactly.
    register_config_secrets(config_as_json(&config));

    Ok(config)
}

#[cfg(unix)]
fn warn_keep_mode_failure(result: std::io::Result<()>, existing_mode: u32, target: &Path) {
    if let Err(err) = result {
        let target = target.display();
        tracing::warn!("could not keep mode {existing_mode:o} for {target}: {err}");
    }
}

fn register_config_secrets(serialized: Result<serde_json::Value, serde_json::Error>) {
    match serialized {
        Ok(value) => hermes_core::secret_values::register_json("config", &value),
        Err(err) => tracing::warn!(
            "the configuration could not be scanned for secret values ({err}); only their shapes are redacted"
        ),
    }
}

fn apply_managed_config_overlay(
    config: &mut GatewayConfig,
    overlay: &serde_json::Value,
    overlay_env_sources: &std::collections::HashMap<String, String>,
) -> Result<(), String> {
    let mut base =
        config_as_json(config).map_err(|err| format!("failed to serialize base config: {err}"))?;
    merge_managed_overlay(&mut base, overlay);
    let mut merged = serde_json::from_value::<GatewayConfig>(base)
        .map_err(|err| format!("failed to apply config overlay: {err}"))?;
    for (name, provider) in &mut merged.llm_providers {
        let overlay_sets_key = overlay
            .get("llm_providers")
            .and_then(|m| m.get(name))
            .and_then(|p| p.get("api_key"))
            .is_some_and(|v| !v.is_null());
        provider.api_key_env_source = if overlay_sets_key {
            overlay_env_sources.get(name).cloned()
        } else {
            config
                .llm_providers
                .get(name)
                .and_then(|p| p.api_key_env_source.clone())
        };
    }
    if overlay
        .get("gateway")
        .is_none_or(|gateway| gateway.is_object() && gateway.get("profile_routes").is_none())
    {
        merged.gateway.profile_routes = config.gateway.profile_routes.take();
    }
    merged.home_dir = config.home_dir.take();
    *config = merged;
    Ok(())
}

/// [`deep_merge`] of the managed overlay, except that a managed `model` naming only a provider
/// keeps the user's model under that provider instead of replacing it, as upstream does.
fn merge_managed_overlay(base: &mut serde_json::Value, overlay: &serde_json::Value) {
    let kept = base
        .get("model")
        .and_then(|user| user_model_under_managed_provider(overlay.get("model"), user));
    deep_merge(base, overlay);
    if let Some(model) = kept {
        base["model"] = model;
    }
}

/// The user's `model` moved under the provider a managed `model` names alone (normalised to
/// `provider:`), or `None` when the managed layer names a model or no model at all. A user
/// block not yet normalised keeps its fields; a `provider:model` string keeps its model part.
fn user_model_under_managed_provider(
    managed: Option<&serde_json::Value>,
    user: &serde_json::Value,
) -> Option<serde_json::Value> {
    let provider = managed?.as_str()?.strip_suffix(':')?;
    if let Some(block) = user.as_object() {
        let mut block = block.clone();
        block.insert("provider".to_string(), provider.into());
        return Some(block.into());
    }
    let model = user.as_str()?;
    let model = model.split_once(':').map_or(model, |(_, model)| model);
    Some(format!("{provider}:{model}").into())
}

/// Skips a configuration file that failed to load, as
/// [`skip_unloadable_config`] decides.
fn skip_unloadable_config_file(path: &Path, err: ConfigError) -> Result<(), ConfigError> {
    // Even if duplicate settings prevent a strict read, a named non-local
    // terminal backend must still prevent falling back to local execution.
    let root = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_yaml::from_str(&text).ok());
    skip_unloadable_config(&path.display().to_string(), root.as_ref(), &err)
}

/// Skips a configuration source that failed to load, with a warning, unless
/// its raw `root` names a terminal backend other than local: skipping it
/// would leave the backend local, so commands would run on this machine in
/// place of the isolation chosen. A source that cannot be read as YAML at all
/// names no backend and is skipped.
fn skip_unloadable_config(
    source: &str,
    root: Option<&serde_json::Value>,
    err: &dyn std::fmt::Display,
) -> Result<(), ConfigError> {
    let named = root
        .and_then(|root| root.get("terminal"))
        .and_then(|terminal| terminal.get("backend").or_else(|| terminal.get("env_type")))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case("local"));
    if let Some(name) = named {
        return Err(ConfigError::ValidationError(format!(
            "{source} sets the terminal backend `{name}` but could not be loaded: {err}. \
             Commands are not run on this machine instead; fix it so that it loads, with a \
             backend this build knows: local, docker, ssh, singularity, modal or daytona."
        )));
    }
    tracing::warn!("Failed to load {source}: {err}");
    Ok(())
}

fn bridge_managed_overlay_to_env(config: &GatewayConfig, overlay: &serde_json::Value) {
    if overlay.get("model").is_some() {
        if let Some(model) = config.model.as_deref() {
            set_env_override("HERMES_MODEL", model.to_string());
        }
    }
    if overlay.get("personality").is_some() {
        if let Some(personality) = config.personality.as_deref() {
            set_env_override("HERMES_PERSONALITY", personality.to_string());
        }
    }
    if overlay.get("max_turns").is_some() {
        set_env_override("HERMES_MAX_TURNS", config.max_turns.to_string());
    }
    if overlay.get("system_prompt").is_some() {
        if let Some(prompt) = config.system_prompt.as_deref() {
            set_env_override("HERMES_SYSTEM_PROMPT", prompt.to_string());
        }
    }
    if overlay.get("prefill_messages_file").is_some() {
        if let Some(path) = config.prefill_messages_file.as_deref() {
            set_env_override("HERMES_PREFILL_MESSAGES_FILE", path.to_string());
        }
    }
    if let Some(kanban) = overlay.get("kanban").and_then(|value| value.as_object()) {
        if kanban.contains_key("dispatch_in_gateway") {
            set_env_override(
                "HERMES_KANBAN_DISPATCH_IN_GATEWAY",
                config.kanban.dispatch_in_gateway.to_string(),
            );
        }
    }
    if let Some(security) = overlay.get("security").and_then(|value| value.as_object()) {
        if security.contains_key("allow_private_urls") {
            set_env_override(
                "HERMES_ALLOW_PRIVATE_URLS",
                config.security.allow_private_urls.to_string(),
            );
        }
    }
    bridge_managed_section_to_env(
        &config.terminal,
        overlay.get("terminal"),
        terminal_config_env_bridge_pairs(),
    );
    bridge_managed_section_to_env(
        &config.web,
        overlay.get("web"),
        web_config_env_bridge_pairs(),
    );
    bridge_managed_section_to_env(
        &config.display,
        overlay.get("display"),
        display_config_env_bridge_pairs(),
    );
    bridge_managed_section_to_env(
        &config.vertex,
        overlay.get("vertex"),
        &[
            ("project_id", "VERTEX_PROJECT_ID"),
            ("region", "VERTEX_REGION"),
        ],
    );
}

fn bridge_managed_section_to_env<T: serde::Serialize>(
    config: &T,
    overlay: Option<&serde_json::Value>,
    pairs: &[(&str, &str)],
) {
    let Some(overlay_map) = overlay.and_then(|value| value.as_object()) else {
        return;
    };
    let config_value = match serde_json::to_value(config) {
        Ok(value) => value,
        Err(err) => {
            tracing::warn!("managed scope: failed to bridge config section to env: {err}");
            return;
        }
    };
    for (overlay_key, env_key) in pairs {
        if !overlay_map.contains_key(*overlay_key) {
            continue;
        }
        let config_key = match *overlay_key {
            "env_type" => "backend",
            "cwd" => "workdir",
            key => key,
        };
        if let Some(value) = config_value
            .get(config_key)
            .and_then(json_value_to_env_string)
        {
            set_env_override(env_key, value);
        }
    }
}

fn json_value_to_env_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(value) => Some(value.clone()),
        serde_json::Value::Number(value) => Some(value.to_string()),
        serde_json::Value::Bool(value) => Some(value.to_string()),
        serde_json::Value::Array(values) => {
            let joined = values
                .iter()
                .filter_map(json_value_to_env_string)
                .collect::<Vec<_>>()
                .join(",");
            (!joined.trim().is_empty()).then_some(joined)
        }
        _ => None,
    }
}

fn set_env_override(name: &str, value: String) {
    if value.trim().is_empty() {
        return;
    }
    // SAFETY: configuration loading runs during CLI/gateway startup.
    unsafe { std::env::set_var(name, value) };
}

// ---------------------------------------------------------------------------
// load_from_yaml
// ---------------------------------------------------------------------------

/// Load a GatewayConfig from a YAML file.
pub fn load_from_yaml(path: &Path) -> Result<GatewayConfig, ConfigError> {
    load_from_yaml_inner(path, true)
}

fn load_from_yaml_preserving_env_refs(path: &Path) -> Result<GatewayConfig, ConfigError> {
    load_from_yaml_inner(path, false)
}

fn load_from_yaml_inner(path: &Path, expand_env_refs: bool) -> Result<GatewayConfig, ConfigError> {
    let contents = std::fs::read_to_string(path).map_err(io_to_config_error)?;
    let mut root: serde_yaml::Value =
        serde_yaml::from_str(&contents).map_err(yaml_to_config_error)?;
    let api_key_env_sources = if expand_env_refs {
        let sources = collect_normalized_provider_api_key_env_sources(&root);
        expand_env_vars_in_yaml(&mut root);
        sources
    } else {
        std::collections::HashMap::new()
    };
    if let serde_yaml::Value::Mapping(ref mut m) = root {
        crate::python_yaml_compat::normalize_config_yaml_root(m);
    }
    mark_platform_enabled_explicit(&mut root, "slack");
    mark_platform_enabled_explicit(&mut root, "ntfy");
    let mut config: GatewayConfig = serde_yaml::from_value(root).map_err(yaml_to_config_error)?;
    for (provider_name, env_var) in api_key_env_sources {
        if let Some(provider) = config.llm_providers.get_mut(&provider_name) {
            provider.api_key_env_source = Some(env_var);
        }
    }
    crate::python_yaml_compat::drop_written_default_platform_toolsets(
        &mut config.platform_toolsets,
    );
    normalize_platform_aliases(&mut config);
    Ok(config)
}

fn expand_env_vars_keeping_api_key_refs(value: &mut serde_yaml::Value) {
    match value {
        serde_yaml::Value::String(s) => *s = expand_env_refs_in_str(s),
        serde_yaml::Value::Sequence(items) => {
            items
                .iter_mut()
                .for_each(expand_env_vars_keeping_api_key_refs);
        }
        serde_yaml::Value::Mapping(map) => {
            for (k, v) in map.iter_mut() {
                if k.as_str() == Some("api_key") {
                    if let serde_yaml::Value::String(s) = v {
                        let expanded = expand_env_refs_in_str(s);
                        if expanded.trim().is_empty()
                            || s.trim()
                                .strip_prefix("${")
                                .and_then(|r| r.strip_suffix('}'))
                                .is_none()
                        {
                            *s = expanded;
                        }
                        continue;
                    }
                }
                expand_env_vars_keeping_api_key_refs(v);
            }
        }
        _ => {}
    }
}

fn collect_normalized_provider_api_key_env_sources(
    root: &serde_yaml::Value,
) -> std::collections::HashMap<String, String> {
    let mut normalized = root.clone();
    expand_env_vars_keeping_api_key_refs(&mut normalized);
    if let serde_yaml::Value::Mapping(ref mut m) = normalized {
        crate::python_yaml_compat::normalize_config_yaml_root(m);
    }
    collect_provider_api_key_env_sources(&normalized)
}

fn collect_provider_api_key_env_sources(
    root: &serde_yaml::Value,
) -> std::collections::HashMap<String, String> {
    let Some(providers) = root
        .get("llm_providers")
        .and_then(serde_yaml::Value::as_mapping)
    else {
        return std::collections::HashMap::new();
    };
    providers
        .iter()
        .filter_map(|(name, entry)| {
            let provider_name = name.as_str()?;
            let env_var = entry
                .get("api_key")
                .and_then(serde_yaml::Value::as_str)?
                .trim()
                .strip_prefix("${")?
                .strip_suffix('}')?
                .trim();
            (!env_var.is_empty()).then(|| (provider_name.to_string(), env_var.to_string()))
        })
        .collect()
}

pub(crate) fn expand_env_vars_in_yaml(value: &mut serde_yaml::Value) {
    match value {
        serde_yaml::Value::String(s) => {
            *s = expand_env_refs_in_str(s);
        }
        serde_yaml::Value::Sequence(items) => {
            for item in items {
                expand_env_vars_in_yaml(item);
            }
        }
        serde_yaml::Value::Mapping(map) => {
            for value in map.values_mut() {
                expand_env_vars_in_yaml(value);
            }
        }
        _ => {}
    }
}

fn expand_env_refs_in_str(input: &str) -> String {
    let mut output = String::new();
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        output.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find('}') else {
            output.push_str(&rest[start..]);
            return output;
        };
        let name = &after_open[..end];
        if !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            match std::env::var(name) {
                Ok(value) => output.push_str(&value),
                Err(_) => {
                    output.push_str("${");
                    output.push_str(name);
                    output.push('}');
                }
            }
        } else {
            output.push_str("${");
            output.push_str(name);
            output.push('}');
        }
        rest = &after_open[end + 1..];
    }
    output.push_str(rest);
    output
}

fn mark_platform_enabled_explicit(root: &mut serde_yaml::Value, platform: &str) {
    let serde_yaml::Value::Mapping(root_map) = root else {
        return;
    };
    let platforms_key = serde_yaml::Value::String("platforms".to_string());
    let platform_key = serde_yaml::Value::String(platform.to_string());
    let enabled_key = serde_yaml::Value::String("enabled".to_string());
    let marker_key = serde_yaml::Value::String("_enabled_explicit".to_string());

    let Some(serde_yaml::Value::Mapping(platforms)) = root_map.get_mut(&platforms_key) else {
        return;
    };
    let Some(serde_yaml::Value::Mapping(platform_block)) = platforms.get_mut(&platform_key) else {
        return;
    };
    if !platform_block.contains_key(&enabled_key) {
        return;
    }

    // PlatformConfig flattens extra keys into the platform mapping.
    platform_block.insert(marker_key, serde_yaml::Value::Bool(true));
}

fn normalize_platform_aliases(config: &mut GatewayConfig) {
    normalize_discord_allow_from_alias(config);
}

fn normalize_discord_allow_from_alias(config: &mut GatewayConfig) {
    let Some(discord) = config.platforms.get_mut("discord") else {
        return;
    };
    if !discord.allowed_users.is_empty() {
        return;
    }

    let alias_users = {
        let direct = discord.extra.get("allow_from");
        let nested = discord
            .extra
            .get("extra")
            .and_then(|value| value.get("allow_from"));
        direct
            .and_then(json_value_to_string_list)
            .or_else(|| nested.and_then(json_value_to_string_list))
            .filter(|users| !users.is_empty())
    };

    if let Some(users) = alias_users {
        discord.allowed_users = users;
    }
}

fn json_value_to_string_list(value: &serde_json::Value) -> Option<Vec<String>> {
    match value {
        serde_json::Value::String(raw) => Some(comma_separated_values(raw)),
        serde_json::Value::Array(items) => {
            let values = items
                .iter()
                .filter_map(json_scalar_to_string)
                .flat_map(|raw| comma_separated_values(&raw))
                .collect::<Vec<_>>();
            Some(values)
        }
        _ => json_scalar_to_string(value).map(|raw| comma_separated_values(&raw)),
    }
}

fn json_scalar_to_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(raw) => Some(raw.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn comma_separated_values(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Load `config.yaml` from disk if it exists; otherwise return defaults (no env merge).
pub fn load_user_config_file(path: &Path) -> Result<GatewayConfig, ConfigError> {
    if path.try_exists().map_err(io_to_config_error)? {
        let mut cfg = load_from_yaml_preserving_env_refs(path)?;
        normalize_platform_aliases(&mut cfg);
        normalize_provider_secrets(&mut cfg);
        validate_config(&cfg)?;
        Ok(cfg)
    } else {
        Ok(GatewayConfig::default())
    }
}

fn normalize_provider_secrets(config: &mut GatewayConfig) {
    for provider in config.llm_providers.values_mut() {
        if provider
            .api_key
            .as_ref()
            .is_some_and(|v| v.trim().is_empty())
        {
            provider.api_key = None;
            provider.api_key_env_source = None;
        }
        if provider
            .api_key_env
            .as_ref()
            .is_some_and(|v| v.trim().is_empty())
        {
            provider.api_key_env = None;
        }
        if provider
            .base_url
            .as_ref()
            .is_some_and(|v| v.trim().is_empty())
        {
            provider.base_url = None;
        }
        if provider
            .oauth_token_url
            .as_ref()
            .is_some_and(|v| v.trim().is_empty())
        {
            provider.oauth_token_url = None;
        }
        if provider
            .oauth_client_id
            .as_ref()
            .is_some_and(|v| v.trim().is_empty())
        {
            provider.oauth_client_id = None;
        }
    }

    config.llm_providers.retain(|_, provider| {
        provider.api_key.is_some()
            || provider.api_key_env.is_some()
            || provider.base_url.is_some()
            || provider.command.is_some()
            || !provider.args.is_empty()
            || provider.model.is_some()
            || !provider.models.is_empty()
            || !provider.discover_models
            || provider.api_mode.is_some()
            || provider.max_tokens.is_some()
            || provider.temperature.is_some()
            || provider.extra_body.is_some()
            || provider.rate_limit.is_some()
            || !provider.credential_pool.is_empty()
            || provider.request_timeout_seconds.is_some()
            || provider.oauth_token_url.is_some()
            || provider.oauth_client_id.is_some()
    });
}

include!("loader/user_config_patch.rs");

mod config_path;
mod config_update;
pub use config_update::{persist_model_selection, UserConfigEdit};
mod record;
pub use record::create_new_owner_only_text;

include!("loader/config_write.rs");

// ---------------------------------------------------------------------------
// load_from_json
// ---------------------------------------------------------------------------

/// Load a GatewayConfig from a JSON file.
pub fn load_from_json(path: &Path) -> Result<GatewayConfig, ConfigError> {
    let contents = std::fs::read_to_string(path).map_err(io_to_config_error)?;
    let mut config: GatewayConfig =
        serde_json::from_str(&contents).map_err(json_to_config_error)?;
    crate::python_yaml_compat::drop_written_default_platform_toolsets(
        &mut config.platform_toolsets,
    );
    normalize_platform_aliases(&mut config);
    Ok(config)
}

/// Resolve the prefill JSON file using upstream-compatible precedence.
///
/// `prefill_messages_file` at the top level is canonical. The nested
/// `agent.prefill_messages_file` key remains a legacy fallback for older
/// generated configs.
pub fn resolve_prefill_messages_file(config: &GatewayConfig) -> Option<String> {
    env_var_nonempty("HERMES_PREFILL_MESSAGES_FILE")
        .or_else(|| trimmed_optional(config.prefill_messages_file.as_deref()))
        .or_else(|| trimmed_optional(config.agent.prefill_messages_file.as_deref()))
}

/// Resolve a configured prefill JSON path, mapping relative paths under HERMES_HOME.
pub fn resolve_prefill_messages_path(config: &GatewayConfig) -> Option<PathBuf> {
    let path = expand_home_path(&resolve_prefill_messages_file(config)?);
    if path.is_absolute() {
        return Some(path);
    }
    let home = config
        .home_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(paths::hermes_home);
    Some(home.join(path))
}

/// Load configured ephemeral prefill messages.
///
/// Invalid or missing files match Python behavior: warn and continue without
/// prefill rather than blocking startup.
pub fn load_prefill_messages(config: &GatewayConfig) -> Vec<hermes_core::Message> {
    let Some(path) = resolve_prefill_messages_path(config) else {
        return Vec::new();
    };
    load_prefill_messages_file(&path)
}

pub fn load_prefill_messages_file(path: &Path) -> Vec<hermes_core::Message> {
    if !path.exists() {
        tracing::warn!("Prefill messages file not found: {}", path.display());
        return Vec::new();
    }
    let p = path.display();
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) => {
            tracing::warn!("Failed to load prefill messages from {p}: {err}");
            return Vec::new();
        }
    };
    let value = match serde_json::from_str::<serde_json::Value>(&contents) {
        Ok(value) => value,
        Err(err) => {
            tracing::warn!("Failed to parse prefill messages from {p}: {err}");
            return Vec::new();
        }
    };
    if !value.is_array() {
        tracing::warn!("Prefill messages file must contain a JSON array: {p}");
        return Vec::new();
    }
    match serde_json::from_value::<Vec<hermes_core::Message>>(value) {
        Ok(messages) => messages,
        Err(err) => {
            tracing::warn!("Failed to parse prefill messages from {p}: {err}");
            Vec::new()
        }
    }
}

include!("loader/env_bridges.rs");

#[cfg(test)]
mod tests;
