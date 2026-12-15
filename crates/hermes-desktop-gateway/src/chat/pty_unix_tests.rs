//! Direct unit tests for Unix native PTY helpers, classification branches and reader teardown.

use std::io::{self, ErrorKind, Write};
use std::os::fd::OwnedFd;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use super::pty_buffer::{PtyError, PtyRingBuffer};
use super::pty_unix::{
    check_syscall, classify_nonblock_write, classify_poll_writable, classify_read_step,
    classify_reader_poll, configure_child_pty, kill_and_reap, open_pty_cloexec, reap_exited_child,
    run_child_pty_setup, run_reader_loop, set_nonblock, set_winsize, slave_pty_path,
    spawn_native_pty, spawn_with_child_cleanup, step_reader_once, write_wake_byte, ReadStep,
    ReaderPoll,
};

#[test]
fn unix_pty_syscall_and_classifier_helpers_cover_all_branches() {
    assert_eq!(check_syscall(0).unwrap(), 0);
    assert!(matches!(check_syscall(-1), Err(PtyError::Io(_))));
    assert!(matches!(set_nonblock(-1), Err(PtyError::Io(_))));
    assert!(matches!(set_winsize(-1, 80, 24), Err(PtyError::Io(_))));
    assert!(matches!(slave_pty_path(-1), Err(PtyError::Io(_))));

    assert!(!classify_poll_writable(0, || io::Error::other("unused")).unwrap());
    assert!(classify_poll_writable(1, || io::Error::other("unused")).unwrap());
    assert!(!classify_poll_writable(-1, || io::Error::from(ErrorKind::Interrupted)).unwrap());
    assert!(matches!(
        classify_poll_writable(-1, || io::Error::from(ErrorKind::InvalidInput)),
        Err(PtyError::Io(_))
    ));

    assert_eq!(
        classify_nonblock_write(7, || io::Error::other("unused")).unwrap(),
        7
    );
    assert_eq!(
        classify_nonblock_write(-1, || io::Error::from(ErrorKind::WouldBlock)).unwrap(),
        0
    );
    assert_eq!(
        classify_nonblock_write(-1, || io::Error::from(ErrorKind::Interrupted)).unwrap(),
        0
    );
    assert!(matches!(
        classify_nonblock_write(-1, || io::Error::from(ErrorKind::BrokenPipe)),
        Err(PtyError::Io(_))
    ));

    assert_eq!(
        classify_reader_poll(-1, [0, 0], || io::Error::from(ErrorKind::Interrupted)),
        ReaderPoll::Retry
    );
    assert_eq!(
        classify_reader_poll(-1, [0, 0], || io::Error::from(ErrorKind::InvalidInput)),
        ReaderPoll::Stop
    );
    assert_eq!(
        classify_reader_poll(1, [libc::POLLIN, libc::POLLIN], || io::Error::other("x")),
        ReaderPoll::Stop
    );
    assert_eq!(
        classify_reader_poll(1, [libc::POLLIN, 0], || io::Error::other("x")),
        ReaderPoll::Read
    );
    assert_eq!(
        classify_reader_poll(1, [libc::POLLHUP, 0], || io::Error::other("x")),
        ReaderPoll::Stop
    );

    assert_eq!(
        classify_read_step(4, || io::Error::other("unused")),
        ReadStep::Data(4)
    );
    assert_eq!(
        classify_read_step(-1, || io::Error::from(ErrorKind::WouldBlock)),
        ReadStep::Retry
    );
    assert_eq!(
        classify_read_step(0, || io::Error::other("eof")),
        ReadStep::Stop
    );
    assert_eq!(
        classify_read_step(-1, || io::Error::from(ErrorKind::BrokenPipe)),
        ReadStep::Stop
    );

    assert!(run_child_pty_setup(|| 42, |_| 0).is_ok());
    assert!(run_child_pty_setup(|| -1, |_| 0).is_err());
    assert!(run_child_pty_setup(|| 42, |_| -1).is_err());

    let empty_child = Mutex::new(None);
    kill_and_reap(&empty_child);
    let err = spawn_with_child_cleanup(&empty_child, || -> io::Result<()> {
        Err(io::Error::other("spawn boom"))
    })
    .unwrap_err();
    assert!(matches!(err, PtyError::Io(_)));

    // Exercise all branches of step_reader_once deterministically.
    let mut pfds = [
        libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: 1,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut buf = [0u8; 16];
    let step_ring = Mutex::new(PtyRingBuffer::new(64));
    assert!(step_reader_once(
        &mut pfds,
        &mut buf,
        &step_ring,
        |_| (-1, io::Error::from(ErrorKind::Interrupted)),
        |_| unreachable!(),
    ));
    assert!(!step_reader_once(
        &mut pfds,
        &mut buf,
        &step_ring,
        |p| {
            p[1].revents = libc::POLLIN;
            (1, io::Error::other("unused"))
        },
        |_| unreachable!(),
    ));
    assert!(step_reader_once(
        &mut pfds,
        &mut buf,
        &step_ring,
        |p| {
            p[0].revents = libc::POLLIN;
            (1, io::Error::other("unused"))
        },
        |_| (-1, io::Error::from(ErrorKind::WouldBlock)),
    ));
    assert!(!step_reader_once(
        &mut pfds,
        &mut buf,
        &step_ring,
        |p| {
            p[0].revents = libc::POLLIN;
            (1, io::Error::other("unused"))
        },
        |_| (0, io::Error::other("eof")),
    ));
    assert!(step_reader_once(
        &mut pfds,
        &mut buf,
        &step_ring,
        |p| {
            p[0].revents = libc::POLLIN;
            (1, io::Error::other("unused"))
        },
        |b| {
            b[..3].copy_from_slice(b"abc");
            (3, io::Error::other("unused"))
        },
    ));
    assert_eq!(step_ring.lock().unwrap().read_since(0).bytes, b"abc");
}

#[test]
fn pty_cleanup_terminates_the_whole_child_group() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    let child = Command::new("sleep")
        .arg("5")
        .process_group(0)
        .spawn()
        .unwrap();
    let mut member = Command::new("sleep")
        .arg("5")
        .process_group(child.id().try_into().unwrap())
        .spawn()
        .unwrap();
    let child_slot = Mutex::new(Some(child));
    kill_and_reap(&child_slot);
    assert!(child_slot.into_inner().unwrap().is_none());
    let status = member.wait().unwrap();
    assert!(matches!(
        status.signal(),
        Some(libc::SIGHUP | libc::SIGKILL)
    ));
}

