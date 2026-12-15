use super::{
    validate_single_os_name, PinnedDirEntry, PinnedDirOpen, PinnedEntryKind, PinnedEntryStat,
};
use crate::{file_identity_from_file, FileIdentity};
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::mem::offset_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    NtCreateFile, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{
    ERROR_NO_MORE_FILES, HANDLE, OBJ_CASE_INSENSITIVE, STATUS_FILE_IS_A_DIRECTORY,
    STATUS_NOT_A_DIRECTORY, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND,
    UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo, GetFileInformationByHandleEx,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
    FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
    FILE_WRITE_DATA, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

const DIR_ACCESS: u32 = FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

fn is_reparse(meta: &Metadata) -> bool {
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

fn ensure_non_reparse_dir(handle: &File) -> io::Result<FileIdentity> {
    let meta = handle.metadata()?;
    if is_reparse(&meta) || !meta.is_dir() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "target is not a real directory",
        ));
    }
    file_identity_from_file(handle)
        .ok_or_else(|| io::Error::other("pinned directory identity unavailable"))
}

fn classify_dir_handle(handle: File) -> PinnedDirOpen {
    if handle.metadata().is_ok_and(|meta| is_reparse(&meta)) {
        return PinnedDirOpen::Link;
    }
    match ensure_non_reparse_dir(&handle) {
        Ok(identity) => PinnedDirOpen::Opened(PinnedDir {
            handle,
            _identity: identity,
        }),
        Err(err) => PinnedDirOpen::Other(err),
    }
}

fn ensure_non_reparse_regular_file(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    if is_reparse(&meta) || !meta.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "pinned target is not a regular file",
        ));
    }
    Ok(())
}

fn nt_open_result(status: i32, out_handle: HANDLE) -> io::Result<Option<File>> {
    if status == STATUS_OBJECT_NAME_NOT_FOUND || status == STATUS_OBJECT_PATH_NOT_FOUND {
        return Ok(None);
    }
    if status == STATUS_NOT_A_DIRECTORY || status == STATUS_FILE_IS_A_DIRECTORY {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "pinned child has unexpected file type",
        ));
    }
    if status < 0 || out_handle.is_null() {
        return Err(io::Error::other(format!(
            "NtCreateFile failed (NTSTATUS=0x{:08x})",
            status as u32
        )));
    }
    // SAFETY: `NtCreateFile` returned success (`status >= 0`) with an owned handle.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let owned = unsafe { OwnedHandle::from_raw_handle(out_handle.cast()) };
    Ok(Some(File::from(owned)))
}

fn encode_relative_segment(segment: Option<&OsStr>) -> io::Result<(Vec<u16>, u16)> {
    let wide: Vec<u16> = match segment {
        Some(name) => {
            validate_single_os_name(name)?;
            name.encode_wide().collect()
        }
        None => Vec::new(),
    };
    let byte_len = u16::try_from(wide.len().saturating_mul(2))
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "name exceeds UNICODE_STRING"))?;
    Ok((wide, byte_len))
}

fn nt_open_relative(
    parent: &File,
    segment: Option<&OsStr>,
    desired_access: u32,
    extra_options: u32,
) -> io::Result<Option<File>> {
    let (mut wide, byte_len) = encode_relative_segment(segment)?;
    let uname = UNICODE_STRING {
        Length: byte_len,
        MaximumLength: byte_len,
        Buffer: if wide.is_empty() {
            null_mut()
        } else {
            wide.as_mut_ptr()
        },
    };
    let oa = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &uname,
        Attributes: OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let mut iosb = IO_STATUS_BLOCK::default();
    let options = extra_options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;
    let mut out_handle: HANDLE = null_mut();
    // SAFETY: `oa` references live `uname`/`wide` and an open `parent` directory handle.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let status = unsafe {
        NtCreateFile(
            &mut out_handle,
            desired_access,
            &oa,
            &mut iosb,
            null_mut(),
            0,
            SHARE_ALL,
            FILE_OPEN,
            options,
            null_mut(),
            0,
        )
    };
    nt_open_result(status, out_handle)
}

fn filetime_to_system_time(ticks: i64) -> Option<SystemTime> {
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    let ticks = u64::try_from(ticks).ok()?.checked_sub(EPOCH_DIFF_100NS)?;
    let secs = ticks / 10_000_000;
    let nanos = ((ticks % 10_000_000) * 100) as u32;
    UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
}

fn read_bytes(bytes: &[u8], at: usize, len: usize) -> io::Result<&[u8]> {
    at.checked_add(len)
        .and_then(|end| bytes.get(at..end))
        .ok_or_else(|| io::Error::other("directory listing ran past buffer"))
}

fn read_u32(bytes: &[u8], at: usize) -> io::Result<u32> {
    let mut raw = [0u8; 4];
    raw.copy_from_slice(read_bytes(bytes, at, 4)?);
    Ok(u32::from_ne_bytes(raw))
}

fn read_i64(bytes: &[u8], at: usize) -> io::Result<i64> {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(read_bytes(bytes, at, 8)?);
    Ok(i64::from_ne_bytes(raw))
}

