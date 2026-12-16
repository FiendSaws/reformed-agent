//! Local mode: the runtime `reformed gateway run` hosts for Hermes Desktop on this machine, and the
//! discovery `reformed gateway ensure` runs (upstream v0.23.2 gateway/control_socket.py,
//! hermes_cli/gateway_runtime.py and gateway_runtime_cli.py; the desktop's side is
//! apps/desktop/electron/local-gateway.ts).
//!
//! One runtime serves each home on loopback with one-use tickets. Unix uses a private
//! control socket, a lock file and a state file. Windows uses a local named pipe, verifies
//! both peers and keeps the name claimed across connections.
//! A ticket is then a one-use, 30-second bearer credential, as upstream's: the loopback routes
//! check the ticket, not who presents it.
//!
//! shortcut: one profile a process (no multiplexer); no long-path socket pointer (where the
//! socket path would pass 103 bytes, `gateway run` runs without local mode and ensure answers
//! `control_path_too_long`); tickets only for the socket and REST routes this gateway serves (not
//! upstream's `native-profile-create` and `native-profile-registry`: it serves no profile
//! routes); no restart drain or update fence; no code identity (`code_sha` null, which the
//! desktop attaches to as-is). Browser control is Unix only.

#[cfg(unix)]
use std::fs::canonicalize as resolve_home;
#[cfg(unix)]
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
#[cfg(unix)]
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use hermes_config::owner_only::local_pipe::{canonical_home as resolve_home, MAX_LINE};
#[cfg(windows)]
use windows::{discover, serve_control, spawn};
#[cfg(windows)]
pub use windows::{request_shutdown, running_pid};

use crate::tickets::{Purpose, Tickets, TICKET_TTL};
use crate::{router, Auth, Chat, Extras};

/// The capability the desktop requires (`assertLocalGatewayEndpoint`).
const CAPABILITY: &str = "session-authority-v1";
#[cfg(unix)]
const SOCKET: &str = "gateway.sock";
#[cfg(unix)]
const LOCK: &str = "gateway.lock";
#[cfg(unix)]
const STATE: &str = "gateway_state.json";
/// Longest socket path every Unix accepts (macOS's 104-byte `sun_path`, with its NUL).
#[cfg(unix)]
const MAX_SOCKET_PATH: usize = 103;
/// Longest request or reply line on the control socket.
#[cfg(unix)]
const MAX_LINE: usize = 64 << 10;
/// How long one control connection may take to send its line or read the reply.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
/// Longest `detail` an ensure verdict carries.
const MAX_DETAIL: usize = 500;

/// A local runtime: from [`claim`], a held home; after [`LocalRuntime::serve`], a served one.
/// Dropping it stops the server and releases the profile's lock or pipe.
pub struct LocalRuntime {
    home: PathBuf,
    api_origin: String,
    instance_id: String,
    /// Files this runtime created, with the device and inode it created, so a file another
    /// owner wrote since is left alone.
    #[cfg(unix)]
    files: Vec<(PathBuf, (u64, u64))>,
    tasks: Vec<tokio::task::AbortHandle>,
    /// Shared with the control socket and the router, so connections accepted before a stop
    /// mint and redeem nothing after it.
    tickets: Arc<Tickets>,
    /// `gateway.lock`, whose `flock` is released after the files go.
    #[cfg(unix)]
    lock: std::fs::File,
    #[cfg(windows)]
    pipe: Arc<windows::Claim>,
}

