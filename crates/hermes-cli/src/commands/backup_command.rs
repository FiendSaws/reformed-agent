//! `/backup snapshot|export|import`, after upstream's `hermes_cli/cli_backup_command.py`.
//!
//! `snapshot` copies the home's state files into `<home>/state-snapshots/<id>/` and puts them
//! back. Those files include `.env` and `auth.json`, so these properties hold, each with a test:
//!
//! - Snapshots are written only under `<home>/state-snapshots/`, owner-only on Unix (folders
//!   0700, files 0600). Output names snapshots, counts and sizes, never a file's contents.
//! - `restore` takes only an id `list` shows, and checks the whole snapshot before it writes
//!   anything: every path must name a state file and stay below the snapshot folder and the home
//!   ([`hermes_config::join_confined`] refuses drives, devices, `..` and links), and every database
//!   must pass SQLite's quick check. It then stages every file and moves them in only when all
//!   are staged, so a restore that fails changes nothing.
//! - `list`, `prune` and `restore` refuse a linked `state-snapshots`; `create` refuses to write
//!   through one and removes its staging folder when it fails.
//! - `restore` refuses whilst a gateway owns the home.
//! - Databases are copied through SQLite's backup API, and a failed copy skips the auto-prune,
//!   so an older complete snapshot survives.
//! - `prune` takes a decimal keep count only (default 20).
//!
//! `export` and `import` run this binary's `profile export` and `profile import`.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use hermes_agent::session_persistence::SessionPersistence;
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use super::{emit_command_output, AgentError, App, CommandResult};
use put_back::restore;

const USAGE: &str = "Usage:\n  /backup snapshot [list|create [label]|restore <id|number>|prune [N]]\n  /backup storage [--json]\n  /backup status [--json]\n  /backup export [profile] [-o <file>]\n  /backup import <file> [--name <profile>]";
const PRUNE_USAGE: &str =
    "Usage: /backup snapshot prune [N], where N is how many snapshots to keep";
const SNAPSHOTS: &str = "state-snapshots";
const MANIFEST: &str = "manifest.json";
const READ: OpenFlags = OpenFlags::SQLITE_OPEN_READ_ONLY;
/// Where `restore` stages files, inside `state-snapshots`; hidden from `list` and `prune`.
const RESTORE_STAGING: &str = ".restore.partial";
const DEFAULT_KEEP: usize = 20;
/// Printed after a restore: a running terminal UI or gateway keeps what it loaded before.
const RESTART: &str =
    "Restart the terminal UI and any gateway on this home so they load the restored state.";
/// Printed when `state-snapshots` is a symlink or junction.
const LINKED_ROOT: &str = "Refused: state-snapshots in this home is a link, so it is not followed.";
/// Stores this tree keeps in the home whose owning crate exports no path for them.
const OTHER_STORES: &[&str] = &[
    // hermes-desktop-gateway: `local.rs` and `chat/admissions.rs`.
    "gateway_state.json",
    "desktop_admissions.db",
    // hermes-agent memory plugins: `holographic.rs` and `retaindb.rs`.
    "memory_store.db",
    "retaindb_queue.db",
    // hermes-auth's file token store, as the agent and `hermes auth` open it.
    "auth/tokens.json",
    // hermes-tools' todo store.
    "todos.json",
    // The webhook routes and subscriptions `hermes webhook` keeps.
    "webhooks.json",
    "webhook_subscriptions.json",
];