#[test]
fn unix_pty_spawn_validation_terminated_ops_and_reader_loop_reaping() {
    let tmp = tempfile::tempdir().unwrap();
    let missing_dir = tmp.path().join("does-not-exist");
    let ring = Arc::new(Mutex::new(PtyRingBuffer::new(1024)));
    assert!(matches!(
        spawn_native_pty(&missing_dir, 80, 24, Arc::clone(&ring), None),
        Err(PtyError::InvalidParams(_))
    ));

    // Exercise wait_writable and try_write_nonblock after terminate().
    let handle = spawn_native_pty(tmp.path(), 80, 24, Arc::clone(&ring), Some("/bin/sh")).unwrap();
    handle.terminate();
    assert!(matches!(
        handle.wait_writable(5),
        Err(PtyError::StaleAttachment { .. })
    ));
    assert!(matches!(
        handle.try_write_nonblock(b"x"),
        Err(PtyError::StaleAttachment { .. })
    ));

    // Exercise run_reader_loop data read, EOF stop and automatic try_wait reaping.
    let (data_rx, mut data_tx) = io::pipe().unwrap();
    let (shut_rx, _shut_tx) = io::pipe().unwrap();
    data_tx.write_all(b"hello-pipe").unwrap();
    drop(data_tx);
    let exited_child = Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    // Wait until the child has exited without reaping it so run_reader_loop exercises try_wait.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let _ = unsafe {
        libc::waitid(
            libc::P_PID,
            exited_child.id(),
            &mut info,
            libc::WEXITED | libc::WNOWAIT,
        )
    };
    let child_slot = Arc::new(Mutex::new(Some(exited_child)));
    let pipe_ring = Arc::new(Mutex::new(PtyRingBuffer::new(1024)));
    run_reader_loop(
        OwnedFd::from(data_rx),
        shut_rx,
        Arc::clone(&child_slot),
        Arc::new(AtomicBool::new(false)),
        Arc::clone(&pipe_ring),
    );
    assert_eq!(pipe_ring.lock().unwrap().read_since(0).bytes, b"hello-pipe");
    assert!(child_slot.lock().unwrap().is_none());

    // Exercise run_reader_loop shutdown wake with None child slot.
    let (idle_rx, _idle_tx) = io::pipe().unwrap();
    let (shut_rx2, mut shut_tx2) = io::pipe().unwrap();
    shut_tx2.write_all(&[1]).unwrap();
    run_reader_loop(
        OwnedFd::from(idle_rx),
        shut_rx2,
        Arc::new(Mutex::new(None)),
        Arc::new(AtomicBool::new(false)),
        Arc::new(Mutex::new(PtyRingBuffer::new(64))),
    );

    // Exercise EINTR retry and non-EINTR stop in write_wake_byte.
    let mut attempts = 0usize;
    write_wake_byte(|_| {
        attempts += 1;
        if attempts < 3 {
            Err(io::Error::from(ErrorKind::Interrupted))
        } else {
            Ok(1)
        }
    });
    assert_eq!(attempts, 3);
    write_wake_byte(|_| Err(io::Error::from(ErrorKind::BrokenPipe)));

    // Exercise reap_exited_child polling beyond 200ms until a delayed-exit child becomes waitable,
    // plus prompt exit when terminated flag is already set.
    let delayed_child = Command::new("/bin/sh")
        .args(["-c", "sleep 0.25"])
        .spawn()
        .unwrap();
    let delayed_slot = Mutex::new(Some(delayed_child));
    reap_exited_child(
        &delayed_slot,
        &AtomicBool::new(false),
        std::time::Duration::from_millis(10),
    );
    assert!(delayed_slot.lock().unwrap().is_none());
    reap_exited_child(
        &Mutex::new(None),
        &AtomicBool::new(true),
        std::time::Duration::from_millis(10),
    );
}

