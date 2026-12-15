//! Unix native PTY backend using stdlib `Command` + `OwnedFd` + `std::io::pipe`
//! with coordinated child reaping, non-blocking writes and deterministic reader teardown (PR M4).

use std::ffi::{CStr, CString};
use std::io::{self, ErrorKind, PipeReader, PipeWriter, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use super::pty_buffer::{PtyError, PtyRingBuffer};
use super::pty_manager::PtyBackendHandle;

#[cfg(not(target_os = "linux"))]
static PTSNAME_LOCK: Mutex<()> = Mutex::new(());

pub(super) fn io_err(err: io::Error) -> PtyError {
    PtyError::Io(err.to_string())
}

pub(super) fn check_syscall(rc: libc::c_int) -> Result<libc::c_int, PtyError> {
    if rc < 0 {
        Err(io_err(io::Error::last_os_error()))
    } else {
        Ok(rc)
    }
}

pub(super) fn set_nonblock(fd: RawFd) -> Result<(), PtyError> {
    // SAFETY: reading and updating O_NONBLOCK flag on an open descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let flags = check_syscall(unsafe { libc::fcntl(fd, libc::F_GETFL) })?;
    // SAFETY: applying O_NONBLOCK flag bit on an open descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    check_syscall(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) })?;
    Ok(())
}

pub(super) fn set_winsize(fd: RawFd, cols: u16, rows: u16) -> Result<(), PtyError> {
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: valid PTY master fd and winsize struct pointer.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    check_syscall(unsafe { libc::ioctl(fd, libc::TIOCSWINSZ as _, &ws) })?;
    Ok(())
}

pub(super) fn slave_pty_path(master_fd: RawFd) -> Result<CString, PtyError> {
    #[cfg(target_os = "linux")]
    {
        let mut buf = [0 as libc::c_char; 256];
        // SAFETY: valid master_fd and stack buffer for thread-safe ptsname_r.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe { libc::ptsname_r(master_fd, buf.as_mut_ptr(), buf.len()) };
        if rc != 0 {
            return Err(io_err(io::Error::from_raw_os_error(rc)));
        }
        // SAFETY: ptsname_r NUL-terminates buf on success.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        Ok(unsafe { CStr::from_ptr(buf.as_ptr()) }.to_owned())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _guard = PTSNAME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: ptsname serialized under PTSNAME_LOCK and immediately copied.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ptr = unsafe { libc::ptsname(master_fd) };
        if ptr.is_null() {
            return Err(io_err(io::Error::last_os_error()));
        }
        // SAFETY: non-null NUL-terminated string from ptsname under lock.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        Ok(unsafe { CStr::from_ptr(ptr) }.to_owned())
    }
}

/// Opens a Unix PTY master/slave pair with atomic `O_CLOEXEC` on both descriptors and
/// `O_NONBLOCK` on the master descriptor, then sets initial window dimensions.
pub(super) fn open_pty_cloexec(cols: u16, rows: u16) -> Result<(OwnedFd, OwnedFd), PtyError> {
    let master_flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC | libc::O_NONBLOCK;
    // SAFETY: posix_openpt with O_CLOEXEC and O_NONBLOCK opens a new master PTY atomically.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let raw_master = check_syscall(unsafe { libc::posix_openpt(master_flags) })?;
    // SAFETY: raw_master is a newly opened, owned descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let master = unsafe { OwnedFd::from_raw_fd(raw_master) };
    // SAFETY: grantpt/unlockpt on owned master PTY descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    check_syscall(unsafe { libc::grantpt(master.as_raw_fd()) })?;
    // SAFETY: unlockpt on owned master PTY descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    check_syscall(unsafe { libc::unlockpt(master.as_raw_fd()) })?;
    let slave_path = slave_pty_path(master.as_raw_fd())?;
    let slave_flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    // SAFETY: opening slave PTY device with O_NOCTTY | O_CLOEXEC.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let raw_slave = check_syscall(unsafe { libc::open(slave_path.as_ptr(), slave_flags) })?;
    // SAFETY: raw_slave is a newly opened, owned descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let slave = unsafe { OwnedFd::from_raw_fd(raw_slave) };
    set_winsize(master.as_raw_fd(), cols, rows)?;
    Ok((master, slave))
}

pub(super) fn run_child_pty_setup(
    setsid_fn: impl FnOnce() -> libc::pid_t,
    ctty_fn: impl FnOnce(libc::c_int) -> libc::c_int,
) -> io::Result<()> {
    if setsid_fn() < 0 || ctty_fn(libc::STDIN_FILENO) < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn configure_child_pty() -> io::Result<()> {
    run_child_pty_setup(
        // SAFETY: setsid is async-signal-safe before exec in child process.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        || unsafe { libc::setsid() },
        // SAFETY: TIOCSCTTY on fd 0 is async-signal-safe before exec in child process.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        |fd| unsafe { libc::ioctl(fd, libc::TIOCSCTTY as _, 0) },
    )
}

pub(super) fn kill_and_reap(child_slot: &Mutex<Option<Child>>) {
    let mut guard = child_slot.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut child) = guard.take() else {
        return;
    };
    let pid = child.id() as libc::pid_t;
    if hermes_core::subprocess::validate_signal_group(pid).is_ok() {
        // SAFETY: the unreaped child owns this group and remains under lock.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::killpg(pid, libc::SIGHUP);
            libc::killpg(pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub(super) fn spawn_with_child_cleanup<T>(
    child: &Mutex<Option<Child>>,
    spawn_fn: impl FnOnce() -> io::Result<T>,
) -> Result<T, PtyError> {
    spawn_fn().map_err(|err| {
        kill_and_reap(child);
        PtyError::Io(format!("failed to spawn PTY reader thread: {err}"))
    })
}

pub(super) fn classify_poll_writable(
    prc: libc::c_int,
    last_err: impl FnOnce() -> io::Error,
) -> Result<bool, PtyError> {
    if prc == 0 {
        return Ok(false);
    }
    if prc < 0 {
        let err = last_err();
        if err.kind() == ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(io_err(err));
    }
    Ok(true)
}

pub(super) fn classify_nonblock_write(
    n: isize,
    last_err: impl FnOnce() -> io::Error,
) -> Result<usize, PtyError> {
    if n > 0 {
        return Ok(n as usize);
    }
    let err = last_err();
    if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) {
        return Ok(0);
    }
    Err(io_err(err))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReaderPoll {
    Read,
    Retry,
    Stop,
}

pub(super) fn classify_reader_poll(
    prc: libc::c_int,
    revents: [libc::c_short; 2],
    last_err: impl FnOnce() -> io::Error,
) -> ReaderPoll {
    if prc < 0 {
        return if last_err().kind() == ErrorKind::Interrupted {
            ReaderPoll::Retry
        } else {
            ReaderPoll::Stop
        };
    }
    if revents[1] != 0 {
        return ReaderPoll::Stop;
    }
    if (revents[0] & libc::POLLIN) != 0 {
        return ReaderPoll::Read;
    }
    ReaderPoll::Stop
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReadStep {
    Data(usize),
    Retry,
    Stop,
}

pub(super) fn classify_read_step(n: isize, last_err: impl FnOnce() -> io::Error) -> ReadStep {
    if n > 0 {
        return ReadStep::Data(n as usize);
    }
    if n < 0
        && matches!(
            last_err().kind(),
            ErrorKind::Interrupted | ErrorKind::WouldBlock
        )
    {
        return ReadStep::Retry;
    }
    ReadStep::Stop
}

struct UnixPtyHandle {
    child: Arc<Mutex<Option<Child>>>,
    master: OwnedFd,
    shutdown_tx: PipeWriter,
    terminated: Arc<AtomicBool>,
    reader_join: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for UnixPtyHandle {
    fn drop(&mut self) {
        self.terminate();
    }
}

impl PtyBackendHandle for UnixPtyHandle {
    fn wait_writable(&self, timeout_ms: u32) -> Result<bool, PtyError> {
        if self.terminated.load(Ordering::Acquire) {
            return Err(PtyError::StaleAttachment {
                expected: 0,
                actual: 0,
            });
        }
        let mut pfd = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: valid single pollfd pointer with bounded timeout.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let prc = unsafe { libc::poll(&mut pfd, 1, timeout_ms as libc::c_int) };
        classify_poll_writable(prc, io::Error::last_os_error)
    }

    fn try_write_nonblock(&self, data: &[u8]) -> Result<usize, PtyError> {
        if self.terminated.load(Ordering::Acquire) {
            return Err(PtyError::StaleAttachment {
                expected: 0,
                actual: 0,
            });
        }
        // SAFETY: single non-blocking write to O_NONBLOCK master PTY fd.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let n = unsafe { libc::write(self.master.as_raw_fd(), data.as_ptr().cast(), data.len()) };
        classify_nonblock_write(n, io::Error::last_os_error)
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<(), PtyError> {
        set_winsize(self.master.as_raw_fd(), cols, rows)
    }

    fn terminate(&self) {
        if !self.terminated.swap(true, Ordering::AcqRel) {
            write_wake_byte(|b| (&self.shutdown_tx).write(b));
            kill_and_reap(&self.child);
            if let Some(handle) = self
                .reader_join
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                let _ = handle.join();
            }
        }
    }
}

pub(super) fn step_reader_once(
    pfds: &mut [libc::pollfd; 2],
    buf: &mut [u8],
    ring: &Mutex<PtyRingBuffer>,
    poll_fn: impl FnOnce(&mut [libc::pollfd; 2]) -> (libc::c_int, io::Error),
    read_fn: impl FnOnce(&mut [u8]) -> (isize, io::Error),
) -> bool {
    pfds[0].revents = 0;
    pfds[1].revents = 0;
    let (prc, poll_err) = poll_fn(pfds);
    match classify_reader_poll(prc, [pfds[0].revents, pfds[1].revents], || poll_err) {
        ReaderPoll::Retry => true,
        ReaderPoll::Stop => false,
        ReaderPoll::Read => {
            let (n, read_err) = read_fn(buf);
            match classify_read_step(n, || read_err) {
                ReadStep::Data(len) => {
                    ring.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(&buf[..len]);
                    true
                }
                ReadStep::Retry => true,
                ReadStep::Stop => false,
            }
        }
    }
}

pub(super) fn run_reader_loop(
    reader_fd: OwnedFd,
    shutdown_rx: PipeReader,
    child: Arc<Mutex<Option<Child>>>,
    terminated: Arc<AtomicBool>,
    ring: Arc<Mutex<PtyRingBuffer>>,
) {
    let mut buf = [0u8; 4096];
    let mut pfds = [
        libc::pollfd {
            fd: reader_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: shutdown_rx.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    while step_reader_once(
        &mut pfds,
        &mut buf,
        &ring,
        |p| {
            // SAFETY: valid two-element pollfd array referencing owned open descriptors.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let prc = unsafe { libc::poll(p.as_mut_ptr(), 2, -1) };
            (prc, io::Error::last_os_error())
        },
        |b| {
            // SAFETY: reading from owned reader_fd.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let n = unsafe { libc::read(reader_fd.as_raw_fd(), b.as_mut_ptr().cast(), b.len()) };
            (n, io::Error::last_os_error())
        },
    ) {}
    drop(reader_fd);
    drop(shutdown_rx);
    reap_exited_child(&child, &terminated, std::time::Duration::from_millis(10));
}

pub(super) fn write_wake_byte(mut write_fn: impl FnMut(&[u8]) -> io::Result<usize>) {
    loop {
        match write_fn(&[1u8]) {
            Ok(_) => break,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

pub(super) fn reap_exited_child(
    child: &Mutex<Option<Child>>,
    terminated: &AtomicBool,
    retry_delay: std::time::Duration,
) {
    while !terminated.load(Ordering::Acquire) {
        {
            let mut guard = child.lock().unwrap_or_else(|e| e.into_inner());
            let Some(c) = guard.as_mut() else {
                return;
            };
            if matches!(c.try_wait(), Ok(Some(_))) {
                *guard = None;
                return;
            }
        }
        std::thread::sleep(retry_delay);
    }
}

pub(super) fn spawn_native_pty(
    workspace_root: &Path,
    cols: u16,
    rows: u16,
    ring: Arc<Mutex<PtyRingBuffer>>,
    shell_override: Option<&str>,
) -> Result<Arc<dyn PtyBackendHandle>, PtyError> {
    if !workspace_root.is_dir() {
        return Err(PtyError::InvalidParams(format!(
            "workspace root '{}' is not a directory",
            workspace_root.display()
        )));
    }
    let shell = match shell_override {
        Some(s) => s.to_owned(),
        None => std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned()),
    };
    let (master, slave) = open_pty_cloexec(cols, rows)?;
    let reader_fd = master.try_clone().map_err(io_err)?;
    let (shutdown_rx, shutdown_tx) = io::pipe().map_err(io_err)?;
    set_nonblock(shutdown_tx.as_raw_fd())?;
    let slave_out = slave.try_clone().map_err(io_err)?;
    let slave_err = slave.try_clone().map_err(io_err)?;

    let mut cmd = Command::new(&shell);
    cmd.current_dir(workspace_root)
        .stdin(Stdio::from(slave))
        .stdout(Stdio::from(slave_out))
        .stderr(Stdio::from(slave_err));
    // SAFETY: configure_child_pty calls only async-signal-safe setsid and TIOCSCTTY.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        cmd.pre_exec(configure_child_pty);
    }
    let child_proc = cmd
        .spawn()
        .map_err(|err| PtyError::Io(format!("PTY child startup failed: {err}")))?;
    let pid = child_proc.id();
    let child = Arc::new(Mutex::new(Some(child_proc)));
    let child_for_reader = Arc::clone(&child);
    let terminated = Arc::new(AtomicBool::new(false));
    let terminated_for_reader = Arc::clone(&terminated);
    let reader_join = spawn_with_child_cleanup(&child, || {
        std::thread::Builder::new()
            .name(format!("pty-reader-{pid}"))
            .spawn(move || {
                run_reader_loop(
                    reader_fd,
                    shutdown_rx,
                    child_for_reader,
                    terminated_for_reader,
                    ring,
                )
            })
    })?;

    Ok(Arc::new(UnixPtyHandle {
        child,
        master,
        shutdown_tx,
        terminated,
        reader_join: Mutex::new(Some(reader_join)),
    }))
}