/// What a snapshot holds, relative to the home with `/` separators: each store this tree keeps
/// there, named through its owning crate where that crate exports the path. Folders are copied
/// whole, less `workspaces/` and `attachments/`, which can be large and are regenerable.
fn state_entries() -> Vec<String> {
    // Each of these joins one name to the home.
    let named = [
        hermes_config::config_path(),
        hermes_config::env_path(),
        hermes_config::paths::auth_json_path(),
        hermes_config::cron_dir(),
        hermes_gateway::channel_directory::directory_path(),
        crate::pairing_store::PairingStore::default_path(),
    ];
    // These take the home as an argument.
    let relative = [
        SessionPersistence::new("").db_path().to_path_buf(),
        crate::kanban::kanban_store_path_in(Path::new("")),
    ];
    named
        .iter()
        .filter_map(|path| path.file_name())
        .map(PathBuf::from)
        .chain(relative)
        .map(|path| {
            let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
            parts.join("/")
        })
        .chain(OTHER_STORES.iter().map(|name| name.to_string()))
        .collect()
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Manifest {
    id: String,
    timestamp: String,
    label: Option<String>,
    file_count: usize,
    total_size: u64,
    /// Home-relative `/` path to size in bytes.
    files: BTreeMap<String, u64>,
    /// State files that could not be copied.
    failed: Vec<String>,
}

pub(super) fn handle_backup_command(
    app: &mut App,
    args: &[&str],
) -> Result<CommandResult, AgentError> {
    let sub = args
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let rest = args.get(1..).unwrap_or_default();
    let text = match sub.as_str() {
        "snapshot" => snapshot(&hermes_config::hermes_home(), rest),
        "storage" | "status" => storage::handle(&hermes_config::hermes_home(), rest),
        "export" | "import" => profile_argv(&sub, rest).map_or_else(|| USAGE.into(), run_profile),
        _ => USAGE.into(),
    };
    emit_command_output(app, text);
    Ok(CommandResult::Handled)
}

/// Handle `reformed storage [--json]`, printing local disk usage for the active home.
pub fn handle_cli_storage(json: bool) {
    println!(
        "{}",
        storage::render_for_home(&hermes_config::hermes_home(), json)
    );
}

fn snapshot(home: &Path, args: &[&str]) -> String {
    let action = args.first().map(|s| s.to_ascii_lowercase());
    let rest = args.get(1..).unwrap_or_default();
    let action = action.as_deref().unwrap_or("list");
    // Resolved once, so every later check and open agrees: on Unix SQLite's no-follow open
    // refuses a link anywhere in a path, including above the home.
    let home = match fs::canonicalize(home) {
        Ok(home) => home,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return format!(
                "No state snapshots: the home folder {} does not exist.",
                home.display()
            )
        }
        Err(e) => {
            return format!(
                "Refused: the home folder {} cannot be resolved ({e}).",
                home.display()
            )
        }
    };
    let home = home.as_path();
    if action == "create" {
        return create(home, &rest.join(" "))
            .unwrap_or_else(|e| format!("Snapshot not created: {e}"));
    }
    let Ok(root) = confined(home, SNAPSHOTS) else {
        return LINKED_ROOT.into();
    };
    match action {
        "list" | "ls" => list(&root),
        "restore" | "rewind" => match rest.first() {
            Some(id) => restore(home, id).unwrap_or_else(|e| format!("Snapshot not restored: {e}")),
            None => format!(
                "Usage: /backup snapshot restore <id|number>{}",
                snapshot_ids(&root)
                    .first()
                    .map(|id| format!("\nMost recent: {}", printable(id)))
                    .unwrap_or_default()
            ),
        },
        "prune" => match rest.first().copied().map(decimal) {
            Some(None) => PRUNE_USAGE.into(),
            keep => {
                let keep = keep.flatten().unwrap_or(DEFAULT_KEEP);
                let pruned = prune(&root, keep);
                format!("Pruned {pruned} snapshot(s); kept the newest {keep}.")
            }
        },
        other => format!("Unknown snapshot subcommand '{other}'.\n{USAGE}"),
    }
}

/// `n` as a count when it is ASCII digits only, so `-1` and `+1` are refused, as upstream's
/// `isdecimal()` refuses them.
fn decimal(n: &str) -> Option<usize> {
    n.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| n.parse().ok())
        .flatten()
}

