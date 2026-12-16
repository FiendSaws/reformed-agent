//! # hermes-gateway
//!
//! Message gateway and platform adapters for the Hermes Agent system.
//!
//! This crate implements the message gateway system (Requirement 7), providing:
//! - A unified `Gateway` orchestrator for all platform adapters
//! - Session management with configurable reset policies
//! - Streaming output management for progressive message updates
//! - Media caching for images, audio, and documents
//! - DM pairing mechanism for unauthorized user handling
//! - Platform-specific adapters behind feature flags

pub mod adapter;
pub mod agent_cache;
pub mod background;
pub mod channel_directory;
pub mod chat_mute;
pub mod commands;
pub mod delivery;
pub mod dm;
pub mod format;
pub mod gateway;
pub mod hooks;
pub mod markdown_split;
pub mod media;
pub mod mirror;
pub mod multiplex;
pub mod pairing;
pub mod platforms;
pub mod relay;
pub mod relay_scope;
pub mod reply_recovery;
pub mod session;
pub mod session_control;
pub mod sticker_cache;
pub mod stream;
pub mod tool_backends;
pub mod voice;
pub mod voice_mixer;

#[cfg(test)]
#[allow(
    dead_code,
    reason = "adapter suites that use it sit behind platform features"
)]
mod conformance;

// Re-export core types from hermes-core
pub use hermes_core::errors::GatewayError;
pub use hermes_core::traits::{ParseMode, PlatformAdapter};
pub use hermes_core::types::Message;

// Re-export gateway orchestrator and runtime context
pub use gateway::{
    Gateway, GatewayRuntimeContext, SessionRewindHandler, SessionRewindRequest,
    SessionStopContinuationHandler, StopContinuationOutcome,
};

// Re-export gateway cache/session-control contracts
pub use agent_cache::{
    agent_config_signature, extract_cache_busting_config, AgentConfigSignatureInput,
    GatewayAgentCache,
};
pub use session_control::{
    build_session_key, ActiveSessionControl, AgentActivitySummary, BusyInputMode,
    BusyMessageDecision, BusySessionCoordinator, MessageEvent, MessageType, ProcessingOutcome,
    SessionFencePermit, SessionFenceWaiter, SessionSource, TurnAdmission,
};

// Re-export session management
pub use session::{Session, SessionManager};

// Re-export stream management
pub use stream::{StreamHandle, StreamManager};

// Re-export media caching
pub use media::MediaCache;

// Re-export DM management
pub use channel_directory::{ChannelDirectory, ChannelEntry};
pub use delivery::{
    parse_target, parse_target_with_origin, DeadTargetRegistry, DeliveryItem, DeliveryOrigin,
    DeliveryQueue, DeliveryRouter, DeliveryTarget,
};
pub use dm::{DmDecision, DmManager};
pub use mirror::MirrorManager;
pub use pairing::{PairingManager, PairingState};
pub use relay::{
    is_loopback_relay_host, relay_client_credentials_form, relay_close_disposition, relay_dial_url,
    relay_dual_write_scope_id, relay_fetch_client_credentials_identity_token,
    relay_going_idle_frame, relay_identity_provider_config_from_sources, relay_identity_token_mode,
    relay_inbound_ack_frame, relay_media_base_url, relay_passthrough_forward_from_frame,
    relay_platform_state_for_close, relay_policy_url, relay_relevance_policy,
    relay_scope_id_from_source, relay_wake_url_from_sources, require_tls_or_loopback_relay_url,
    validate_relay_dial_redirect_hop, RelayCloseDisposition, RelayIdentityProviderConfig,
    RelayIdentityTokenError, RelayIdentityTokenMode, RelayPassthroughForward, RelayRelevancePolicy,
    RELAY_UNAUTHORIZED_CLOSE_CODE,
};
pub use relay_scope::{
    looks_like_telegram_private_chat_id, relay_with_cached_scope, RelayCachedScope,
};
pub use sticker_cache::{StickerCache, StickerMeta};

// Re-export adapter base
pub use adapter::BasePlatformAdapter;

// Re-export platform adapters behind feature flags

#[cfg(feature = "telegram")]
pub use platforms::telegram::TelegramAdapter;

#[cfg(feature = "discord")]
pub use platforms::discord::DiscordAdapter;

#[cfg(feature = "slack")]
pub use platforms::slack::SlackAdapter;

#[cfg(feature = "whatsapp")]
pub use platforms::whatsapp::WhatsAppAdapter;

#[cfg(feature = "signal")]
pub use platforms::signal::SignalAdapter;

#[cfg(feature = "matrix")]
pub use platforms::matrix::MatrixAdapter;

#[cfg(feature = "mattermost")]
pub use platforms::mattermost::MattermostAdapter;

#[cfg(feature = "dingtalk")]
pub use platforms::dingtalk::DingTalkAdapter;

#[cfg(feature = "feishu")]
pub use platforms::feishu::FeishuAdapter;

#[cfg(feature = "wecom")]
pub use platforms::wecom::WeComAdapter;

#[cfg(feature = "wecom-callback")]
pub use platforms::wecom_callback::WeComCallbackAdapter;

