use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::ops::{Deref, DerefMut};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use hermes_core::git::{GitRead, LazyFetchGuard};
use hermes_core::subprocess::CommandNoWindowExt;

const ALLOWED_ENV: [&str; 8] = [
    "PATH", "HOME", "USER", "LOGNAME", "LANG", "TERM", "SHELL", "TMPDIR",
];

pub(crate) const GIT_OUTPUT_MAX_BYTES: usize = 4 * 1024 * 1024;

/// A prepared `git` command together with any kernel sandbox descriptor that must stay open until
/// `spawn()` completes.
pub(crate) struct SandboxedGit {
    pub(crate) cmd: Command,
    pub(crate) _guard: Option<OwnedFd>,
}

impl Deref for SandboxedGit {
    type Target = Command;

    fn deref(&self) -> &Self::Target {
        &self.cmd
    }
}

impl DerefMut for SandboxedGit {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.cmd
    }
}

/// The first executable `git` on `path_env`, as found there and canonicalized.
fn resolve_git_candidate_in(path_env: &OsStr) -> Option<(PathBuf, PathBuf)> {
    std::env::split_paths(path_env)
        .map(|dir| dir.join("git"))
        .filter(|cand| {
            std::fs::metadata(cand)
                .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
        })
        .find_map(|cand| {
            let canonical = std::fs::canonicalize(&cand).ok()?;
            Some((cand, canonical))
        })
}

pub(crate) fn resolve_git_binary_in(path_env: &OsStr) -> Option<PathBuf> {
    resolve_git_candidate_in(path_env).map(|(_, canonical)| canonical)
}

/// The git on `PATH`, as found there and canonicalized: only the canonical path is run.
#[cfg(target_vendor = "apple")]
pub(crate) fn resolve_git_candidate() -> Option<(PathBuf, PathBuf)> {
    resolve_git_candidate_in(&std::env::var_os("PATH")?)
}

pub(crate) fn resolve_git_binary() -> Option<PathBuf> {
    resolve_git_binary_in(&std::env::var_os("PATH")?)
}

fn read_guards(read: GitRead) -> &'static [&'static str] {
    match read {
        GitRead::Status => &["--ignore-submodules=dirty"],
        GitRead::Diff | GitRead::Log => &[
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=dirty",
        ],
        GitRead::RevParse | GitRead::LsFiles | GitRead::Branch | GitRead::Config => &[],
    }
}

pub(crate) fn apply_git_env(cmd: &mut Command, drivers: &BTreeSet<String>) {
    let preserved: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(k, _)| {
            k.to_str()
                .is_some_and(|s| ALLOWED_ENV.contains(&s) || s.starts_with("LC_"))
        })
        .collect();
    cmd.env_clear();
    cmd.envs(preserved);
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", "")
        .env("GIT_PAGER", "")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("GIT_SSH_COMMAND", "false")
        .env("GIT_EXTERNAL_DIFF", "")
        .env("GIT_NO_LAZY_FETCH", "1");
    let mut idx = 0usize;
    for driver in drivers {
        for (setting, val) in [
            ("clean", ""),
            ("smudge", ""),
            ("process", ""),
            ("required", "false"),
        ] {
            cmd.env(
                format!("GIT_CONFIG_KEY_{idx}"),
                format!("{driver}.{setting}"),
            )
            .env(format!("GIT_CONFIG_VALUE_{idx}"), val);
            idx += 1;
        }
    }
    cmd.env("GIT_CONFIG_COUNT", idx.to_string());
}

const ISOLATED_CONFIG_ARGS: &[&str] = &[
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "protocol.allow=never",
    "-c",
    "core.attributesfile=/dev/null",
    "-c",
    "core.excludesfile=/dev/null",
    "-c",
    "core.pager=cat",
    "-c",
    "diff.external=",
    "-c",
    "diff.orderFile=/dev/null",
    "-c",
    "mailmap.file=",
    "-c",
    "core.commentFile=",
    "-c",
    "blame.ignoreRevsFile=",
    "-c",
    "commit.template=",
    "-c",
    "core.sshCommand=false",
    "-c",
    "credential.helper=",
    "-c",
    "log.showSignature=false",
    "-c",
    "status.submoduleSummary=false",
    "-c",
    "diff.submodule=short",
    "-c",
    "submodule.recurse=false",
    "-c",
    "status.relativePaths=false",
    "-c",
    "diff.relative=false",
];

pub(crate) fn apply_git_isolation(
    cmd: &mut Command,
    guard: LazyFetchGuard,
    read: GitRead,
    drivers: &BTreeSet<String>,
) {
    apply_git_env(cmd, drivers);
    cmd.arg("--no-optional-locks");
    if guard == LazyFetchGuard::Flag {
        cmd.arg("--no-lazy-fetch");
    }
    cmd.args(ISOLATED_CONFIG_ARGS)
        .arg(read.name())
        .args(read_guards(read))
        .stdin(Stdio::null())
        .suppress_windows_console();
}