#[test]
fn unix_configure_child_pty_attaches_controlling_tty_in_subprocess() {
    if std::env::var_os("REFORMED_PTY_CHILD_SETUP_TEST").is_none() {
        let (_master, slave) = open_pty_cloexec(80, 24).unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .env("REFORMED_PTY_CHILD_SETUP_TEST", "1")
            .arg("--exact")
            .arg("chat::pty_unix_tests::unix_configure_child_pty_attaches_controlling_tty_in_subprocess")
            .arg("--nocapture")
            .stdin(std::process::Stdio::from(slave))
            .status()
            .unwrap();
        assert!(
            status.success(),
            "child PTY setup test exited with {status}"
        );
        return;
    }
    configure_child_pty().expect("child process should create session and attach controlling PTY");
}

#[tokio::test]
async fn pty_rpc_unix_end_to_end_lifecycle() {
    use hermes_config::GatewayConfig;
    use serde_json::{json, Value};
    use tokio::sync::mpsc;

    use super::{Chat, Conn, Origin, Request};

    let tmp = tempfile::tempdir().unwrap();
    let cfg = GatewayConfig {
        home_dir: Some(tmp.path().to_string_lossy().into_owned()),
        ..Default::default()
    };
    let chat = Arc::new(Chat::new(cfg));
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut local = Conn::new(1, tx, true);
    local.origin = Origin::Local;
    local.host_input = true;

    let call = |method: &str, body: Value| {
        let handler = super::pty_rpc::METHODS
            .iter()
            .find(|(name, _)| *name == method)
            .unwrap()
            .1;
        let chat = Arc::clone(&chat);
        let conn = local.clone();
        async move {
            handler(Request {
                chat,
                conn,
                params: body.as_object().unwrap().clone(),
            })
            .await
        }
    };

    let opened = call("terminal.open", json!({"session_id": "rpc-e2e"}))
        .await
        .expect("terminal.open");
    let pty_id = opened["pty_id"].as_str().unwrap().to_owned();
    let generation = opened["attachment_generation"].as_u64().unwrap();
    assert_eq!(opened["cols"], 80);
    assert_eq!(opened["rows"], 24);

    let resized = call(
        "terminal.resize",
        json!({"session_id": "rpc-e2e", "pty_id": pty_id, "attachment_generation": generation, "cols": 100, "rows": 30}),
    )
    .await
    .expect("terminal.resize");
    assert_eq!(resized["ok"], true);

    let written = call(
        "terminal.write",
        json!({"session_id": "rpc-e2e", "pty_id": pty_id, "attachment_generation": generation, "data": "echo RPC_E2E_OK\n"}),
    )
    .await
    .expect("terminal.write");
    assert_eq!(written["ok"], true);

    let read = call(
        "terminal.read_since",
        json!({"session_id": "rpc-e2e", "pty_id": pty_id, "attachment_generation": generation, "since_seq": 0}),
    )
    .await
    .expect("terminal.read_since");
    assert!(read["output"].is_string());

    let detached = call(
        "terminal.detach",
        json!({"session_id": "rpc-e2e", "pty_id": pty_id, "attachment_generation": generation}),
    )
    .await
    .expect("terminal.detach");
    assert_eq!(detached["ok"], true);

    let reattached = call(
        "terminal.open",
        json!({"session_id": "rpc-e2e", "cols": 90, "rows": 25}),
    )
    .await
    .expect("reattach");
    let gen2 = reattached["attachment_generation"].as_u64().unwrap();
    let closed = call(
        "terminal.close",
        json!({"session_id": "rpc-e2e", "pty_id": pty_id, "attachment_generation": gen2}),
    )
    .await
    .expect("terminal.close");
    assert_eq!(closed["ok"], true);
}