#[cfg(feature = "weixin")]
pub use platforms::weixin::WeChatAdapter;

#[cfg(feature = "qqbot")]
pub use platforms::qqbot::QqBotAdapter;

#[cfg(feature = "bluebubbles")]
pub use platforms::bluebubbles::BlueBubblesAdapter;

#[cfg(feature = "email")]
pub use platforms::email::EmailAdapter;

#[cfg(feature = "sms")]
pub use platforms::sms::SmsAdapter;

#[cfg(feature = "homeassistant")]
pub use platforms::homeassistant::HomeAssistantAdapter;

#[cfg(feature = "ntfy")]
pub use platforms::ntfy::NtfyAdapter;

#[cfg(feature = "api-server")]
pub use platforms::api_server::ApiServerAdapter;

#[cfg(feature = "webhook")]
pub use platforms::webhook::WebhookAdapter;

#[cfg(test)]
pub(crate) mod test_child {
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Output, Stdio};
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    #[allow(dead_code)]
    const CHILD_TIMEOUT: Duration = Duration::from_secs(15);
    const PIPE_DRAIN_GRACE: Duration = Duration::from_millis(500);

    struct PipeReader {
        buf: Arc<Mutex<Vec<u8>>>,
        done_rx: mpsc::Receiver<()>,
        finished: bool,
        thread: JoinHandle<()>,
    }

    impl PipeReader {
        fn spawn<R: Read + Send + 'static>(mut reader: R) -> Self {
            let buf = Arc::new(Mutex::new(Vec::new()));
            let buf_clone = Arc::clone(&buf);
            let (tx, done_rx) = mpsc::channel();
            let thread = std::thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            let mut guard = buf_clone.lock().expect("pipe lock");
                            guard.extend_from_slice(&chunk[..n]);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                let _ = tx.send(());
            });
            Self {
                buf,
                done_rx,
                finished: false,
                thread,
            }
        }

        fn wait_until(&mut self, deadline: Instant) -> bool {
            let rem = deadline.saturating_duration_since(Instant::now());
            self.finished = !matches!(
                self.done_rx.recv_timeout(rem),
                Err(RecvTimeoutError::Timeout)
            );
            self.finished
        }

        fn finish_bounded(self, grace: Duration) -> (Vec<u8>, bool) {
            let closed = self.finished
                || !matches!(
                    self.done_rx.recv_timeout(grace),
                    Err(RecvTimeoutError::Timeout)
                );
            if closed {
                let _ = self.thread.join();
            }
            let bytes = self.buf.lock().expect("pipe lock").clone();
            (bytes, closed)
        }
    }

    #[cfg(unix)]
    fn kill_process_tree(pid: u32) -> bool {
        Command::new("kill")
            .args(["-s", "KILL", "--", &format!("-{pid}")])
            .status()
            .is_ok_and(|s| s.success())
    }

    #[cfg(windows)]
    fn kill_process_tree(pid: u32) -> bool {
        Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    #[allow(dead_code)]
    pub(crate) fn run_command_bounded(command: &mut Command, label: &str) -> Output {
        try_run_command_bounded(command, label, CHILD_TIMEOUT).unwrap_or_else(|e| panic!("{e}"))
    }

    fn try_run_command_bounded(
        command: &mut Command,
        label: &str,
        timeout: Duration,
    ) -> Result<Output, String> {
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {label}: {e}"));

        let pid = child.id();
        let mut stdout_reader = PipeReader::spawn(child.stdout.take().expect("piped stdout"));
        let mut stderr_reader = PipeReader::spawn(child.stderr.take().expect("piped stderr"));

        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child
                .try_wait()
                .unwrap_or_else(|e| panic!("wait for {label}: {e}"))
            {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = kill_process_tree(pid);
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(25));
        };

        let timed_out_draining = status.is_some()
            && !(stdout_reader.wait_until(deadline) && stderr_reader.wait_until(deadline));
        // Post-exit descendant-tree termination is guaranteed on Unix via `process_group(0)`
        // + `kill -s KILL -- -{pid}`; on Windows, `taskkill /PID` cannot reliably locate
        // descendants after the direct child exits, so Windows falls back to bounded
        // `PIPE_DRAIN_GRACE` snapshotting and returns an error without blocking.
        #[cfg(unix)]
        if timed_out_draining {
            let _ = kill_process_tree(pid);
        }
        let (stdout, stdout_closed) = stdout_reader.finish_bounded(PIPE_DRAIN_GRACE);
        let (stderr, stderr_closed) = stderr_reader.finish_bounded(PIPE_DRAIN_GRACE);
        finalize_bounded_output(
            label,
            timeout,
            if timed_out_draining { None } else { status },
            stdout,
            stdout_closed,
            stderr,
            stderr_closed,
        )
    }

    fn finalize_bounded_output(
        label: &str,
        timeout: Duration,
        status: Option<std::process::ExitStatus>,
        stdout: Vec<u8>,
        stdout_closed: bool,
        stderr: Vec<u8>,
        stderr_closed: bool,
    ) -> Result<Output, String> {
        let Some(status) = status else {
            return Err(format!(
                "{label} timed out after {}ms\nstdout:\n{}\nstderr:\n{}",
                timeout.as_millis(),
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr),
            ));
        };
        if !stdout_closed || !stderr_closed {
            return Err(format!(
                "{label} pipe drain timed out\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr),
            ));
        }
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    #[allow(dead_code)]
    pub(crate) fn run_isolated_in_module(module: &str, test: &str) -> bool {
        if std::env::var_os("HERMES_COVERAGE_GEN_ISOLATED").is_some() {
            return false;
        }
        let path = format!("{module}::{test}");
        let name = path
            .split_once("::")
            .map_or(path.as_str(), |(_, rest)| rest);
        let mut command = Command::new(std::env::current_exe().expect("test binary")); // nosemgrep: rust.lang.security.current-exe.current-exe
        command
            .args([name, "--exact", "--test-threads=1", "--nocapture"])
            .env("HERMES_COVERAGE_GEN_ISOLATED", "1");
        let out = run_command_bounded(&mut command, name);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated test {name} failed:\n{stdout}\n{stderr}"
        );
        true
    }

    #[test]
    fn try_run_command_bounded_captures_output() {
        #[cfg(windows)]
        let mut command = {
            let mut cmd = Command::new("cmd");
            cmd.args(["/C", "echo hello"]);
            cmd
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "printf out; printf err >&2"]);
            cmd
        };
        let out = try_run_command_bounded(&mut command, "echo-child", Duration::from_secs(5))
            .expect("command should succeed");
        assert!(out.status.success());
        assert!(!out.stdout.is_empty());
        let drain_err = finalize_bounded_output(
            "drain-child",
            Duration::from_secs(1),
            Some(out.status),
            b"partial".to_vec(),
            false,
            Vec::new(),
            true,
        )
        .unwrap_err();
        assert!(drain_err.contains("pipe drain timed out"), "{drain_err}");
        assert!(drain_err.contains("partial"), "{drain_err}");
    }

    #[test]
    fn try_run_command_bounded_kills_hung_child() {
        #[cfg(windows)]
        let mut command = {
            let mut cmd = Command::new("ping");
            cmd.args(["-n", "6", "127.0.0.1"]);
            cmd
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "sleep 30 & wait"]);
            cmd
        };
        let err = try_run_command_bounded(&mut command, "hung-child", Duration::from_millis(50))
            .unwrap_err();
        assert!(err.contains("hung-child timed out after"), "{err}");
    }

    #[test]
    fn pipe_reader_finish_bounded_snapshots_when_pipe_stays_open() {
        struct BlockingReader {
            step: u8,
            ready: mpsc::Sender<()>,
            release: mpsc::Receiver<()>,
        }
        impl Read for BlockingReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                match self.step {
                    0 => {
                        self.step = 1;
                        Err(std::io::Error::from(std::io::ErrorKind::Interrupted))
                    }
                    1 => {
                        self.step = 2;
                        let data = b"partial";
                        buf[..data.len()].copy_from_slice(data);
                        Ok(data.len())
                    }
                    _ => {
                        let _ = self.ready.send(());
                        let _ = self.release.recv_timeout(Duration::from_secs(2));
                        let _ = self.ready.send(());
                        Err(std::io::Error::other("forced eof"))
                    }
                }
            }
        }

        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let reader = PipeReader::spawn(BlockingReader {
            step: 0,
            ready: ready_tx,
            release: release_rx,
        });
        ready_rx.recv().expect("reader should reach blocking read");
        let started = Instant::now();
        let (bytes, closed) = reader.finish_bounded(Duration::from_millis(25));
        assert!(!closed);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(bytes, b"partial");
        let _ = release_tx.send(());
        let _ = ready_rx.recv();
    }

    #[cfg(unix)]
    #[test]
    fn kill_process_tree_terminates_process_group() {
        let mut command = Command::new("sleep");
        command.arg("30").process_group(0);
        let mut child = command.spawn().expect("spawn sleep");
        assert!(kill_process_tree(child.id()));
        let status = child.wait().expect("wait killed child");
        assert!(!status.success());
    }

    #[cfg(unix)]
    #[test]
    fn try_run_command_bounded_kills_post_exit_descendant_holding_pipes() {
        struct KillOnDrop(String);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = Command::new("kill")
                    .args(["-s", "KILL", "--", &self.0])
                    .status();
            }
        }

        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30 & pid=$!; printf 'partial:%s\\n' \"$pid\""]);
        let err = try_run_command_bounded(&mut command, "leaked-pipe", Duration::from_millis(120))
            .unwrap_err();
        assert!(err.contains("leaked-pipe timed out after"), "{err}");
        let descendant_pid = err
            .split("partial:")
            .nth(1)
            .and_then(|rest| rest.lines().next())
            .expect("stdout should contain descendant pid")
            .trim()
            .to_string();
        let _cleanup = KillOnDrop(descendant_pid.clone());
        let alive = Command::new("kill")
            .args(["-0", &descendant_pid])
            .status()
            .is_ok_and(|s| s.success());
        assert!(!alive, "descendant pid {descendant_pid} survived cleanup");
    }
}