fn parse_dir_records(bytes: &[u8], entries: &mut Vec<PinnedEntryStat>) -> io::Result<()> {
    type Info = FILE_ID_BOTH_DIR_INFO;
    let mut at = 0usize;
    loop {
        let next = read_u32(bytes, at + offset_of!(Info, NextEntryOffset))?;
        let attrs = read_u32(bytes, at + offset_of!(Info, FileAttributes))?;
        let end_of_file = read_i64(bytes, at + offset_of!(Info, EndOfFile))?;
        let last_write = read_i64(bytes, at + offset_of!(Info, LastWriteTime))?;
        let name_len = read_u32(bytes, at + offset_of!(Info, FileNameLength))? as usize;
        let name: Vec<u16> = read_bytes(bytes, at + offset_of!(Info, FileName), name_len)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_ne_bytes(pair))
            .collect();
        if name != [0x2e] && name != [0x2e, 0x2e] {
            let is_link = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
            let (kind, len, modified) = if is_link {
                (PinnedEntryKind::Other, 0, None)
            } else if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                (PinnedEntryKind::Directory, 0, None)
            } else {
                (
                    PinnedEntryKind::RegularFile,
                    u64::try_from(end_of_file).unwrap_or(0),
                    filetime_to_system_time(last_write),
                )
            };
            entries.push(PinnedEntryStat {
                name: OsString::from_wide(&name),
                kind,
                is_link,
                len,
                modified,
            });
        }
        if next == 0 {
            return Ok(());
        }
        at += next as usize;
    }
}

fn finish_dir_enum<T>(entries: Vec<T>, err: io::Error) -> io::Result<Vec<T>> {
    if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
        Ok(entries)
    } else {
        Err(err)
    }
}

pub struct PinnedDir {
    handle: File,
    _identity: FileIdentity,
}

impl PinnedDir {
    pub fn open_existing(path: &Path) -> io::Result<Option<Self>> {
        match Self::open_existing_checked(path) {
            PinnedDirOpen::Opened(dir) => Ok(Some(dir)),
            PinnedDirOpen::Missing => Ok(None),
            PinnedDirOpen::Link => Err(io::Error::new(
                ErrorKind::InvalidInput,
                "target is not a real directory",
            )),
            PinnedDirOpen::Other(err) => Err(err),
        }
    }

    pub fn open_existing_checked(path: &Path) -> PinnedDirOpen {
        match OpenOptions::new()
            .access_mode(DIR_ACCESS)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        {
            Ok(handle) => classify_dir_handle(handle),
            Err(err) if err.kind() == ErrorKind::NotFound => PinnedDirOpen::Missing,
            Err(err) => PinnedDirOpen::Other(err),
        }
    }

    pub fn open_child_dir(&self, name: &str) -> io::Result<Option<Self>> {
        let Some(handle) = nt_open_relative(
            &self.handle,
            Some(OsStr::new(name)),
            DIR_ACCESS,
            FILE_DIRECTORY_FILE,
        )?
        else {
            return Ok(None);
        };
        let identity = ensure_non_reparse_dir(&handle)?;
        Ok(Some(Self {
            handle,
            _identity: identity,
        }))
    }

    pub fn open_child_dir_checked(&self, name: &OsStr) -> PinnedDirOpen {
        match nt_open_relative(&self.handle, Some(name), DIR_ACCESS, 0) {
            Ok(Some(handle)) => classify_dir_handle(handle),
            Ok(None) => PinnedDirOpen::Missing,
            Err(err) => PinnedDirOpen::Other(err),
        }
    }

    pub fn lock_existing_regular_file(&self, name: &str) -> io::Result<Option<File>> {
        let access = FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let Some(file) = nt_open_relative(
            &self.handle,
            Some(OsStr::new(name)),
            access,
            FILE_NON_DIRECTORY_FILE,
        )?
        else {
            return Ok(None);
        };
        ensure_non_reparse_regular_file(&file)?;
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
        let access = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let enum_handle = nt_open_relative(&self.handle, None, access, FILE_DIRECTORY_FILE)?
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "pinned directory disappeared"))?;
        let mut buf = vec![0u64; 4096];
        let size = size_of_val(buf.as_slice()) as u32;
        let mut class = FileIdBothDirectoryRestartInfo;
        let mut entries = Vec::new();
        loop {
            // SAFETY: `enum_handle` is an open directory handle and `buf` is writable for `size`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    enum_handle.as_raw_handle(),
                    class,
                    buf.as_mut_ptr().cast(),
                    size,
                )
            } != 0;
            if !ok {
                return finish_dir_enum(entries, io::Error::last_os_error());
            }
            class = FileIdBothDirectoryInfo;
            let bytes: Vec<u8> = buf.iter().flat_map(|w| w.to_ne_bytes()).collect();
            parse_dir_records(&bytes, &mut entries)?;
        }
    }

    pub fn read_regular_file(&self, name: &str) -> io::Result<Vec<u8>> {
        let access = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let mut file = nt_open_relative(
            &self.handle,
            Some(OsStr::new(name)),
            access,
            FILE_NON_DIRECTORY_FILE,
        )?
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "entry disappeared"))?;
        ensure_non_reparse_regular_file(&file)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