impl LocalRuntime {
    /// Empty until [`LocalRuntime::serve`].
    pub fn api_origin(&self) -> &str {
        &self.api_origin
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    /// Withdraws local mode: closes the tickets, stops accepting and removes the socket and state
    /// file, so ensure cannot report a stopping host ready, whilst the home stays claimed until
    /// this drops. Connections accepted earlier still answer, as draining, and redeem nothing;
    /// a WebSocket session opened earlier runs until the process exits.
    pub fn stop_serving(&mut self) {
        self.tickets.close();
        for task in self.tasks.drain(..) {
            task.abort();
        }
        #[cfg(unix)]
        for (path, identity) in self.files.drain(..).rev() {
            if file_identity(&path).ok() == Some(identity) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

impl Drop for LocalRuntime {
    fn drop(&mut self) {
        self.stop_serving();
        // The lock file stays, emptied of its pid: unlinking the inode this still locks would let
        // a new claimant lock a fresh one at the path whilst cleanup still owns the home.
        #[cfg(unix)]
        let _ = self.lock.set_len(0);
        // A forked child may retain the descriptor until exec. Release the flock even then.
        #[cfg(unix)]
        let _ = self.lock.unlock();
    }
}

#[cfg(unix)]
fn file_identity(path: &Path) -> std::io::Result<(u64, u64)> {
    let meta = std::fs::symlink_metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

/// The uid of the process at the other end of `stream`.
#[cfg(unix)]
fn peer_uid(stream: &std::os::unix::net::UnixStream) -> std::io::Result<u32> {
    peer_uid_fd(stream.as_raw_fd())
}

#[cfg(unix)]
fn peer_uid_fd(fd: std::os::unix::io::RawFd) -> std::io::Result<u32> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: getsockopt writes at most `len` bytes into `cred`, which outlives the call.
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if rc == 0 {
            Ok(cred.uid)
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let (mut uid, mut gid) = (0, 0);
        // SAFETY: getpeereid writes the 2 ids it is given.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } == 0 {
            Ok(uid)
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
}

#[cfg(unix)]
fn own_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// Upstream's private-home rule for minting: a directory owned by this user that neither its
/// group nor other users can write (`home_mode_unsafe` admits a private group; this does not).
#[cfg(unix)]
fn check_home(home: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(home)
        .map_err(|e| format!("cannot read the Hermes home {}: {e}", home.display()))?;
    if !meta.is_dir() {
        return Err(format!(
            "the Hermes home {} is not a directory",
            home.display()
        ));
    }
    if meta.uid() != own_uid() {
        return Err(format!(
            "the Hermes home {} is owned by uid {}, not this user (uid {})",
            home.display(),
            meta.uid(),
            own_uid()
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!(
            "the Hermes home {} is writable by other users (mode {:o}): run chmod go-w on it",
            home.display(),
            meta.mode() & 0o777
        ));
    }
    Ok(())
}

/// Publishes the complete running state and returns its identity for shutdown.
#[cfg(unix)]
fn publish_state(home: &Path) -> std::io::Result<(u64, u64)> {
    let staged = home.join(format!(".{STATE}.{}", uuid::Uuid::new_v4().simple()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)?;
    let result = (|| {
        let state = json!({"gateway_state": "running", "pid": std::process::id()});
        serde_json::to_writer(&mut file, &state)?;
        file.sync_all()?;
        let metadata = file.metadata()?;
        std::fs::rename(&staged, home.join(STATE))?;
        Ok((metadata.dev(), metadata.ino()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    result
}

/// A non-blocking `flock` of `operation` (`LOCK_EX` or `LOCK_SH`) on `file`: true when taken,
/// false when another descriptor holds it.
#[cfg(unix)]
fn try_flock(file: &std::fs::File, operation: libc::c_int) -> std::io::Result<bool> {
    // SAFETY: flock on a descriptor `file` keeps open; LOCK_NB makes it return at once.
    if unsafe { libc::flock(file.as_raw_fd(), operation | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(false)
    } else {
        Err(err)
    }
}

/// Opens `<home>/gateway.lock` without following a link or blocking on a FIFO, and accepts only
/// a regular file this user owns, so a planted link cannot turn the record this writes on another
/// file. A second hard link counts only where other users can write the home: in a private home
/// only this user can have placed the file, and another user may raise its link count from
/// elsewhere (upstream refuses any second link).
#[cfg(unix)]
fn open_lock(home: &Path, create: bool) -> std::io::Result<std::fs::File> {
    let path = &home.join(LOCK);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    let shared_home = || check_home(home).is_err();
    if !meta.is_file() || meta.uid() != own_uid() || (meta.nlink() != 1 && shared_home()) {
        return Err(std::io::Error::other(format!(
            "{} is not a regular file owned by this user, with one link in a shared home",
            path.display()
        )));
    }
    // A lock an older build created under the umask keeps its mode, as creation sets it only
    // once: the claim narrows it, through this descriptor (upstream `_private_lock`). A probe
    // leaves it, so a lock it cannot narrow (a read-only mount) does not refuse the home.
    if create && meta.mode() & 0o077 != 0 {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// True while a runtime holds `<home>/gateway.lock`. A lock that cannot be tested reads as held,
/// so a caller waits rather than starting a second owner.
#[cfg(unix)]
pub fn lock_held(home: &Path) -> bool {
    !matches!(lock_holder(home), Ok(LockHolder::Free))
}

/// Who holds `<home>/gateway.lock`.
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
pub enum LockHolder {
    /// No runtime: there is no lock file, or nothing holds it.
    Free,
    /// A runtime, and the pid its record names (none while the record is empty, between owners).
    Held(Option<u32>),
}

/// Who holds `<home>/gateway.lock`, or why the lock cannot be used safely: a link, a FIFO,
/// another user's file or no `flock`.
#[cfg(unix)]
pub fn lock_holder(home: &Path) -> Result<LockHolder, String> {
    let path = home.join(LOCK);
    match open_lock(home, false) {
        // A shared lock taken here is released when `file` closes.
        Ok(mut file) => try_flock(&file, libc::LOCK_SH)
            .map(|taken| {
                if taken {
                    LockHolder::Free
                } else {
                    LockHolder::Held(record_pid(&mut file))
                }
            })
            .map_err(|e| format!("cannot lock {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(LockHolder::Free),
        Err(e) => Err(format!("cannot use {}: {e}", path.display())),
    }
}

/// The pid the lock's record names, read from the start of `file`.
#[cfg(unix)]
fn record_pid(file: &mut std::fs::File) -> Option<u32> {
    let mut record = String::new();
    file.read_to_string(&mut record).ok()?;
    let pid = serde_json::from_str::<Value>(&record).ok()?["pid"].as_u64()?;
    u32::try_from(pid).ok()
}

/// How many times a claim tries a lock held by another descriptor, 20 ms apart: an ensure probing
/// it, or a child forked elsewhere in this process that has not exec'd yet, holds it a moment.
#[cfg(unix)]
const CLAIM_ATTEMPTS: u32 = 10;

/// Claims the home: an exclusive `flock` on `<home>/gateway.lock`, held for the runtime's life
/// and released by the kernel when the process ends, so neither a crash nor a reused pid leaves a
/// lock that reads as live. The file names the owner's pid, which upstream's e2e census reads.
/// None, with a warning, when the lock cannot be used safely: a refused file, or a file system
/// with no `flock` (some network mounts).
#[cfg(unix)]
fn claim_lock(home: &Path) -> Result<Option<std::fs::File>, String> {
    claim_lock_with(home, |f| try_flock(f, libc::LOCK_EX), file_identity)
}

#[cfg(unix)]
fn claim_lock_with(
    home: &Path,
    flock: impl Fn(&std::fs::File) -> std::io::Result<bool>,
    identity: impl Fn(&Path) -> std::io::Result<(u64, u64)>,
) -> Result<Option<std::fs::File>, String> {
    let path = home.join(LOCK);
    for attempt in 1..=CLAIM_ATTEMPTS {
        let mut file = match open_lock(home, true) {
            Ok(file) => file,
            Err(e) => {
                tracing::warn!("cannot use {}: {e}", path.display());
                return Ok(None);
            }
        };
        match flock(&file) {
            Ok(true) => {}
            Ok(false) if attempt < CLAIM_ATTEMPTS => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            Ok(false) => {
                return Err(format!(
                    "a gateway is already running for {}{}",
                    home.display(),
                    record_pid(&mut file)
                        .map(|p| format!(" (pid {p})"))
                        .unwrap_or_default()
                ));
            }
            Err(e) => {
                tracing::warn!("cannot lock {}: {e}", path.display());
                return Ok(None);
            }
        }
        let meta = file
            .metadata()
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        // Someone may have removed or replaced the file this opened: lock the one at the path.
        if identity(&path).ok() != Some((meta.dev(), meta.ino())) {
            continue;
        }
        let record =
            json!({"pid": std::process::id(), "kind": "hermes-gateway", "hermes_home": home});
        file.set_len(0)
            .and_then(|()| file.write_all(record.to_string().as_bytes()))
            .and_then(|()| file.sync_all())
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        return Ok(Some(file));
    }
    Err(format!(
        "cannot claim {}: it was replaced while claiming",
        path.display()
    ))
}

/// Whether `home`'s control socket path fits a Unix socket address (see [`MAX_SOCKET_PATH`]).
#[cfg(unix)]
pub fn control_socket_fits(home: &Path) -> bool {
    let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    staging_socket(&home, "000000").as_os_str().len() <= MAX_SOCKET_PATH
}

/// Where the control socket is bound before it moves into place: the longest path this binds.
#[cfg(unix)]
fn staging_socket(home: &Path, tag: &str) -> PathBuf {
    home.join(format!(".g{tag}")).join(SOCKET)
}

/// Removes the staging folders a bind killed part-way left in `home` (`.g` and 6 lowercase hex
/// digits, owned by this user). Only the lock holder binds, so none is in use; a home other users
/// can write is left alone, as a folder there could be swapped for a link.
#[cfg(unix)]
fn sweep_staging(home: &Path) {
    if check_home(home).is_ok() {
        sweep_staging_dir(home);
    }
}

#[cfg(unix)]
fn sweep_staging_dir(home: &Path) {
    let Ok(entries) = std::fs::read_dir(home) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(tag) = name.to_str().and_then(|n| n.strip_prefix(".g")) else {
            continue;
        };
        if tag.len() != 6 || !tag.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            continue;
        }
        let dir = entry.path();
        // The socket is unlinked through the folder this opened without following a link, so a
        // folder swapped for a link after the check cannot point the unlink elsewhere; rmdir
        // follows no link either.
        let Ok(folder) = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&dir)
        else {
            continue;
        };
        if folder.metadata().is_ok_and(|m| m.uid() == own_uid()) {
            // SAFETY: unlinkat on a descriptor `folder` keeps open, with a NUL-terminated name.
            unsafe { libc::unlinkat(folder.as_raw_fd(), c"gateway.sock".as_ptr(), 0) };
            let _ = std::fs::remove_dir(&dir);
        }
    }
}

/// Binds the control socket in a fresh private folder, makes it 0600 and moves it into place, so
/// it is never reachable with looser permissions, and a stale socket or link there is replaced.
#[cfg(unix)]
fn bind_control(home: &Path) -> Result<(tokio::net::UnixListener, (u64, u64)), String> {
    let target = home.join(SOCKET);
    let staged = staging_socket(home, &uuid::Uuid::new_v4().simple().to_string()[..6]);
    let staging = staged.parent().unwrap_or(home).to_path_buf();
    if staged.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(format!(
            "the control socket path {} is longer than {MAX_SOCKET_PATH} bytes; use a shorter HERMES_HOME",
            staged.display()
        ));
    }
    sweep_staging(home);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&staging)
        .map_err(|e| format!("cannot create {}: {e}", staging.display()))?;
    let result = (|| {
        let listener = std::os::unix::net::UnixListener::bind(&staged)
            .map_err(|e| format!("cannot bind {}: {e}", staged.display()))?;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("cannot restrict {}: {e}", staged.display()))?;
        if let Ok(old) = std::fs::symlink_metadata(&target) {
            ensure_own_target(&target, old.uid())?;
        }
        std::fs::rename(&staged, &target)
            .map_err(|e| format!("cannot publish {}: {e}", target.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("cannot use {}: {e}", target.display()))?;
        let identity =
            file_identity(&target).map_err(|e| format!("cannot read {}: {e}", target.display()))?;
        let listener = tokio::net::UnixListener::from_std(listener)
            .map_err(|e| format!("cannot use {}: {e}", target.display()))?;
        Ok((listener, identity))
    })();
    let _ = std::fs::remove_file(&staged);
    let _ = std::fs::remove_dir(&staging);
    result
}

/// Claims `home`, publishes the running state and starts serving requests.
pub fn start(home: &Path, chat: Chat) -> Result<LocalRuntime, String> {
    let mut runtime = claim(home)?
        .ok_or_else(|| format!("{}/gateway.lock cannot be used safely", home.display()))?;
    runtime.serve(chat)?;
    Ok(runtime)
}

/// Claims `home` for one runtime without serving it yet, creating it owner-only when it does not
/// exist. While claimed and unserved, ensure
/// waits, so a host can finish starting (say, write the pid file `gateway stop` reads) before
/// [`LocalRuntime::serve`] makes it ready.
/// None when `gateway.lock` cannot be used safely (see the warning logged): the host then runs
/// without local mode.
pub fn claim(home: &Path) -> Result<Option<LocalRuntime>, String> {
    // A machine with no profile yet has no home: create it owner-only. An existing home is
    // left as it is (`check_home` and `claim_lock` judge it).
    if !home.exists() {
        hermes_config::create_dir_owner_only(home)
            .map_err(|e| format!("cannot create the Hermes home {}: {e}", home.display()))?;
    }
    let home = resolve_home(home)
        .map_err(|e| format!("cannot resolve the Hermes home {}: {e}", home.display()))?;
    #[cfg(unix)]
    let Some(lock) = claim_lock(&home)?
    else {
        return Ok(None);
    };
    #[cfg(windows)]
    let pipe = Arc::new(
        windows::Claim::new(&home)
            .map_err(|e| format!("cannot claim the local gateway pipe: {e}"))?,
    );
    Ok(Some(LocalRuntime {
        home,
        api_origin: String::new(),
        instance_id: uuid::Uuid::new_v4().simple().to_string(),
        #[cfg(unix)]
        files: Vec::new(),
        tasks: Vec::new(),
        tickets: Arc::default(),
        #[cfg(unix)]
        lock,
        #[cfg(windows)]
        pipe,
    }))
}

impl LocalRuntime {
    #[cfg(unix)]
    fn publish_control(&mut self, origin: String) -> Result<tokio::net::UnixListener, String> {
        let (control, identity) = bind_control(&self.home)?;
        self.files.push((self.home.join(SOCKET), identity));
        let state_path = self.home.join(STATE);
        let identity = publish_state(&self.home)
            .map_err(|e| format!("cannot write {}: {e}", state_path.display()))?;
        self.files.push((state_path, identity));
        self.api_origin = origin;
        Ok(control)
    }

    /// Serves the claimed home inside a Tokio runtime. The state file is complete
    /// before the control socket can report that the gateway is ready.
    pub fn serve(&mut self, chat: Chat) -> Result<(), String> {
        let home = self.home.clone();
        // The Webapp's address when `webapp.enabled` asks for it, else a free 127.0.0.1 port.
        #[cfg(unix)]
        let (listener, webapp) = crate::webapp::bind(&home)?;
        #[cfg(windows)]
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .map_err(|e| format!("cannot bind the local gateway: {e}"))?;
        let listener = listener
            .set_nonblocking(true)
            .and_then(|()| tokio::net::TcpListener::from_std(listener))
            .map_err(|e| format!("cannot serve the bound listener: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("cannot read the bound address: {e}"))?
            .port();
        #[cfg(unix)]
        let control = self.publish_control(webapp.native_origin())?;
        #[cfg(windows)]
        let control = {
            self.api_origin = format!("http://127.0.0.1:{port}");
            Arc::clone(&self.pipe)
        };

        let tickets = Arc::clone(&self.tickets);
        let extras = Extras {
            home: Some(home.clone()),
            #[cfg(unix)]
            webapp: Some(Arc::clone(&webapp)),
            private: None,
        };
        let app = router(Auth::Native(Arc::clone(&tickets)), port, chat, extras)
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        // Spawned directly as an AbortHandle: axum::serve on a bound loopback listener runs until
        // aborted on LocalRuntime shutdown.
        self.tasks.push(
            tokio::spawn(std::future::IntoFuture::into_future(axum::serve(
                listener, app,
            )))
            .abort_handle(),
        );
        let control_state = Arc::new(Control {
            home,
            instance_id: self.instance_id.clone(),
            api_origin: self.api_origin.clone(),
            tickets,
            #[cfg(unix)]
            webapp,
        });
        self.tasks
            .push(tokio::spawn(serve_control(control, control_state)).abort_handle());
        Ok(())
    }
}

struct Control {
    home: PathBuf,
    instance_id: String,
    api_origin: String,
    tickets: Arc<Tickets>,
    #[cfg(unix)]
    webapp: Arc<crate::webapp::Webapp>,
}

#[cfg(unix)]
async fn serve_control(listener: tokio::net::UnixListener, control: Arc<Control>) {
    loop {
        handle_accepted(listener.accept().await, &control).await;
    }
}

#[cfg(unix)]
async fn handle_accepted(
    accepted: std::io::Result<(tokio::net::UnixStream, tokio::net::unix::SocketAddr)>,
    control: &Arc<Control>,
) {
    match accepted {
        Ok((stream, _)) => {
            let control = Arc::clone(control);
            tokio::spawn(async move {
                let _ = tokio::time::timeout(CONTROL_TIMEOUT, answer_connection(stream, &control))
                    .await;
            });
        }
        // Out of descriptors, say: try again shortly instead of spinning.
        Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
    }
}

#[cfg(unix)]
async fn answer_connection(stream: tokio::net::UnixStream, control: &Control) {
    let peer_ok = stream.peer_cred().is_ok_and(|cred| cred.uid() == own_uid())
        && check_home(&control.home).is_ok();
    let (read, mut write) = stream.into_split();
    let mut line = Vec::new();
    let mut reader = tokio::io::BufReader::new(read).take(MAX_LINE as u64 + 1);
    if reader.read_until(b'\n', &mut line).await.is_err() || line.len() > MAX_LINE {
        return;
    }
    let mut reply = control.answer(&line, peer_ok).to_string();
    reply.push('\n');
    let _ = write.write_all(reply.as_bytes()).await;
}

impl Control {
    /// One request line to one reply, as upstream's `handle_request_line`.
    fn answer(&self, raw: &[u8], peer_ok: bool) -> Value {
        let request: Option<Map<String, Value>> = serde_json::from_slice(raw).ok();
        let id = request.as_ref().and_then(|r| r.get("id")).cloned();
        let verb = request
            .as_ref()
            .and_then(|r| r.get("verb"))
            .and_then(Value::as_str);
        let result = match (verb, &request) {
            (Some("identify"), _) => Ok(self.identify()),
            (Some("session-ticket"), Some(request)) => self.session_ticket(request, peer_ok),
            #[cfg(windows)]
            (Some("stop"), Some(request))
                if peer_ok
                    && request.get("protocol") == Some(&json!(1))
                    && request.get("params")
                        == Some(&json!({
                            "profile_id": self.home, "instance_id": self.instance_id,
                        })) =>
            {
                Ok(json!({"stopping": true}))
            }
            #[cfg(unix)]
            (
                Some(verb @ ("webapp-status" | "webapp-launch" | "webapp-sign-out")),
                Some(request),
            ) => self.webapp.control(verb, request, peer_ok),
            _ => Err(format!("unknown verb: {}", verb.unwrap_or("none"))),
        };
        let mut reply = match result {
            Ok(result) => json!({"ok": true, "protocol": 1, "result": result}),
            Err(error) => json!({"ok": false, "protocol": 1, "error": error}),
        };
        if let Some(id) = id.filter(|id| !id.is_null()) {
            reply["id"] = id;
        }
        reply
    }

    fn identify(&self) -> Value {
        let home = self.home.to_string_lossy();
        json!({
            "protocol": 1,
            "pid": std::process::id(),
            "hermes_home": home,
            "supervisor": "none",
            "launch_supervisor": "manual",
            "runtime_protocol": 1,
            // A stopping owner's open connections still answer, as upstream's draining owner.
            "state": if self.tickets.is_closed() { "draining" } else { "ready" },
            "instance_id": self.instance_id,
            "authority_epoch": 1,
            "api_origin": self.api_origin,
            "served_profiles": [{"home": home, "profile_id": home}],
            "capabilities": [CAPABILITY],
        })
    }

    /// Upstream's `_session_ticket` checks, narrowed to what this runtime serves: one home, the
    /// `interactive` and `native-http` purposes, and no forwarded subject.
    fn session_ticket(&self, request: &Map<String, Value>, peer_ok: bool) -> Result<Value, String> {
        if !peer_ok {
            return Err("PermissionError: authenticated runtime bootstrap unavailable".into());
        }
        let envelope_ok = request
            .keys()
            .all(|k| ["protocol", "verb", "id", "params"].contains(&k.as_str()))
            && request.get("protocol").and_then(Value::as_u64) == Some(1);
        let params = request.get("params").and_then(Value::as_object);
        let (true, Some(params)) = (envelope_ok, params) else {
            return Err("PermissionError: invalid bootstrap envelope".into());
        };
        let text = |key: &str| params.get(key).and_then(Value::as_str);
        let known = [
            "profile_id",
            "instance_id",
            "purpose",
            "scope",
            "restart_wait",
        ];
        let purpose = match text("purpose") {
            Some("interactive") => Some(Purpose::Interactive),
            Some("native-http") => Some(Purpose::NativeHttp),
            _ => None,
        };
        let scope_ok = match params.get("scope") {
            None => true,
            Some(scope) => {
                *scope == "profile" || (*scope == "host" && purpose == Some(Purpose::Interactive))
            }
        };
        let (Some(profile_id), Some(instance_id), Some(purpose)) =
            (text("profile_id"), text("instance_id"), purpose)
        else {
            return Err("PermissionError: invalid bootstrap parameters".into());
        };
        if !params.keys().all(|k| known.contains(&k.as_str()))
            || !scope_ok
            || params.get("restart_wait").is_some_and(|w| *w != "refuse")
        {
            return Err("PermissionError: invalid bootstrap parameters".into());
        }
        if instance_id != self.instance_id {
            return Err("PermissionError: stale runtime instance".into());
        }
        if Path::new(profile_id) != self.home {
            return Err("PermissionError: profile not served by this gateway".into());
        }
        let ticket = self.tickets.mint(purpose)?;
        Ok(json!({
            "ticket": ticket,
            "expires_in_seconds": TICKET_TTL.as_secs(),
            "instance_id": self.instance_id,
            "profile_id": profile_id,
            "runtime_protocol": 1,
        }))
    }
}

/// `reformed gateway ensure`'s answer (upstream `GatewayDiscovery` and its JSON).
#[derive(Debug)]
pub struct Verdict {
    state: &'static str,
    reason_code: Option<&'static str>,
    detail: Option<String>,
    endpoint: Option<Value>,
}

impl Verdict {
    fn pending(state: &'static str) -> Self {
        Self {
            state,
            reason_code: None,
            detail: None,
            endpoint: None,
        }
    }

    /// Upstream's bare `inaccessible`: a state with no reason code.
    #[cfg(unix)]
    fn inaccessible(detail: String) -> Self {
        Self {
            state: "inaccessible",
            reason_code: None,
            detail: Some(detail.chars().take(MAX_DETAIL).collect()),
            endpoint: None,
        }
    }

    fn refused(state: &'static str, reason_code: &'static str, detail: Option<String>) -> Self {
        Self {
            state,
            reason_code: Some(reason_code),
            detail: detail.map(|d| d.chars().take(MAX_DETAIL).collect()),
            endpoint: None,
        }
    }

    /// One compact line with sorted keys, as `json.dumps(..., separators=(",", ":"),
    /// sort_keys=True)`. `client_code_sha` is null: this build names no code identity.
    pub fn to_json(&self) -> String {
        // Written in key order, so the output is sorted whatever serde_json's map type.
        json!({
            "client_code_sha": null,
            "detail": self.detail,
            "endpoint": self.endpoint,
            "reason_code": self.reason_code,
            "state": self.state,
        })
        .to_string()
    }

    /// Upstream's `ensure_exit_code`.
    pub fn exit_code(&self) -> i32 {
        match (self.state, self.reason_code) {
            (_, Some("deadline")) => 5,
            (_, Some("authorization" | "profile_mismatch")) => 4,
            ("ready", _) => 0,
            ("incompatible", _) => 3,
            ("draining", _) => 6,
            ("starting" | "absent", _) => 5,
            _ => 7,
        }
    }
}

enum Discovery {
    Found(Verdict),
    /// A live lock holder has not answered yet.
    Starting,
    Absent,
}

/// Finds the runtime for `home`, starts `command` once when there is none, and waits for it to
/// answer until `timeout` passes (upstream `ensure_gateway_runtime`). The command runs
/// in its own process group with no stdin. Unix appends the output to the profile's
/// `logs/gateway-stdio.log`. Windows detaches all 3 standard streams.
pub fn ensure(home: &Path, timeout: Duration, command: Command) -> Verdict {
    // A timeout past what an Instant holds waits a year instead.
    let deadline = Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(365 * 86_400));
    let home = match resolve_home(home) {
        Ok(home) => home,
        Err(e) => {
            return Verdict::refused("inaccessible", "invalid_home", Some(format!("{e}")));
        }
    };
    #[cfg(unix)]
    if !control_socket_fits(&home) {
        return Verdict::refused(
            "inaccessible",
            "control_path_too_long",
            Some(format!(
                "the control socket path under {} would be longer than {MAX_SOCKET_PATH} bytes; use a shorter HERMES_HOME",
                home.display()
            )),
        );
    }
    wait_for_runtime(&home, deadline, command)
}

fn wait_for_runtime(home: &Path, deadline: Instant, mut command: Command) -> Verdict {
    let mut started: Option<Started> = None;
    let mut delay = Duration::from_millis(25);
    loop {
        // Polled before discovering: an exit seen first, then no owner, cannot be a child that
        // published its owner a moment later.
        let exited = started
            .as_mut()
            .and_then(|started| started.child.try_wait().ok().flatten());
        #[cfg(unix)]
        let discovery = discover(home);
        #[cfg(windows)]
        let discovery = discover(home, deadline.saturating_duration_since(Instant::now()));
        match discovery {
            Discovery::Found(verdict) => return verdict,
            Discovery::Starting => {}
            Discovery::Absent if started.is_none() => match spawn(home, &mut command) {
                Ok(child) => started = Some(child),
                Err(e) => {
                    return Verdict::refused(
                        "inaccessible",
                        "runtime_start_failed",
                        Some(e.to_string()),
                    )
                }
            },
            Discovery::Absent => {
                if let (Some(_started), Some(status)) = (&started, exited) {
                    let detail = format!("the gateway exited ({status})");
                    #[cfg(unix)]
                    let detail = format!(
                        "{detail}: {}",
                        log_tail(&_started.log_path, _started.offset)
                    );
                    return Verdict::refused("inaccessible", "runtime_exited", Some(detail));
                }
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return Verdict::refused("starting", "deadline", None);
        }
        std::thread::sleep(delay.min(deadline - now));
        delay = (delay * 3 / 2).min(Duration::from_millis(50));
    }
}

/// What the gateway ensure starts must not inherit from the caller that asked for it (upstream
/// `gateway_runtime_start.py`: `DAEMON_STRIPPED_ENV`, its `SUPERVISOR_MARKER_ENV` and the
/// session variables of `gateway/session_context.py`). One launch's policy, session and pins
/// would otherwise hold for every later session of the shared runtime, and a supervisor's
/// markers would make it believe the supervisor started it.
const DAEMON_STRIPPED_ENV: &[&str] = &[
    "HERMES_PROFILE",
    "HERMES_YOLO_MODE",
    "HERMES_IGNORE_RULES",
    "HERMES_SAFE_MODE",
    "HERMES_IGNORE_USER_CONFIG",
    "HERMES_ACCEPT_HOOKS",
    "HERMES_SESSION_SOURCE",
    "TERMINAL_CWD",
    "HERMES_KANBAN_TASK",
    "HERMES_KANBAN_WORKSPACE",
    "HERMES_KANBAN_BRANCH",
    "HERMES_KANBAN_RUN_ID",
    "HERMES_KANBAN_CLAIM_LOCK",
    "HERMES_KANBAN_CLAIM_TTL_SECONDS",
    "HERMES_KANBAN_GOAL_MODE",
    "HERMES_KANBAN_GOAL_MAX_TURNS",
    "HERMES_KANBAN_DB",
    "HERMES_KANBAN_WORKSPACES_ROOT",
    "HERMES_KANBAN_BOARD",
    "HERMES_TENANT",
    "HERMES_SESSION_SOURCE_EXPLICIT",
    "HERMES_TURN_AUTHOR",
    "HERMES_INTERACTIVE",
    "HERMES_GATEWAY_SESSION",
    "HERMES_SINGLE_QUERY_SESSION",
    "HERMES_EPHEMERAL_SYSTEM_PROMPT",
    "HERMES_PREFILL_MESSAGES_FILE",
    "HERMES_INFERENCE_PROVIDER",
    "HERMES_ENABLE_PROJECT_PLUGINS",
    "HERMES_TUI_CLIENT_ENV",
    // Supervisor markers.
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "XPC_SERVICE_NAME",
    "LAUNCHD_SOCKET",
    "HERMES_LAUNCHD_LABEL",
    "HERMES_GATEWAY_EXTERNAL_SUPERVISOR",
    "HERMES_SUPERVISED_CHILD",
    "NOTIFY_SOCKET",
    "WATCHDOG_USEC",
    "WATCHDOG_PID",
    // The launching turn's session.
    "HERMES_SESSION_PLATFORM",
    "HERMES_SESSION_CHAT_ID",
    "HERMES_SESSION_CHAT_TYPE",
    "HERMES_SESSION_CHAT_NAME",
    "HERMES_SESSION_THREAD_ID",
    "HERMES_SESSION_USER_ID",
    "HERMES_SESSION_USER_ID_ALT",
    "HERMES_SESSION_USER_NAME",
    "HERMES_SESSION_SCOPE_ID",
    "HERMES_SESSION_KEY",
    "HERMES_SESSION_ID",
    "HERMES_UI_SESSION_ID",
    "HERMES_SESSION_MESSAGE_ID",
    "HERMES_SESSION_PROFILE",
    "HERMES_CRON_SESSION",
    "HERMES_SESSION_PARENT_CHAT_ID",
    "HERMES_SESSION_ACTOR_ID",
    "HERMES_SESSION_ACTOR_NAME",
    "HERMES_CRON_AUTO_DELIVER_PLATFORM",
    "HERMES_CRON_AUTO_DELIVER_CHAT_ID",
    "HERMES_CRON_AUTO_DELIVER_THREAD_ID",
];

struct Started {
    child: std::process::Child,
    #[cfg(unix)]
    log_path: PathBuf,
    #[cfg(unix)]
    offset: u64,
}

#[cfg(unix)]
fn spawn(home: &Path, command: &mut Command) -> std::io::Result<Started> {
    let logs = home.join("logs");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&logs)?;
    let log_path = logs.join("gateway-stdio.log");
    // A planted link must not point the gateway's output at another file, and a FIFO with no
    // reader must not block the open (O_NONBLOCK makes it fail; a regular file ignores the flag).
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&log_path)?;
    let meta = log.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::other(format!(
            "{} is not a regular file",
            log_path.display()
        )));
    }
    let offset = meta.len();
    for key in DAEMON_STRIPPED_ENV {
        command.env_remove(key);
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .current_dir(home)
        .process_group(0)
        .spawn()?;
    Ok(Started {
        child,
        log_path,
        offset,
    })
}

/// The last lines the start wrote, up to [`MAX_DETAIL`] characters.
#[cfg(unix)]
fn log_tail(path: &Path, offset: u64) -> String {
    let mut text = String::new();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    if let Ok(mut file) = file {
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let from = offset.max(len.saturating_sub(4096));
        if file.seek(SeekFrom::Start(from)).is_ok() {
            let mut raw = Vec::new();
            let _ = file.read_to_end(&mut raw);
            text = String::from_utf8_lossy(&raw).into_owned();
        }
    }
    let text = text.trim();
    let skip = text.chars().count().saturating_sub(MAX_DETAIL);
    text.chars().skip(skip).collect()
}

/// Why the control socket of a home cannot be used.
#[cfg(unix)]
enum Unreachable {
    /// No socket, or nothing listening on it.
    NotListening,
    /// Something is there that must not be trusted: upstream's reason code and the detail.
    Refused(&'static str, String),
}

/// The home's control socket, connected, once the home, the socket file and the listener all
/// belong to this user and nobody else can write the home or reach the socket.
#[cfg(unix)]
fn connect_control(home: &Path) -> Result<std::os::unix::net::UnixStream, Unreachable> {
    check_home(home)
        .map_err(|detail| Unreachable::Refused("unsafe_control_permissions", detail))?;
    let path = home.join(SOCKET);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Unreachable::NotListening)
        }
        Err(e) => {
            return Err(Unreachable::Refused(
                "invalid_control_peer",
                format!("cannot read {}: {e}", path.display()),
            ))
        }
    };
    use std::os::unix::fs::FileTypeExt;
    if !meta.file_type().is_socket() || meta.uid() != own_uid() || meta.mode() & 0o077 != 0 {
        return Err(Unreachable::Refused(
            "unsafe_control_permissions",
            format!(
                "{} must be a socket owned by uid {} with mode 600 (found uid {}, mode {:o}): remove it, then run reformed gateway restart",
                path.display(),
                own_uid(),
                meta.uid(),
                meta.mode() & 0o7777
            ),
        ));
    }
    let stream = match std::os::unix::net::UnixStream::connect(&path) {
        Ok(stream) => stream,
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            return Err(Unreachable::NotListening)
        }
        Err(e) => {
            return Err(Unreachable::Refused(
                "invalid_control_peer",
                format!("cannot connect to {}: {e}", path.display()),
            ))
        }
    };
    // connect() follows whatever is at the path by now, so authenticate the listener itself.
    check_peer(&path, peer_uid(&stream))?;
    Ok(stream)
}

/// Refuses the listener on `path` unless `found`, its uid, is this user's.
#[cfg(unix)]
fn check_peer(path: &Path, found: std::io::Result<u32>) -> Result<(), Unreachable> {
    let detail = match found {
        Ok(uid) if uid == own_uid() => return Ok(()),
        Ok(uid) => format!("{} is served by uid {uid}", path.display()),
        Err(e) => format!("cannot read the peer of {}: {e}", path.display()),
    };
    Err(Unreachable::Refused("invalid_control_peer", detail))
}

/// One request line out, then one reply line of at most `MAX_LINE` bytes back, the whole reply
/// within `CONTROL_TIMEOUT` of the start (each write call is bounded by it too), so a peer
/// dripping bytes cannot hold the caller.
#[cfg(unix)]
fn exchange(
    mut stream: std::os::unix::net::UnixStream,
    request: &[u8],
) -> std::io::Result<Vec<u8>> {
    let deadline = Instant::now() + CONTROL_TIMEOUT;
    stream.set_write_timeout(Some(CONTROL_TIMEOUT))?;
    stream.write_all(request)?;
    let mut line = Vec::new();
    BufReader::new(ReadBy(stream, deadline))
        .take(MAX_LINE as u64)
        .read_until(b'\n', &mut line)?;
    Ok(line)
}

/// A control socket whose every read ends by one deadline, however the peer paces its bytes.
#[cfg(unix)]
struct ReadBy(std::os::unix::net::UnixStream, Instant);

// Darwin can reject socket options after the peer closes with a reply queued.
// Drain it without risking a blocking read if the timeout was never installed.
#[cfg(all(unix, any(target_vendor = "apple", test)))]
fn darwin_read_timeout(
    stream: &std::os::unix::net::UnixStream,
    result: std::io::Result<()>,
) -> std::io::Result<()> {
    match result {
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => stream.set_nonblocking(true),
        other => other,
    }
}

#[cfg(unix)]
impl Read for ReadBy {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // set_read_timeout refuses a zero timeout, so a spent deadline ends here.
        let left = self
            .1
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or(std::io::ErrorKind::TimedOut)?;
        let timeout = self.0.set_read_timeout(Some(left));
        #[cfg(target_vendor = "apple")]
        let timeout = darwin_read_timeout(&self.0, timeout);
        timeout?;
        self.0.read(buf)
    }
}

/// One control request to the runtime serving `home` (upstream `private_control_query`), with
/// the checks `ensure` makes first. Gives the runtime's whole reply, a refusal (`ok: false`)
/// included, or why no trusted runtime answered. Never starts one.
#[cfg(unix)]
pub fn query(home: &Path, verb: &str, params: Value) -> Result<Value, String> {
    let home = std::fs::canonicalize(home)
        .map_err(|e| format!("cannot read the Hermes home {}: {e}", home.display()))?;
    let stream = connect_control(&home).map_err(|unreachable| match unreachable {
        Unreachable::NotListening => {
            format!("no gateway is listening on {}", home.join(SOCKET).display())
        }
        Unreachable::Refused(_, detail) => detail,
    })?;
    let mut request = json!({"protocol": 1, "id": 1, "verb": verb, "params": params}).to_string();
    request.push('\n');
    let socket = home.join(SOCKET);
    let line = exchange(stream, request.as_bytes())
        .map_err(|e| format!("the gateway on {} did not answer: {e}", socket.display()))?;
    match serde_json::from_slice(&line) {
        Ok(reply @ Value::Object(_)) => Ok(reply),
        _ => Err(format!(
            "the gateway on {} gave no readable answer",
            socket.display()
        )),
    }
}

#[cfg(unix)]
fn discover(home: &Path) -> Discovery {
    let stream = match connect_control(home) {
        Ok(stream) => stream,
        // A lock no runtime can claim is named at once, as upstream's `missing_owner_state`
        // does, instead of read as a start in progress until the deadline.
        Err(Unreachable::NotListening) => {
            return match lock_holder(home) {
                Ok(LockHolder::Held(_)) => Discovery::Starting,
                Ok(LockHolder::Free) => Discovery::Absent,
                Err(detail) => Discovery::Found(Verdict::inaccessible(detail)),
            }
        }
        Err(Unreachable::Refused(reason_code, detail)) => {
            return Discovery::Found(Verdict::refused("inaccessible", reason_code, Some(detail)))
        }
    };
    let reply = exchange(stream, b"{\"protocol\":1,\"id\":1,\"verb\":\"identify\"}\n");
    discovery_from_reply(reply, home)
}

#[cfg(unix)]
fn ensure_own_target(target: &Path, uid: u32) -> Result<(), String> {
    if uid != own_uid() {
        return Err(format!("{} belongs to another user", target.display()));
    }
    Ok(())
}

fn discovery_from_reply(reply: std::io::Result<Vec<u8>>, home: &Path) -> Discovery {
    match reply {
        Ok(line) => Discovery::Found(endpoint_verdict(&line, home)),
        // A starved owner: keep waiting until the deadline.
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Discovery::Starting
        }
        Err(e) => Discovery::Found(Verdict::refused(
            "inaccessible",
            "invalid_control_peer",
            Some(e.to_string()),
        )),
    }
}

/// Upstream's `_endpoint`: the checks a client makes of an `identify` answer.
fn endpoint_verdict(line: &[u8], home: &Path) -> Verdict {
    let peer = |detail: &str| {
        Verdict::refused(
            "inaccessible",
            "invalid_control_peer",
            Some(detail.to_string()),
        )
    };
    let Ok(reply) = serde_json::from_slice::<Value>(line) else {
        return peer("the control socket's reply is not JSON");
    };
    if reply["ok"] != true || reply["protocol"] != 1 || reply["id"] != 1 {
        return peer("the control socket refused identify");
    }
    let p = &reply["result"];
    if p["runtime_protocol"] != 1 {
        return Verdict::refused("incompatible", "runtime_protocol", None);
    }
    let Some(served) = p["served_profiles"].as_array() else {
        return Verdict::refused("inaccessible", "profile_mismatch", None);
    };
    let matches: Vec<&Value> = served
        .iter()
        .filter(|s| {
            s["home"]
                .as_str()
                .is_some_and(|h| resolve_home(Path::new(h)).is_ok_and(|h| h == home))
        })
        .collect();
    let profile_id = match matches.as_slice() {
        [only] => only["profile_id"].as_str().filter(|id| !id.is_empty()),
        _ => None,
    };
    let Some(profile_id) = profile_id else {
        return Verdict::refused("inaccessible", "profile_mismatch", None);
    };
    match p["state"].as_str() {
        Some("ready") => {}
        Some("starting") => return Verdict::pending("starting"),
        Some("draining") => return Verdict::pending("draining"),
        Some("conflict") => return Verdict::pending("conflict"),
        _ => return Verdict::refused("inaccessible", "invalid_runtime_state", None),
    }
    let Some(capabilities) = p["capabilities"]
        .as_array()
        .and_then(|c| c.iter().map(Value::as_str).collect::<Option<Vec<&str>>>())
        .filter(|c| c.contains(&CAPABILITY))
    else {
        return Verdict::refused("incompatible", "session_authority_unavailable", None);
    };
    let (Some(epoch), Some(instance)) = (
        p["authority_epoch"].as_u64().filter(|e| *e > 0),
        p["instance_id"].as_str().filter(|i| !i.is_empty()),
    ) else {
        return Verdict::refused("inaccessible", "invalid_runtime_identity", None);
    };
    let Some(origin) = p["api_origin"].as_str().filter(|o| loopback_origin(o)) else {
        return Verdict::refused("inaccessible", "invalid_api_origin", None);
    };
    let Some(supervisor) = p["supervisor"]
        .as_str()
        .filter(|s| ["none", "systemd", "launchd", "windows", "external"].contains(s))
    else {
        return Verdict::refused("inaccessible", "invalid_supervisor", None);
    };
    let mut capabilities = capabilities;
    capabilities.sort_unstable();
    Verdict {
        state: "ready",
        reason_code: None,
        detail: None,
        endpoint: Some(json!({
            "api_origin": origin,
            "authority_epoch": epoch,
            "capabilities": capabilities,
            "code_sha": p["code_sha"].as_str().filter(|s| !s.is_empty()),
            "control_home": null,
            "instance_id": instance,
            "profile_id": profile_id,
            "runtime_protocol": 1,
            "supervisor": supervisor,
        })),
    }
}

/// `http(s)://<loopback ip>:<port>` with nothing else, as upstream's `_endpoint` requires.
fn loopback_origin(origin: &str) -> bool {
    let Some(rest) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    let Some((host, port)) = rest.rsplit_once(':') else {
        return false;
    };
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    port.parse::<u16>().is_ok_and(|p| p > 0)
        && host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(all(test, unix))]
mod tests {
    use super::{check_peer, claim, endpoint_verdict, lock_held, own_uid, Unreachable, CAPABILITY};
    use serde_json::json;

    #[test]
    fn discovery_reports_an_unusable_home() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file");
        std::fs::write(&file, "fixture").unwrap();

        for (home, message) in [
            (root.path().join("missing"), "cannot read the Hermes home"),
            (file, "is not a directory"),
        ] {
            assert!(
                matches!(
                    super::discover(&home),
                    super::Discovery::Found(verdict)
                        if verdict.state == "inaccessible"
                            && verdict.reason_code == Some("unsafe_control_permissions")
                            && verdict.detail.as_deref().is_some_and(|detail| detail.contains(message))
                            && verdict.endpoint.is_none()
                ),
                "expected an inaccessible verdict for {home:?} with detail {message:?}"
            );
        }
    }

    #[test]
    fn ensure_reports_a_missing_home() {
        let root = tempfile::tempdir().unwrap();
        let verdict = super::ensure(
            &root.path().join("missing"),
            std::time::Duration::ZERO,
            std::process::Command::new(root.path().join("gateway")),
        );

        assert_eq!(verdict.state, "inaccessible");
        assert_eq!(verdict.reason_code, Some("invalid_home"));
        assert!(verdict.detail.is_some_and(|detail| !detail.is_empty()));
        assert!(verdict.endpoint.is_none());
    }

    #[test]
    fn only_darwin_einval_switches_to_nonblocking_reads() {
        use rustix::fs::{fcntl_getfl, OFlags};
        use std::io::Error;
        use std::os::unix::net::UnixStream;

        let (client, _owner) = UnixStream::pair().unwrap();
        let nonblocking = || fcntl_getfl(&client).unwrap().contains(OFlags::NONBLOCK);
        super::darwin_read_timeout(&client, Ok(())).unwrap();
        assert!(!nonblocking());

        let denied = Error::from_raw_os_error(libc::EACCES);
        let error = super::darwin_read_timeout(&client, Err(denied)).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EACCES));
        assert!(!nonblocking());

        let closed = Error::from_raw_os_error(libc::EINVAL);
        super::darwin_read_timeout(&client, Err(closed)).unwrap();
        assert!(nonblocking());
    }

    #[test]
    fn reads_a_queued_reply_after_the_owner_closes() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;

        let (client, mut owner) = UnixStream::pair().unwrap();
        owner.write_all(b"ready\n").unwrap();
        drop(owner);

        let mut reader = super::ReadBy(client, std::time::Instant::now() + super::CONTROL_TIMEOUT);
        let mut reply = [0; 6];
        reader.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"ready\n");
        assert_eq!(reader.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn discovery_keeps_waiting_for_a_silent_listener() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;

        let home = tempfile::tempdir_in("/tmp").unwrap();
        let path = home.path().join(super::SOCKET);
        let _listener = UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();

        assert!(matches!(
            super::discover(home.path()),
            super::Discovery::Starting
        ));
    }

    #[test]
    fn publishing_state_replaces_stale_json_and_records_the_new_file() {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(super::STATE);
        std::fs::write(&path, b"{}").unwrap();
        let previous = std::fs::File::open(&path).unwrap();

        let identity = super::publish_state(home.path()).unwrap();
        assert_eq!(super::file_identity(&path).unwrap(), identity);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            state,
            json!({"gateway_state": "running", "pid": std::process::id()})
        );
        assert_eq!(std::io::read_to_string(previous).unwrap(), "{}");
    }