/// Published snapshot folders, newest first. Hidden or `.partial` names and symlinks are left out.
fn snapshot_ids(root: &Path) -> Vec<String> {
    let mut ids: Vec<String> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.') && !name.ends_with(".partial"))
        .collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids
}

fn list(root: &Path) -> String {
    let ids = snapshot_ids(root);
    if ids.is_empty() {
        return "No state snapshots yet. Create one with /backup snapshot create [label].".into();
    }
    let mut out = format!("State snapshots in {} (newest first):", root.display());
    for (n, id) in ids.iter().enumerate() {
        let m = read_manifest(&root.join(id)).unwrap_or_default();
        out.push_str(&format!(
            "\n  {:>3}  {:<35} {:>5} files {:>12} bytes  {}",
            n + 1,
            printable(id),
            m.file_count,
            m.total_size,
            printable(&m.label.unwrap_or_default())
        ));
    }
    out
}

fn read_manifest(snapshot: &Path) -> Result<Manifest, String> {
    let bytes = fs::read(confined(snapshot, MANIFEST)?)
        .map_err(|e| format!("cannot read {MANIFEST}: {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{MANIFEST} is unreadable: {e}"))
}

/// Removes the oldest snapshots beyond `keep`; returns how many went.
fn prune(root: &Path, keep: usize) -> usize {
    snapshot_ids(root)
        .iter()
        .skip(keep)
        .filter(|id| fs::remove_dir_all(root.join(id)).is_ok())
        .count()
}

fn create(home: &Path, label: &str) -> io::Result<String> {
    let root = home.join(SNAPSHOTS);
    private_dir(&root)?;
    // A label becomes part of a folder name, so it keeps only characters safe there.
    let label: String = label
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '_' | '-' => c,
            _ => '-',
        })
        .collect();
    let stamp = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S").to_string();
    let base = match label.as_str() {
        "" => stamp.clone(),
        label => format!("{stamp}-{label}"),
    };
    let id = free_id(&root, &base);
    let staging = root.join(format!(".{id}.{}.partial", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    private_dir(&staging)?;
    let (files, failed) = copy_state(home, &staging);
    if files.is_empty() {
        let _ = fs::remove_dir_all(&staging);
        return Ok(match failed.as_slice() {
            [] => hermes_config::i18n::t("cli.commands.snapshot.nothing_to_snapshot", &[]),
            _ => format!(
                "Snapshot aborted: no files captured; these files could not be copied: {}",
                failed.join(", ")
            ),
        });
    }
    let manifest = Manifest {
        id: id.clone(),
        timestamp: stamp,
        label: (!label.is_empty()).then_some(label),
        file_count: files.len(),
        total_size: files.values().sum(),
        files,
        failed,
    };
    publish(&staging, &root.join(&id), &manifest)?;
    let mut out = format!(
        "State snapshot created: {id} ({} files, {} bytes)\nRestore with: /backup snapshot restore {id}",
        manifest.file_count, manifest.total_size
    );
    match manifest.failed.as_slice() {
        [] => {
            prune(&root, DEFAULT_KEEP);
        }
        failed => out.push_str(&format!(
            "\nCould not copy these files: {}. Older snapshots were kept (auto-prune skipped).",
            failed.join(", ")
        )),
    }
    Ok(out)
}

/// Writes the manifest into `staging` and renames it to `dst`, removing `staging` on failure.
fn publish(staging: &Path, dst: &Path, manifest: &Manifest) -> io::Result<()> {
    let written = private_file(&staging.join(MANIFEST))
        .and_then(|file| Ok(serde_json::to_writer_pretty(file, manifest)?))
        .and_then(|()| fs::rename(staging, dst));
    if written.is_err() {
        // The staging folder holds copies of `.env` and `auth.json`; nothing else removes it.
        let _ = fs::remove_dir_all(staging);
    }
    written
}

/// `base`, else `base-2`, `base-3` and so on: the first name not taken in `root`.
fn free_id(root: &Path, base: &str) -> String {
    (1..)
        .map(|n| match n {
            1 => base.to_string(),
            n => format!("{base}-{n}"),
        })
        .find(|id| fs::symlink_metadata(root.join(id)).is_err())
        .unwrap_or_default()
}

/// Copies each present state file into `staging`. Returns the copied files with their sizes and
/// the files that could not be copied. A top-level link is read through, as upstream does;
/// links inside a state folder are skipped.
fn copy_state(home: &Path, staging: &Path) -> (BTreeMap<String, u64>, Vec<String>) {
    let mut files = BTreeMap::new();
    let mut failed = Vec::new();
    for rel in state_entries() {
        let rel = rel.as_str();
        let meta = match fs::metadata(home.join(rel)) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                failed.push(rel.to_string());
                continue;
            }
        };
        let entries = if meta.is_dir() {
            walk(&home.join(rel), rel, &mut failed)
        } else {
            meta.is_file()
                .then(|| rel.to_string())
                .into_iter()
                .collect()
        };
        for rel in entries {
            let dst = staging.join(&rel);
            let db = rel.ends_with(".db");
            if let Ok(size) = copy_one(&home.join(&rel), &dst, db) {
                files.insert(rel, size);
            } else {
                let _ = fs::remove_file(&dst);
                failed.push(rel);
            }
        }
    }
    (files, failed)
}

