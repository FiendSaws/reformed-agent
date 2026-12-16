//! Fail-closed Linux `/proc/self/mountinfo` parser and backing-filesystem
//! bind-mount alias resolution for `reformed uninstall`.

use std::collections::HashSet;
use std::path::Path;

#[cfg(target_os = "linux")]
use std::fs;

#[cfg(target_os = "linux")]
use hermes_core::AgentError;

/// Decodes Linux `/proc/self/mountinfo` octal escape sequences (e.g. `\040`, `\377`)
/// into raw filesystem path bytes without UTF-8 loss.
pub(super) fn unescape_mountinfo_bytes(raw: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\' {
            if i + 3 >= raw.len() {
                return Err("truncated octal escape in mountinfo");
            }
            let d0 = raw[i + 1];
            let d1 = raw[i + 2];
            let d2 = raw[i + 3];
            if !(b'0'..=b'3').contains(&d0)
                || !(b'0'..=b'7').contains(&d1)
                || !(b'0'..=b'7').contains(&d2)
            {
                return Err("invalid octal escape in mountinfo");
            }
            let byte = ((d0 - b'0') << 6) | ((d1 - b'0') << 3) | (d2 - b'0');
            out.push(byte);
            i += 4;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MountInfoEntry {
    pub dev_id: Vec<u8>,
    pub root: Vec<u8>,
    pub mount_point: Vec<u8>,
}

fn trim_trailing_slash(mut path: Vec<u8>) -> Vec<u8> {
    while path.len() > 1 && path.last() == Some(&b'/') {
        path.pop();
    }
    path
}

fn path_is_same_or_descendant(path: &[u8], prefix: &[u8]) -> bool {
    if prefix == b"/" {
        return path.starts_with(b"/");
    }
    path == prefix
        || (path.len() > prefix.len() && path.starts_with(prefix) && path[prefix.len()] == b'/')
}

fn is_valid_mount_dev_id(raw: &[u8]) -> bool {
    let Some(colon) = raw.iter().position(|&b| b == b':') else {
        return false;
    };
    let (maj, min) = (&raw[..colon], &raw[colon + 1..]);
    !maj.is_empty()
        && !min.is_empty()
        && maj.iter().all(|b| b.is_ascii_digit())
        && min.iter().all(|b| b.is_ascii_digit())
}

// Linux nsfs names a namespace by type and inode instead of an absolute path.
// Keep that identity and the mount point for alias and boundary checks.
fn is_namespace_root(raw: &[u8]) -> bool {
    let Some((kind, inode)) = std::str::from_utf8(raw)
        .ok()
        .and_then(|name| name.strip_suffix(']')?.split_once(":["))
    else {
        return false;
    };
    matches!(
        kind,
        "net" | "mnt" | "uts" | "ipc" | "user" | "pid" | "cgroup" | "time"
    ) && matches!(inode.as_bytes().first(), Some(b'1'..=b'9'))
        && inode.parse::<u64>().is_ok()
}

/// Parses Linux `/proc/self/mountinfo` bytes into validated mount entries
/// `(dev_id, root, mount_point)`. Fails closed on empty or malformed input.
pub(super) fn parse_mountinfo_entries(bytes: &[u8]) -> Result<Vec<MountInfoEntry>, &'static str> {
    let mut entries = Vec::new();
    for line in bytes.split(|&b| b == b'\n') {
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
        if trimmed.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = trimmed
            .split(|&b| b == b' ')
            .filter(|f| !f.is_empty())
            .collect();
        let Some(sep_pos) = fields.iter().position(|f| *f == b"-") else {
            return Err("malformed mountinfo line missing '-' separator");
        };
        if sep_pos < 6 || fields.len() < sep_pos + 4 || !is_valid_mount_dev_id(fields[2]) {
            return Err("malformed mountinfo line missing mandatory fields");
        }
        let root = trim_trailing_slash(unescape_mountinfo_bytes(fields[3])?);
        let mount_point = trim_trailing_slash(unescape_mountinfo_bytes(fields[4])?);
        let namespace = fields[sep_pos + 1] == b"nsfs" && is_namespace_root(fields[3]);
        if (!root.starts_with(b"/") && !namespace)
            || root.contains(&0)
            || !mount_point.starts_with(b"/")
            || mount_point.contains(&0)
        {
            return Err("malformed mountinfo mount target path");
        }
        entries.push(MountInfoEntry {
            dev_id: fields[2].to_vec(),
            root,
            mount_point,
        });
    }
    if entries.is_empty() {
        return Err("mountinfo contains no mount entries");
    }
    Ok(entries)
}

