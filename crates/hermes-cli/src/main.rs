//! Hermes Agent — binary entry point.
//!
//! Initializes logging, parses CLI arguments, and dispatches to the
//! appropriate subcommand handler.

use aes_gcm::aead::Aead;
use aes_gcm::Aes256Gcm;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use clap::CommandFactory;
use clap::Parser;
use clap_complete::{generate, Shell as CompletionShell};
use hermes_agent::provider_profiles;
use hermes_agent::session_persistence::{persist_gateway_result, SessionPersistence};
use hermes_agent::{leading_system_prompt_for_persist, AgentCallbacks, AgentLoop};
use hermes_auth::{
    exchange_refresh_token, AuthManager, FileTokenStore, OAuth2Endpoints, OAuthCredential,
};
use hermes_cli::app::{
    bridge_offered_tools_with, build_agent_config, build_cron_runner_for_registry, build_provider,
    build_standalone_cron_runner, provider_api_key_from_env, provider_oauth_token_from_auth_state,
    select_startup_model_with_fallback_and_auth_resolver,
};
#[cfg(test)]
use hermes_cli::auth::save_nous_auth_state;
use hermes_cli::auth::{
    clear_provider_auth_state_async, discover_existing_anthropic_oauth,
    discover_existing_nous_oauth, discover_existing_openai_codex_oauth,
    discover_existing_openai_oauth, get_anthropic_oauth_status, get_gemini_oauth_auth_status,
    get_qwen_auth_status, login_anthropic_oauth, login_google_gemini_cli_oauth,
    login_nous_device_code, login_openai_codex_device_code, login_openai_device_code,
    nous_auth_state_from_runtime_token, read_nous_auth_state, read_provider_auth_state,
    read_valid_nous_auth_state, resolve_gemini_oauth_runtime_credentials,
    resolve_nous_runtime_credentials, resolve_qwen_runtime_credentials, save_codex_auth_state,
    save_nous_auth_state_async, save_openai_auth_state, save_provider_auth_state,
    AnthropicOAuthLoginOptions, CodexDeviceCodeOptions, GeminiOAuthLoginOptions, NousAuthState,
    NousDeviceCodeOptions, NousRuntimeCredentials, ANTHROPIC_OAUTH_CLIENT_ID,
    ANTHROPIC_OAUTH_TOKEN_URL, CODEX_OAUTH_CLIENT_ID, CODEX_OAUTH_TOKEN_URL,
    DEFAULT_CODEX_BASE_URL, DEFAULT_NOUS_AGENT_KEY_MIN_TTL_SECONDS, DEFAULT_NOUS_CLIENT_ID,
    DEFAULT_NOUS_INFERENCE_URL, DEFAULT_NOUS_PORTAL_URL, NOUS_ACCESS_TOKEN_REFRESH_SKEW_SECONDS,
    QWEN_ACCESS_TOKEN_REFRESH_SKEW_SECONDS, QWEN_OAUTH_CLIENT_ID, QWEN_OAUTH_TOKEN_URL,
};
use hermes_cli::cli::{
    AcpArgs, AuditArgs, AuditSubcommand, AuthArgs, BackupArgs, BenchArgs, BillingArgs, ChatArgs,
    ClawArgs, Cli, CliCommand, CloudflareArgs, CompletionArgs, ComputerUseArgs, ConfigArgs,
    CronArgs, DashboardArgs, DebugArgs, DoctorArgs, DumpArgs, EliteCheckArgs, GatewayArgs,
    ImportAgentArgs, ImportArgs, ImportHermesSessionsArgs, IncidentPackArgs, InsightsArgs,
    KanbanArgs, LoginArgs, LogoutArgs, LogsArgs, LumioArgs, McpArgs, MemoryArgs, MigrateArgs,
    ModelArgs, PairingArgs, PluginsArgs, PolicyArgs, PortalArgs, ProfileArgs, ResumeArgs,
    RotateProvenanceKeyArgs, RouteAutotuneArgs, RouteHealthArgs, RouteLearningArgs, SecretsArgs,
    SessionsArgs, SetupArgs, SkillsArgs, SystemsArgs, TeamsPipelineArgs, ToolsArgs, UninstallArgs,
    UpArgs, UpdateArgs, VerifyProvenanceArgs, WebhookArgs, WhatsappArgs,
};
use hermes_cli::commands::render_qr_to_terminal;
use hermes_cli::config_env::hydrate_env_from_config;
use hermes_cli::model_switch::{
    cached_provider_catalog_status, format_stale_auxiliary_warning, normalize_provider_model,
    normalize_provider_model_for_providers, provider_catalog_entries_for_config,
    provider_model_ids, provider_picker_description, provider_slug_from_provider_model,
    provider_slugs_for_config,
};
use hermes_cli::providers::provider_capability_for;
use hermes_cli::runtime_tool_wiring::{
    wire_cron_scheduler_backend, wire_gateway_clarify_backend, wire_gateway_messaging_backend,
};
use hermes_cli::terminal_backend::build_terminal_backend;
use hermes_cli::{try_open_url, App};
use hermes_cli_ui::tool_preview::{
    build_gateway_tool_progress_message_with_labels, build_tool_label_from_value, tool_emoji,
};
use hermes_config::{
    gateway_pid_path_in, hermes_home, load_config, load_user_config_file, set_user_config_value,
    state_dir, user_config_field_display, validate_config, GatewayConfig, PlatformConfig,
    UnauthorizedDmBehavior,
};
use hermes_core::AgentError;
use hermes_core::ParseMode;
use hermes_core::{MessageRole, StreamChunk};
use hermes_cron::{
    cron_scheduler_for_data_dir, CronCompletionEvent, CronError, CronScheduler, DeliverTarget,
    FileJobPersistence,
};
use hermes_gateway::gateway::GatewayConfig as RuntimeGatewayConfig;
#[cfg(any(
    feature = "gateway-api-server",
    feature = "gateway-dingtalk",
    feature = "gateway-ntfy",
    feature = "gateway-telegram",
    feature = "gateway-webhook",
    feature = "gateway-wecom-callback",
    feature = "gateway-weixin"
))]
use hermes_gateway::gateway::IncomingMessage as GatewayIncomingMessage;
use hermes_gateway::gateway::{GroupAccessMode, PlatformAccessPolicy};
use hermes_gateway::hooks::HookRegistry;
#[cfg(feature = "gateway-api-server")]
use hermes_gateway::platforms::api_server::{ApiInboundRequest, ApiServerAdapter, ApiServerConfig};
#[cfg(feature = "gateway-bluebubbles")]
use hermes_gateway::platforms::bluebubbles::{BlueBubblesAdapter, BlueBubblesConfig};
#[cfg(feature = "gateway-dingtalk")]
use hermes_gateway::platforms::dingtalk::{DingTalkAdapter, DingTalkConfig};
#[cfg(feature = "gateway-discord")]
use hermes_gateway::platforms::discord::{
    DiscordAdapter, DiscordChannelControls, DiscordChannelSkillBinding, DiscordConfig,
};
#[cfg(feature = "gateway-email")]
use hermes_gateway::platforms::email::{EmailAdapter, EmailConfig};
#[cfg(feature = "gateway-feishu")]
use hermes_gateway::platforms::feishu::{FeishuAdapter, FeishuConfig};
#[cfg(feature = "gateway-homeassistant")]
use hermes_gateway::platforms::homeassistant::{HomeAssistantAdapter, HomeAssistantConfig};
#[cfg(feature = "gateway-matrix")]
use hermes_gateway::platforms::matrix::{MatrixAdapter, MatrixConfig};
#[cfg(feature = "gateway-mattermost")]
use hermes_gateway::platforms::mattermost::{MattermostAdapter, MattermostConfig};
#[cfg(feature = "gateway-ntfy")]
use hermes_gateway::platforms::ntfy::{NtfyAdapter, NtfyConfig};
#[cfg(feature = "gateway-qqbot")]
use hermes_gateway::platforms::qqbot::{QqBotAdapter, QqBotConfig};
#[cfg(feature = "gateway-signal")]
use hermes_gateway::platforms::signal::{SignalAdapter, SignalConfig};
#[cfg(feature = "gateway-slack")]
use hermes_gateway::platforms::slack::{SlackAdapter, SlackConfig};
#[cfg(feature = "gateway-sms")]
use hermes_gateway::platforms::sms::{SmsAdapter, SmsConfig};
#[cfg(feature = "gateway-telegram")]
use hermes_gateway::platforms::telegram::{TelegramAdapter, TelegramConfig};
#[cfg(feature = "gateway-webhook")]
use hermes_gateway::platforms::webhook::{WebhookAdapter, WebhookConfig, WebhookPayload};
#[cfg(feature = "gateway-wecom")]
use hermes_gateway::platforms::wecom::{WeComAdapter, WeComConfig};
#[cfg(feature = "gateway-wecom-callback")]
use hermes_gateway::platforms::wecom_callback::{
    WeComCallbackAdapter, WeComCallbackApp, WeComCallbackConfig,
};
#[cfg(feature = "gateway-weixin")]
use hermes_gateway::platforms::weixin::{WeChatAdapter, WeixinConfig};
#[cfg(feature = "gateway-whatsapp")]
use hermes_gateway::platforms::whatsapp::{WhatsAppAdapter, WhatsAppConfig};
use hermes_gateway::tool_backends::ClarifyDispatcher;
use hermes_gateway::{
    ActiveSessionControl, DmManager, Gateway, GatewayRuntimeContext, SessionManager,
};
use hermes_skills::{FileSkillStore, SkillManager};
use hermes_telemetry::init_telemetry_from_env;
use hermes_tool_planning::{resolve_platform_tool_schemas, tool_definition_summary};
use hermes_tools::{default_tool_policy_counters_path, load_tool_policy_counters, ToolRegistry};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
#[cfg(any(
    feature = "gateway-api-server",
    feature = "gateway-dingtalk",
    feature = "gateway-ntfy",
    feature = "gateway-webhook",
    feature = "gateway-wecom-callback",
    feature = "gateway-weixin"
))]
use tokio::sync::mpsc;