/// Regular files under `dir` as `rel/...` paths, skipping links and any `workspaces/` or
/// `attachments/` folder. A folder that cannot be listed is added to `failed`.
fn walk(dir: &Path, rel: &str, failed: &mut Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let listed = fs::read_dir(dir).and_then(|entries| {
        entries
            .map(|entry| entry.and_then(|e| Ok((e.file_type()?, e))))
            .collect::<io::Result<Vec<_>>>()
    });
    let Ok(listed) = listed else {
        failed.push(rel.to_string());
        return out;
    };
    for (kind, entry) in listed {
        let name = entry.file_name().to_string_lossy().into_owned();
        let child = format!("{rel}/{name}");
        if kind.is_dir() && name != "workspaces" && name != "attachments" {
            out.extend(walk(&entry.path(), &child, failed));
        } else if kind.is_file() {
            out.push(child);
        }
    }
    out
}

/// Copies one file, a database through SQLite's online backup so an open WAL is captured
/// consistently. The copy is a new file, owner-only from creation on Unix. Returns its size.
/// A database is read through a read-write connection (read-only when the file is), as closing a
/// read-only one leaves its `-wal` and `-shm` files beside a live database.
fn copy_one(src: &Path, dst: &Path, db: bool) -> io::Result<u64> {
    private_dir(dst.parent().unwrap_or(dst))?;
    if !db {
        return io::copy(&mut File::open(src)?, &mut private_file(dst)?);
    }
    private_file(dst)?;
    let read_write = OpenFlags::SQLITE_OPEN_READ_WRITE;
    db_into(src, read_write, dst, read_write)?;
    Ok(fs::metadata(dst)?.len())
}

/// Copies the database at `from` over the one at `to`, each opened with its flags.
fn db_into(from: &Path, from_flags: OpenFlags, to: &Path, to_flags: OpenFlags) -> io::Result<()> {
    Connection::open_with_flags(from, from_flags)
        .and_then(|source| whole_db(&source, &mut Connection::open_with_flags(to, to_flags)?))
        .map_err(io::Error::other)
}

/// Copies the whole of `from` into `to` in one backup step, so a busy writer cannot keep
/// restarting a page-by-page copy.
fn whole_db(from: &Connection, to: &mut Connection) -> rusqlite::Result<()> {
    let step = Backup::new(from, to)?.step(-1)?;
    let busy = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY);
    (step == StepResult::Done)
        .then_some(())
        .ok_or(rusqlite::Error::SqliteFailure(busy, None))
}

/// Creates `dir` and its missing parents, owner-only on Unix; existing folders keep their mode.
fn new_dirs(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(dir)
}