#[cfg(test)]
pub(super) fn parse_mountinfo_targets(bytes: &[u8]) -> Result<HashSet<Vec<u8>>, &'static str> {
    Ok(parse_mountinfo_entries(bytes)?
        .into_iter()
        .map(|e| e.mount_point)
        .collect())
}

fn resolve_backing_location<'a>(
    path: &[u8],
    entries: &'a [MountInfoEntry],
) -> Option<(&'a [u8], Vec<u8>)> {
    let norm = trim_trailing_slash(path.to_vec());
    let mut best: Option<&MountInfoEntry> = None;
    for entry in entries {
        if path_is_same_or_descendant(&norm, &entry.mount_point)
            && best.is_none_or(|b| entry.mount_point.len() >= b.mount_point.len())
        {
            best = Some(entry);
        }
    }
    let m = best?;
    let rel = if m.mount_point == b"/" {
        norm.as_slice()
    } else {
        &norm[m.mount_point.len()..]
    };
    let mut backing = m.root.clone();
    if !rel.is_empty() && rel != b"/" {
        if backing == b"/" {
            backing = rel.to_vec();
        } else {
            backing.extend_from_slice(rel);
        }
    }
    Some((&m.dev_id, trim_trailing_slash(backing)))
}

/// Checks whether `target` resolves through its containing Linux mount to the
/// same backing `(dev_id, path)` subtree as a protected prefix, any nested
/// mount within a protected prefix, or a protected exact root. Fails closed if
/// the target or any protected path has no containing mount.
pub(super) fn backing_path_aliases_protected(
    target: &[u8],
    protected_prefixes: &[Vec<u8>],
    protected_exact: &[Vec<u8>],
    entries: &[MountInfoEntry],
) -> Result<bool, &'static str> {
    let (t_dev, t_back) =
        resolve_backing_location(target, entries).ok_or("no containing mount found for target")?;
    for p in protected_prefixes {
        let norm_p = trim_trailing_slash(p.clone());
        let (p_dev, p_back) = resolve_backing_location(&norm_p, entries)
            .ok_or("no containing mount found for protected prefix")?;
        if p_dev == t_dev
            && (path_is_same_or_descendant(&t_back, &p_back)
                || path_is_same_or_descendant(&p_back, &t_back))
        {
            return Ok(true);
        }
        // Also check any nested mount mounted inside this protected prefix.
        for entry in entries {
            if path_is_same_or_descendant(&entry.mount_point, &norm_p)
                && entry.dev_id.as_slice() == t_dev
                && (path_is_same_or_descendant(&t_back, &entry.root)
                    || path_is_same_or_descendant(&entry.root, &t_back))
            {
                return Ok(true);
            }
        }
    }
    for p in protected_exact {
        let (p_dev, p_back) = resolve_backing_location(p, entries)
            .ok_or("no containing mount found for protected exact root")?;
        if p_dev == t_dev && t_back == p_back {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(target_os = "linux")]
pub(super) fn load_linux_mount_entries(
) -> Result<(Vec<MountInfoEntry>, HashSet<Vec<u8>>), AgentError> {
    load_mount_entries_from(Path::new("/proc/self/mountinfo"))
}

#[cfg(target_os = "linux")]
pub(super) fn load_mount_entries_from(
    path: &Path,
) -> Result<(Vec<MountInfoEntry>, HashSet<Vec<u8>>), AgentError> {
    let bytes = fs::read(path).map_err(|e| {
        AgentError::Config(format!(
            "Refusing to uninstall: cannot read {} to verify mount boundaries ({e})",
            path.display()
        ))
    })?;
    let entries = parse_mountinfo_entries(&bytes).map_err(|reason| {
        AgentError::Config(format!(
            "Refusing to uninstall: cannot verify mount boundaries ({reason})"
        ))
    })?;
    let targets = entries.iter().map(|e| e.mount_point.clone()).collect();
    Ok((entries, targets))
}

pub(super) fn path_is_linux_mount(resolved: &Path, mounts: &HashSet<Vec<u8>>) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        mounts.contains(resolved.as_os_str().as_bytes())
    }
    #[cfg(not(unix))]
    {
        mounts.contains(resolved.as_os_str().as_encoded_bytes())
    }
}