    #[tokio::test]
    async fn a_state_publish_error_keeps_the_gateway_from_serving() {
        // A short home leaves room for the Unix socket on macOS.
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let state = home.path().join(super::STATE);
        std::fs::create_dir(&state).unwrap();
        let mut runtime = claim(home.path()).unwrap().unwrap();
        let chat = super::Chat::new(hermes_config::GatewayConfig::default());

        let error = runtime.serve(chat).unwrap_err();
        assert!(
            error.contains("cannot write") && error.contains(super::STATE),
            "{error}"
        );
        assert!(runtime.tasks.is_empty());
        drop(runtime);
        assert!(state.is_dir());
        assert!(!home.path().join(super::SOCKET).exists());
        let staged_prefix = format!(".{}.", super::STATE);
        assert!(std::fs::read_dir(home.path()).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(&staged_prefix)));
    }

    #[test]
    fn identify_replies_distinguish_pending_and_invalid_endpoints() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let reply = json!({
            "ok": true,
            "protocol": 1,
            "id": 1,
            "result": {
                "runtime_protocol": 1,
                "served_profiles": [{"home": home, "profile_id": "survey"}],
                "state": "ready",
                "capabilities": [CAPABILITY],
                "authority_epoch": 1,
                "instance_id": "survey-runtime",
                "api_origin": "http://127.0.0.1:9000",
                "supervisor": "none"
            }
        });
        let ready = endpoint_verdict(&serde_json::to_vec(&reply).unwrap(), &home);
        assert_eq!(ready.state, "ready");
        assert_eq!(ready.endpoint.unwrap()["profile_id"], "survey");

        for state in ["starting", "draining", "conflict"] {
            let mut candidate = reply.clone();
            candidate["result"] = json!({
                "runtime_protocol": 1,
                "served_profiles": reply["result"]["served_profiles"],
                "state": state
            });
            let verdict = endpoint_verdict(&serde_json::to_vec(&candidate).unwrap(), &home);
            assert_eq!((verdict.state, verdict.reason_code), (state, None));
            assert!(verdict.endpoint.is_none());
        }

        for (field, value, state, reason) in [
            (
                "state",
                json!("unknown"),
                "inaccessible",
                Some("invalid_runtime_state"),
            ),
            (
                "runtime_protocol",
                json!(0),
                "incompatible",
                Some("runtime_protocol"),
            ),
            (
                "served_profiles",
                json!(null),
                "inaccessible",
                Some("profile_mismatch"),
            ),
            (
                "served_profiles",
                json!([]),
                "inaccessible",
                Some("profile_mismatch"),
            ),
            (
                "capabilities",
                json!([]),
                "incompatible",
                Some("session_authority_unavailable"),
            ),
            (
                "authority_epoch",
                json!(0),
                "inaccessible",
                Some("invalid_runtime_identity"),
            ),
            (
                "api_origin",
                json!("http://127.0.0.1"),
                "inaccessible",
                Some("invalid_api_origin"),
            ),
            (
                "api_origin",
                json!("127.0.0.1:9000"),
                "inaccessible",
                Some("invalid_api_origin"),
            ),
            (
                "supervisor",
                json!("unknown"),
                "inaccessible",
                Some("invalid_supervisor"),
            ),
        ] {
            let mut candidate = reply.clone();
            candidate["result"][field] = value;
            let verdict = endpoint_verdict(&serde_json::to_vec(&candidate).unwrap(), &home);
            assert_eq!(
                (verdict.state, verdict.reason_code),
                (state, reason),
                "{candidate}"
            );
            assert!(verdict.endpoint.is_none(), "{candidate}");
        }

        for answer in [
            b"invalid".as_slice(),
            br#"{"ok":false,"protocol":1,"id":1}"#,
        ] {
            let verdict = endpoint_verdict(answer, &home);
            assert_eq!(verdict.state, "inaccessible");
            assert_eq!(verdict.reason_code, Some("invalid_control_peer"));
            assert!(verdict.endpoint.is_none());
        }

        let incomplete = endpoint_verdict(br#"{"ok":true,"protocol":1,"id":1}"#, &home);
        assert_eq!(incomplete.state, "incompatible");
        assert_eq!(incomplete.reason_code, Some("runtime_protocol"));
        assert!(incomplete.endpoint.is_none());
    }

    #[test]
    fn dropping_runtime_unlocks_with_a_duplicated_descriptor() {
        let home = tempfile::tempdir().unwrap();
        let mut runtime = claim(home.path()).unwrap().unwrap();
        let duplicate = runtime.lock.try_clone().unwrap();

        runtime.stop_serving();
        assert!(lock_held(home.path()));

        drop(runtime);
        assert!(!lock_held(home.path()));
        assert_eq!(duplicate.metadata().unwrap().len(), 0);
    }

    #[test]
    fn a_listener_of_another_user_or_unknown_is_refused() {
        let path = std::path::Path::new("/h/gateway.sock");
        let refusal = |found| match check_peer(path, found) {
            Err(Unreachable::Refused(code, detail)) => Some((code, detail)),
            _ => None,
        };
        assert_eq!(refusal(Ok(own_uid())), None);
        let other = own_uid().wrapping_add(1);
        assert_eq!(
            refusal(Ok(other)),
            Some((
                "invalid_control_peer",
                format!("/h/gateway.sock is served by uid {other}")
            ))
        );
        assert_eq!(
            refusal(Err(std::io::Error::other("gone"))),
            Some((
                "invalid_control_peer",
                "cannot read the peer of /h/gateway.sock: gone".to_string()
            ))
        );
    }

    #[tokio::test]
    async fn local_edge_cases_cover_error_and_refusal_paths() {
        use super::*;

        assert!(peer_uid_fd(-1).is_err());
        assert!(
            own_uid() == 0
                || check_home(Path::new("/"))
                    .unwrap_err()
                    .contains("owned by uid")
        );

        let dir = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(dir.path().join("f")).unwrap();
        assert!(try_flock(&file, 0).is_err());

        // claim_lock_with: flock error returns Ok(None); mismatched identity exhausts attempts.
        assert!(claim_lock_with(
            dir.path(),
            |_| Err(std::io::Error::other("no flock")),
            file_identity
        )
        .unwrap()
        .is_none());
        assert!(
            claim_lock_with(dir.path(), |f| try_flock(f, libc::LOCK_EX), |_| Ok((0, 0)))
                .unwrap_err()
                .contains("replaced while claiming")
        );

        // sweep_staging: invalid home, non-directory read_dir error, and non-directory .gXXXXXX entry.
        sweep_staging(&dir.path().join("missing"));
        let sweep_dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(sweep_dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let non_dir = sweep_dir.path().join(".g012345");
        std::fs::write(&non_dir, "not-a-dir").unwrap();
        sweep_staging(sweep_dir.path());
        sweep_staging_dir(&non_dir);

        // bind_control path too long & target owned by another uid.
        let long_home = PathBuf::from(format!("/{}", "a".repeat(MAX_SOCKET_PATH)));
        assert!(bind_control(&long_home)
            .unwrap_err()
            .contains("longer than"));
        assert!(
            ensure_own_target(Path::new("/tmp/s"), own_uid().wrapping_add(1))
                .unwrap_err()
                .contains("belongs to another user")
        );

        // handle_accepted error path and oversized line in answer_connection.
        let (_l, webapp) = crate::webapp::bind_with(
            dir.path(),
            crate::webapp::settings::Settings::default(),
            None,
        )
        .unwrap();
        let control = Arc::new(Control {
            home: dir.path().to_path_buf(),
            instance_id: "i".into(),
            api_origin: "http://127.0.0.1:1".into(),
            tickets: Arc::default(),
            webapp,
        });
        handle_accepted(Err(std::io::Error::other("emfile")), &control).await;
        let (mut client, server) = tokio::net::UnixStream::pair().unwrap();
        let (write_res, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                async {
                    let res = client.write_all(&vec![b'a'; MAX_LINE + 2]).await;
                    drop(client);
                    res
                },
                answer_connection(server, &control),
            )
        })
        .await
        .expect("oversized local-socket test did not finish within 5 s");
        use std::io::ErrorKind::{BrokenPipe, ConnectionReset};
        let kind = write_res.as_ref().err().map(std::io::Error::kind);
        let ok = matches!(kind, None | Some(BrokenPipe | ConnectionReset));
        assert!(ok, "unexpected write error kind: {kind:?}");

        // log_tail on missing file and discovery_from_reply error arms.
        assert_eq!(log_tail(&dir.path().join("absent.log"), 0), "");
        assert!(matches!(
            discovery_from_reply(
                Err(std::io::Error::from(std::io::ErrorKind::TimedOut)),
                dir.path()
            ),
            Discovery::Starting
        ));
        assert!(matches!(
            discovery_from_reply(Err(std::io::Error::other("reset")), dir.path()),
            Discovery::Found(v) if v.reason_code == Some("invalid_control_peer")
        ));
    }
}