#[cfg(target_os = "linux")]
pub(crate) use super::git_sandbox_elf::sandbox_ready;
#[cfg(target_os = "linux")]
pub(crate) use super::git_sandbox_linux::build_sandboxed_command;
#[cfg(target_vendor = "apple")]
pub(crate) use super::git_sandbox_macos::sandbox_ready;

#[cfg(target_vendor = "apple")]
pub(crate) use super::git_sandbox_macos::build_sandboxed_command;

#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
pub(crate) fn build_sandboxed_command(
    _guard: LazyFetchGuard,
    _read: GitRead,
    _drivers: &BTreeSet<String>,
    _repo: &super::git::PinnedRepo,
    _refused: &[super::roots::RefusedEntry],
) -> Option<SandboxedGit> {
    None
}

/// No sandbox here, so no git starts, not even the version probe.
#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
pub(crate) fn sandbox_ready(
    _refused: &[super::roots::RefusedEntry],
    _tree_ids: &std::collections::HashSet<super::roots::DevIno>,
    _deadline: Instant,
) -> Option<LazyFetchGuard> {
    None
}

/// The lazy-fetch guard git supports, from `git --no-lazy-fetch version`, then `git version`,
/// each run by `run`, which runs git sandboxed. `None` for a git before 2.39.1 (see
/// `is_git_2_39_1_or_later`) or one that cannot run.
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
pub(crate) fn probe_guard(
    mut run: impl FnMut(&[&str]) -> Option<(bool, Vec<u8>)>,
) -> Option<LazyFetchGuard> {
    if run(&["--no-lazy-fetch", "version"]).is_some_and(|(ok, _)| ok) {
        return Some(LazyFetchGuard::Flag);
    }
    let (true, out) = run(&["version"])? else {
        return None;
    };
    hermes_core::git::is_git_2_39_1_or_later(&String::from_utf8_lossy(&out))
        .then_some(LazyFetchGuard::NoPromisorRemote)
}

pub(crate) struct ChildGroup {
    pub(crate) child: Option<Child>,
    pub(crate) pgid: libc::pid_t,
}

impl ChildGroup {
    pub(crate) fn new(child: Child) -> Self {
        let pgid = child.id() as libc::pid_t;
        Self {
            child: Some(child),
            pgid,
        }
    }

    fn kill_group(&mut self) -> bool {
        let pgid = std::mem::replace(&mut self.pgid, 0);
        let group = std::num::NonZeroI32::new(pgid)
            .filter(|pid| hermes_core::subprocess::validate_signal_group(pid.get()).is_ok());
        group.is_some_and(|pid| {
            // SAFETY: `pid` is the child's dedicated process group from `setpgid(0, 0)`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe { libc::killpg(pid.get(), libc::SIGKILL) == 0 }
        })
    }

    fn wait_until(&mut self, deadline: Instant) -> Option<std::process::ExitStatus> {
        let child = self.child.as_mut()?;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    self.child = None;
                    self.kill_group();
                    return Some(status);
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    self.kill_and_reap();
                    return None;
                }
            }
        }
    }

    pub(crate) fn kill_and_reap(&mut self) {
        let killed_pgid = self.kill_group();
        if let Some(mut child) = self.child.take() {
            if !killed_pgid {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGroup {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}

pub(crate) fn syscall_ok(ok: bool) -> std::io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

pub(crate) fn init_child_process_group() -> std::io::Result<()> {
    // SAFETY: `setpgid(0, 0)` is async-signal-safe and isolates child descendants into their own group.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    syscall_ok(unsafe { libc::setpgid(0, 0) } == 0)
}

/// Runs `cmd` in its own process group up to `deadline` and `GIT_OUTPUT_MAX_BYTES` stdout
/// cap, terminating the process group on timeout, oversized output, or early drop.
pub(crate) fn run_git_capped<S: AsRef<OsStr>>(
    mut cmd: SandboxedGit,
    args: &[S],
    deadline: Instant,
) -> Option<(bool, Vec<u8>)> {
    if Instant::now() >= deadline {
        return None;
    }
    cmd.args(args);
    // SAFETY: runs post-fork before exec; `init_child_process_group` executes async-signal-safe `setpgid`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        cmd.pre_exec(init_child_process_group);
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let mut group = ChildGroup::new(child);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let res = stdout
            .take(GIT_OUTPUT_MAX_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .map(|_| buf);
        let _ = tx.send(res);
    });
    let status = group.wait_until(deadline)?;
    let rem = deadline.checked_duration_since(Instant::now())?;
    let stdout = rx.recv_timeout(rem).ok()?.ok()?;
    group.kill_and_reap();
    if stdout.len() > GIT_OUTPUT_MAX_BYTES {
        return None;
    }
    Some((status.success(), stdout))
}