/// Creates `dir` and its missing parents owner-only and narrows an existing `dir`. A symlink or
/// a file there is refused, so nothing is written through a link.
fn private_dir(dir: &Path) -> io::Result<()> {
    if fs::symlink_metadata(dir).is_ok_and(|m| !m.is_dir()) {
        return Err(io::Error::other(format!(
            "{} is not a plain folder",
            dir.display()
        )));
    }
    new_dirs(dir)?;
    #[cfg(unix)]
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// A new file, owner-only from creation on Unix; an existing path is refused.
fn private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path)
}

/// `base/rel` for a `rel` of plain names that stays below `base`; see
/// [`hermes_config::join_confined`].
fn confined(base: &Path, rel: &str) -> Result<PathBuf, String> {
    hermes_config::join_confined(base, rel)
        .ok_or_else(|| format!("refused unsafe path '{}'", printable(rel)))
}

/// `text` with control characters, which could drive the terminal, shown as `?`.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Whether a gateway owns `home`: its `gateway.lock` is held (one that cannot be tested counts as
/// held), or a `gateway.pid` file exists, as a run that cannot take the lock still writes one.
fn gateway_owns(home: &Path) -> bool {
    #[cfg(unix)]
    if hermes_desktop_gateway::local::lock_held(home) {
        return true;
    }
    hermes_config::gateway_pid_path_in(home).exists()
}

/// Why a restore is refused whilst a gateway owns the home, and what to do.
/// Off Unix the gateway command cannot tell a live gateway from a stale pid file (it treats every
/// pid as gone and deletes the file), so the user is sent to end the process instead.
fn gateway_refusal(unix: bool) -> String {
    if unix {
        return "a gateway owns this home; stop it with `hermes gateway stop` first".into();
    }
    format!(
        "a gateway owns this home: end the gateway process itself (on this system the gateway \
         command cannot stop it), then delete {} in the home",
        hermes_config::gateway_pid_path_in("").display()
    )
}

/// `profile export|import` arguments for `/backup export [profile] [-o <file>]` or
/// `/backup import <file> [--name <profile>]`; `None` for a malformed line.
fn profile_argv(sub: &str, args: &[&str]) -> Option<Vec<String>> {
    let export = sub == "export";
    let flag = if export { "-o" } else { "--name" };
    let (mut words, mut value) = (Vec::new(), None);
    let mut args = args.iter();
    while let Some(word) = args.next() {
        if *word == flag {
            value = Some(*args.next()?);
        } else {
            words.push(*word);
        }
    }
    let mut argv = vec!["profile".to_string(), sub.to_string()];
    if export && words.len() > 1 || !export && words.is_empty() {
        return None;
    }
    // An archive path may hold spaces, as upstream allows.
    argv.extend((!words.is_empty()).then(|| words.join(" ")));
    if let Some(value) = value {
        argv.push(if export { "--output" } else { "--import-name" }.into());
        argv.push(value.into());
    }
    Some(argv)
}

/// Runs the `reformed` binary (`REFORMED_AGENT_BIN` when set, as the launcher reads it, else this
/// one) with `argv`, and returns what it printed.
fn run_profile(argv: Vec<String>) -> String {
    // nosemgrep: rust.lang.security.current-exe.current-exe
    let exe = std::env::var_os("REFORMED_AGENT_BIN")
        .map_or_else(std::env::current_exe, |bin| Ok(bin.into()));
    match exe.and_then(|exe| {
        std::process::Command::new(exe)
            .args(&argv)
            .stdin(std::process::Stdio::null())
            .output()
    }) {
        Ok(out) => format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
        .trim()
        .to_string(),
        Err(e) => format!("Could not run `profile {}`: {e}", argv[1]),
    }
}

mod put_back;
#[cfg(test)]
mod restore_tests;
#[cfg(test)]
mod state_tests;
mod storage;
#[cfg(test)]
mod tests;