// Keep these includes in the original item order. This first split is layout-only:
// every item remains in the binary crate-root namespace while the entrypoint is
// decomposed by subsystem for reviewability and follow-up module extraction.
include!("main/startup_helpers.rs");
include!("main/entrypoint.rs");
include!("main/interactive_resume.rs");
include!("main/tools_config.rs");
include!("main/gateway_service.rs");
include!("main/gateway_launchd.rs");
include!("main/gateway_command.rs");
include!("main/gateway_access.rs");
include!("main/gateway_adapters.rs");
include!("main/auth_providers.rs");
include!("main/auth_commands.rs");
include!("main/cron_webhook.rs");
include!("main/setup_flow.rs");
include!("main/doctor_routes.rs");
include!("main/status_debug_profile.rs");
include!("main/desktop_gateway.rs");
#[cfg(test)]
mod isolated_test_profile;

#[cfg(test)]
mod test_subprocess_helpers {
    use std::io::{self, Read, Write};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
    use std::thread;
    use std::time::{Duration, Instant};

    const DRAIN_TIMEOUT: Duration = Duration::from_millis(200);

    pub(crate) fn spawn_pipe_reader<R: Read + Send + 'static>(
        mut reader: R,
    ) -> Receiver<io::Result<Vec<u8>>> {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let res = reader.read_to_end(&mut buf).map(|_| buf);
            let _ = tx.send(res);
        });
        rx
    }

    fn drain_pipe(rx: Receiver<io::Result<Vec<u8>>>, stream: &str) -> io::Result<String> {
        match rx.recv_timeout(DRAIN_TIMEOUT) {
            Ok(res) => res.map(|buf| String::from_utf8_lossy(&buf).into_owned()),
            Err(RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out draining {stream}"),
            )),
            Err(RecvTimeoutError::Disconnected) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("{stream} reader disconnected"),
            )),
        }
    }

    pub(crate) fn wait_bounded(
        mut child: Child,
        timeout: Duration,
        label: &str,
        stdout_rx: Receiver<io::Result<Vec<u8>>>,
        stderr_rx: Receiver<io::Result<Vec<u8>>>,
    ) -> (ExitStatus, String, String) {
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait().expect("poll test subprocess") {
                Some(status) => break status,
                None if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let stdout =
                        drain_pipe(stdout_rx, "stdout").unwrap_or_else(|e| format!("<{e}>"));
                    let stderr =
                        drain_pipe(stderr_rx, "stderr").unwrap_or_else(|e| format!("<{e}>"));
                    panic!(
                        "{label} timed out after {}s\nstdout:\n{stdout}\nstderr:\n{stderr}",
                        timeout.as_secs()
                    );
                }
                None => thread::sleep(Duration::from_millis(25)),
            }
        };
        let stdout = drain_pipe(stdout_rx, "stdout").expect("stdout drain failed");
        let stderr = drain_pipe(stderr_rx, "stderr").expect("stderr drain failed");
        (status, stdout, stderr)
    }

    pub(crate) fn run_bounded(
        cmd: &mut Command,
        stdin_bytes: Option<&[u8]>,
        timeout: Duration,
        label: &str,
    ) -> (ExitStatus, String, String) {
        cmd.stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn test subprocess");
        let stdout_rx = spawn_pipe_reader(child.stdout.take().expect("piped stdout"));
        let stderr_rx = spawn_pipe_reader(child.stderr.take().expect("piped stderr"));
        if let Some(bytes) = stdin_bytes {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(bytes);
            }
        }
        wait_bounded(child, timeout, label, stdout_rx, stderr_rx)
    }

    #[test]
    fn bounded_child_collects_the_test_listing() {
        let name = "test_subprocess_helpers::subprocess_helpers_cover_drain_and_timeout_paths";
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--list", "--exact", name]);
        let (status, stdout, stderr) =
            run_bounded(&mut cmd, None, Duration::from_secs(10), "list tests");
        assert!(status.success(), "{stderr}");
        assert!(stdout.contains(name), "{stdout}");
    }

    #[test]
    fn subprocess_helpers_cover_drain_and_timeout_paths() {
        let (_tx, timeout_rx) = mpsc::channel();
        assert_eq!(
            drain_pipe(timeout_rx, "stdout").unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        let (tx, disc_rx) = mpsc::channel();
        drop(tx);
        assert_eq!(
            drain_pipe(disc_rx, "stderr").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );

        #[cfg(unix)]
        {
            let child = Command::new("sh")
                .args(["-c", "sleep 5"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let (tx1, rx1) = mpsc::channel();
            let (tx2, rx2) = mpsc::channel();
            drop((tx1, tx2));
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                wait_bounded(child, Duration::from_millis(10), "timeout-test", rx1, rx2)
            }));
            assert!(res.is_err());
        }
    }
}

include!("main/tests.rs");
