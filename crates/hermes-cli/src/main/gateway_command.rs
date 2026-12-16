type ToolStartCallback = Box<dyn Fn(&str, &serde_json::Value) + Send + Sync>;
type ToolCompleteCallback = Box<dyn Fn(&str, &str) + Send + Sync>;

include!("gateway_command/desktop.rs");
include!("gateway_command/migrate.rs");

/// Ctrl+C, or on Unix the SIGTERM `reformed gateway stop` sends. Listening starts on the call, not
/// when the future is first polled, so a signal sent as soon as the run reports ready is not met
/// by the default action, which ends the process before it shuts down.
fn gateway_shutdown_signal() -> Result<impl std::future::Future<Output = ()>, AgentError> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let listen = |kind: SignalKind, name: &str| {
            signal(kind).map_err(|e| AgentError::Io(format!("Failed to listen for {name}: {e}")))
        };
        let mut interrupt = listen(SignalKind::interrupt(), "Ctrl+C")?;
        let mut term = listen(SignalKind::terminate(), "SIGTERM")?;
        Ok(async move {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = term.recv() => {}
            }
        })
    }
    #[cfg(not(unix))]
    {
        let mut ctrl_c = tokio::signal::windows::ctrl_c()
            .map_err(|e| AgentError::Io(format!("Failed to listen for Ctrl+C: {e}")))?;
        Ok(async move {
            ctrl_c.recv().await;
        })
    }
}

/// Handle `reformed gateway [action]`.
fn build_gateway_cron_scheduler(
    cli: &Cli,
    config: &GatewayConfig,
    tool_registry: &ToolRegistry,
) -> (PathBuf, CronScheduler) {
    let cron_dir = hermes_state_root(cli).join("cron");
    let default_model = config
        .model
        .clone()
        .unwrap_or_else(|| "gpt-5.5".to_string());
    let inbox_config = hermes_cron::InboxDeliveryConfig::for_cron_dir(&cron_dir);
    let cron_persistence = Arc::new(FileJobPersistence::with_dir(cron_dir.clone()));
    let cron_llm = build_provider(config, &default_model);
    let cron_runner = Arc::new(
        build_cron_runner_for_registry(config, cron_llm, tool_registry)
            .with_inbox_config(inbox_config),
    );
    (cron_dir, CronScheduler::new(cron_persistence, cron_runner))
}

// A spawned task owns the gateway for as long as its borrowed method is running.
async fn gateway_task<Interval, Output>(
    gateway: Arc<Gateway>,
    run: impl AsyncFnOnce(&Gateway, Interval) -> Output,
    interval: Interval,
) -> Output {
    run(&gateway, interval).await
}

#[allow(clippy::too_many_arguments)]
async fn run_gateway(
    cli: Cli,
    action: Option<String>,
    _platform: Option<String>,
    _system: bool,
    all: bool,
    force: bool,
    _run_as_user: Option<String>,
    _replace: bool,
    dry_run: bool,
    yes: bool,
    _deep: bool,
) -> Result<(), AgentError> {
    let config =
        load_config(cli.config_dir.as_deref()).map_err(|e| AgentError::Config(e.to_string()))?;

    match action.as_deref() {
        Some("install") => {
            install_gateway_service(force, dry_run)?;
            return Ok(());
        }
        Some("uninstall") => {
            uninstall_gateway_service(dry_run)?;
            return Ok(());
        }
        Some("migrate-legacy") => {
            migrate_legacy_gateway_services(dry_run, yes)?;
            return Ok(());
        }
        Some("restart") => {
            #[cfg(target_os = "macos")]
            if try_restart_gateway_service()? {
                println!("Gateway service restarted.");
                return Ok(());
            }
            #[cfg(windows)]
            stop_windows_gateway(&hermes_state_root(&cli)).await?;
            #[cfg(not(windows))]
            stop_gateway_for_restart(&cli).await;
            return Box::pin(run_gateway(
                cli,
                Some("run".to_string()),
                None,
                false,
                all,
                force,
                None,
                false,
                false,
                yes,
                false,
            ))
            .await;
        }
        Some("setup") => {
            run_gateway_setup(&cli).await?;
        }
        None | Some("run") | Some("start") => {
            #[cfg(target_os = "macos")]
            if matches!(action.as_deref(), Some("start")) && try_start_gateway_service()? {
                println!("Gateway service started.");
                return Ok(());
            }
            println!("Starting Hermes Gateway...");
            run_sessions_db_auto_maintenance(&config);

            // List enabled platforms
            let enabled: Vec<&String> = config
                .platforms
                .iter()
                .filter(|(_, pc)| pc.enabled)
                .map(|(name, _)| name)
                .collect();

            if enabled.is_empty() {
                println!(
                    "Note: no chat platforms enabled in config.yaml — gateway still runs cron + HTTP webhooks."
                );
            } else if gateway_allowlist_startup_would_warn(&config) {
                tracing::warn!(
                    "No gateway user allowlist or allow-all override configured; set platform *_ALLOWED_USERS or explicit *_ALLOW_ALL_USERS to silence this warning"
                );
                println!(
                    "Warning: no gateway user allowlist configured. Set platform *_ALLOWED_USERS or explicit *_ALLOW_ALL_USERS=true if this is intentional."
                );
            }
            let requirement_issues = gateway_requirement_issues(&config);
            if !requirement_issues.is_empty() {
                let mut msg = String::from("Gateway requirement check failed:\n");
                for issue in requirement_issues {
                    msg.push_str("  - ");
                    msg.push_str(&issue);
                    msg.push('\n');
                }
                msg.push_str("Run `reformed gateway setup` or `reformed auth login <provider>` to fix these issues before starting.");
                return Err(AgentError::Config(msg));
            }

            #[cfg(any(unix, windows))]
            let mut desktop = claim_desktop_runtime(&hermes_state_root(&cli))?;
            let pid_path = gateway_pid_path_for_cli(&cli);
            #[cfg(not(windows))]
            if let Some(pid) = read_gateway_pid(&pid_path) {
                if gateway_pid_owns_home(&hermes_state_root(&cli), pid) {
                    println!(
                        "Gateway already appears to be running (PID {}, file {}). Stop it first or remove a stale PID file.",
                        pid,
                        pid_path.display()
                    );
                    return Ok(());
                }
                cleanup_stale_gateway_metadata(&pid_path);
            }

            if !enabled.is_empty() {
                println!(
                    "Enabled platforms: {}",
                    enabled
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }

            // Build gateway runtime and context-aware message handler.
            let runtime_gateway_config = RuntimeGatewayConfig {
                model: config.model.clone(),
                model_switch_persist_by_default: config.model_switch.persist_switch_by_default,
                model_switch_config_path: Some(
                    hermes_state_root(&cli)
                        .join("config.yaml")
                        .to_string_lossy()
                        .to_string(),
                ),
                streaming_enabled: config.streaming.enabled,
                display: config.display.clone(),
                service_tier: config.agent.normalized_service_tier(),
                quick_commands: config.quick_commands.clone(),
                kanban_dispatch_in_gateway: config.kanban.dispatch_in_gateway,
                ..RuntimeGatewayConfig::default()
            };
            let session_manager = Arc::new(SessionManager::new(config.session.clone()));
            let dm_manager = build_gateway_dm_manager(&config);
            let session_browsers =
                hermes_tools::SessionBrowsers::new(hermes_tools::isolated_browser_backend_from_env);
            let browser_releases = hermes_tools::session_browsers::BrowserReleaseQueue::start(
                session_browsers.clone(),
            );
            let gateway = Arc::new(
                Gateway::new(session_manager, dm_manager, runtime_gateway_config)
                    .with_browser_retirement(browser_releases.retirer()),
            );
            gateway
                .set_platform_access_policies(build_gateway_platform_access_policies(&config))
                .await;
            let mut hook_registry = HookRegistry::new();
            hook_registry.register_builtins();
            hook_registry.discover_and_load(&hermes_home().join("hooks"));
            gateway.set_hook_registry(Arc::new(hook_registry)).await;
            gateway
                .emit_hook_event(
                    "gateway:startup",
                    serde_json::json!({
                        "enabled_platforms": enabled.iter().map(|s| s.as_str()).collect::<Vec<_>>()
                    }),
                )
                .await;

            let tool_registry = Arc::new(ToolRegistry::new());
            let terminal_backend = build_terminal_backend(&config);
            let skill_store = Arc::new(FileSkillStore::new(hermes_config::skills_dir()));
            let skill_provider: Arc<dyn hermes_core::SkillProvider> =
                Arc::new(SkillManager::new(skill_store));
            // The registry's own browser tools refuse: a turn runs its
            // session's instead, and nothing else may share a browser.
            hermes_tools::register_builtin_tools_with_browser(
                &tool_registry,
                terminal_backend.clone(),
                skill_provider,
                hermes_tools::unbound_browser(),
            );
            let clarify_dispatcher = ClarifyDispatcher::new();
            let (msg_handler, stream_handler) = build_gateway_message_handlers(
                Arc::new(config.clone()),
                tool_registry.clone(),
                terminal_backend,
                gateway.clone(),
                clarify_dispatcher.clone(),
            );
            gateway.set_message_handler_with_context(msg_handler).await;
            gateway
                .set_streaming_handler_with_context(stream_handler)
                .await;
            gateway
                .set_session_stop_continuation_handler(
                    hermes_cli::app::build_gateway_stop_continuation_handler(
                        hermes_config::hermes_home(),
                    ),
                )
                .await;

            // Cron: same on-disk dir as `reformed cron` + real LLM/tools as the gateway agent.
            let (cron_dir, mut cron_scheduler) =
                build_gateway_cron_scheduler(&cli, &config, &tool_registry);
            tokio::fs::create_dir_all(&cron_dir)
                .await
                .map_err(|e| AgentError::Io(format!("cron dir {}: {}", cron_dir.display(), e)))?;
            let (cron_tx, cron_rx) = broadcast::channel::<CronCompletionEvent>(64);
            let cron_platform_rx = cron_tx.subscribe();
            cron_scheduler.set_completion_broadcast(cron_tx);
            cron_scheduler
                .load_persisted_jobs()
                .await
                .map_err(|e| AgentError::Config(format!("cron load: {e}")))?;
            cron_scheduler.start().await;
            let cron_scheduler = Arc::new(cron_scheduler);
            wire_cron_scheduler_backend(&tool_registry, cron_scheduler.clone());
            wire_gateway_messaging_backend(&tool_registry, gateway.clone());
            wire_gateway_clarify_backend(&tool_registry, clarify_dispatcher);
            let webhooks_path = hermes_state_root(&cli).join("webhooks.json");
            let cron_dir_display = cron_dir.display();
            let webhooks_display = webhooks_path.display();
            tracing::info!(cron_dir = %cron_dir_display, webhooks = %webhooks_display, "gateway cron scheduler + HTTP webhook fan-out");
            println!(
                "Cron jobs: {}  |  Webhook registry: {}",
                cron_dir.display(),
                webhooks_path.display()
            );

            let mut sidecar_tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
            spawn_sidecar(
                &mut sidecar_tasks,
                run_cron_webhook_delivery_loop(cron_rx, webhooks_path.clone()),
            );

            gateway.enable_reply_recovery(&hermes_state_root(&cli), process_pid_is_alive);
            register_gateway_adapters(&config, gateway.clone(), &mut sidecar_tasks).await?;

            if gateway.adapter_names().await.is_empty() {
                if enabled.is_empty() {
                    println!("No chat adapters enabled; cron + webhooks still active.");
                } else {
                    return Err(AgentError::Config(
                        "Gateway startup failed: platforms are enabled but no adapters registered."
                            .to_string(),
                    ));
                }
            }

            gateway.start_all().await?;
            use futures::FutureExt as _;
            spawn_sidecar(
                &mut sidecar_tasks,
                gateway_task(
                    gateway.clone(),
                    Gateway::recover_pending_replies_with_retries,
                    std::time::Duration::from_secs(60),
                )
                .map(log_recovered_pending_replies),
            );
            spawn_sidecar(
                &mut sidecar_tasks,
                run_cron_gateway_delivery_loop(cron_platform_rx, gateway.clone()),
            );
            spawn_sidecar(
                &mut sidecar_tasks,
                gateway_task(gateway.clone(), Gateway::platform_reconnect_watcher, 20),
            );
            spawn_sidecar(
                &mut sidecar_tasks,
                gateway_task(gateway.clone(), Gateway::session_expiry_watcher, 300),
            );
            // Listen before `gateway stop` can find this process through the pid file or ensure
            // can report it ready through the socket: a SIGTERM sent before the listeners exist
            // takes the default action and leaves the socket and state file behind.
            let shutdown = gateway_shutdown_signal();
            let own_pid = std::process::id();
            write_gateway_pid(&pid_path, own_pid)?;
            // Ready for the desktop only now, so `gateway stop` can stop what ensure reports.
            #[cfg(any(unix, windows))]
            if let Some(runtime) = desktop.as_mut() {
                let chat = hermes_desktop_gateway::Chat::new(config.clone());
                handle_desktop_runtime_serve_result(runtime.serve(chat), &pid_path).await?;
            }
            let idle_browsers = session_browsers.clone();
            let (stop_idle_browser_sweep, mut stop_idle) = tokio::sync::oneshot::channel();
            let idle_browser_sweep = tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
                loop {
                    tokio::select! {
                        biased;
                        _ = &mut stop_idle => break,
                        _ = ticker.tick() => {}
                    }
                    idle_browsers
                        .release_idle(hermes_tools::session_browsers::SESSION_BROWSER_MAX_IDLE)
                        .await;
                }
            });
            println!("Gateway runtime initialized with context-aware model/provider routing.");
            println!("Gateway is ready. Press Ctrl+C to stop.");
            #[cfg(windows)]
            let shutdown = shutdown.map(|signal| async {
                let stop = desktop.as_ref().map(|runtime| runtime.stop_requested());
                tokio::select! {
                    () = signal => {},
                    Some(()) = futures::future::OptionFuture::from(stop) => {},
                }
            });
            let stopping = await_gateway_shutdown(shutdown).await;
            // Withdraw local mode before the slower shutdown below, whilst keeping the home
            // claimed until exit: the pid file goes next, and ensure must not report ready an
            // owner that `gateway stop` can no longer find.
            #[cfg(any(unix, windows))]
            if let Some(runtime) = desktop.as_mut() {
                runtime.stop_serving();
            }
            println!("\nShutting down gateway...");
            cron_scheduler.stop().await;
            let _ = stop_idle_browser_sweep.send(());
            for task in &sidecar_tasks {
                task.abort();
            }
            for task in sidecar_tasks {
                let _ = task.await;
            }
            let stopped_adapters = gateway.stop_all().await;
            let stopped_idle_sweep = idle_browser_sweep.await;
            session_browsers.close_all().await;
            let drained_releases = browser_releases.drain().await;
            let _ = tokio::fs::remove_file(&pid_path).await;
            #[cfg(any(unix, windows))]
            drop(desktop);
            stopping?;
            stopped_adapters?;
            stopped_idle_sweep
                .and(drained_releases)
                .map_err(|err| AgentError::Io(format!("Gateway browser cleanup failed: {err}")))?;
            println!("Gateway stopped.");
        }
        #[cfg(windows)]
        Some("status") => windows_gateway_status(&hermes_state_root(&cli))?,
        #[cfg(not(windows))]
        Some("status") => {
            #[cfg(target_os = "macos")]
            if let Some(service_state) = gateway_service_status()? {
                println!("{service_state}");
            }
            let pid_path = gateway_pid_path_for_cli(&cli);
            if !pid_path.exists() {
                println!(
                    "Gateway status: not running (no PID file; start with `reformed gateway start`)"
                );
                return Ok(());
            }
            match read_gateway_pid(&pid_path) {
                Some(pid) if gateway_pid_is_alive(pid) => {
                    println!(
                        "Gateway status: running (PID {}, file {})",
                        pid,
                        pid_path.display()
                    );
                }
                Some(pid) => {
                    cleanup_stale_gateway_metadata(&pid_path);
                    println!(
                        "Gateway status: not running (stale metadata for PID {} in {})",
                        pid,
                        pid_path.display()
                    );
                }
                None => {
                    cleanup_stale_gateway_metadata(&pid_path);
                    println!("Gateway status: invalid PID file at {}", pid_path.display());
                }
            }
        }
        #[cfg(windows)]
        Some("stop") => stop_windows_gateway(&hermes_state_root(&cli)).await?,
        #[cfg(not(windows))]
        Some("stop") => {
            #[cfg(target_os = "macos")]
            if try_stop_gateway_service()? {
                println!("Gateway service stopped.");
                return Ok(());
            }
            let pid_path = gateway_pid_path_for_cli(&cli);
            let still_stopping = || gateway_still_stopping(&hermes_state_root(&cli));
            let Some(pid) = read_gateway_pid(&pid_path) else {
                println!(
                    "{}",
                    still_stopping().unwrap_or_else(|| {
                        "Gateway stop: no PID file (nothing to stop).".to_string()
                    })
                );
                return Ok(());
            };
            if !gateway_pid_owns_home(&hermes_state_root(&cli), pid) {
                cleanup_stale_gateway_metadata(&pid_path);
                println!(
                    "Gateway stop: process {} is not this home's gateway (not running, or its pid was reused); removed the stale PID file {}.",
                    pid,
                    pid_path.display()
                );
                if let Some(stopping) = still_stopping() {
                    println!("{stopping}");
                }
                return Ok(());
            }
            finish_gateway_pid_terminate(pid, &pid_path, gateway_pid_terminate(pid));
        }
        Some(other) => {
            println!(
                "Unknown gateway action: {}. Use 'run', 'start', 'stop', 'restart', 'status', 'install', 'uninstall', 'setup', 'migrate-legacy' or 'migrate --multiplex'.",
                other
            );
        }
    }
    Ok(())
}

fn log_recovered_pending_replies(recovered: usize) {
    if recovered > 0 {
        tracing::info!(recovered, "Sent replies a gateway restart had cut off");
    }
}

#[cfg(not(windows))]
async fn stop_gateway_for_restart(cli: &Cli) {
    let pid_path = gateway_pid_path_for_cli(cli);
    let home = hermes_state_root(cli);
    let signalled = read_gateway_pid(&pid_path).filter(|&pid| gateway_pid_owns_home(&home, pid));
    if let Some(pid) = signalled {
        let _ = gateway_pid_terminate(pid);
        cleanup_stale_gateway_metadata(&pid_path);
        println!("Stopped existing gateway process {}.", pid);
    }
    // The old owner holds the home until it has shut down, and a run without the lock
    // lives until then; give it time to finish. A lock that cannot be used is not waited
    // on for its own sake: the run names the refusal.
    #[cfg(unix)]
    {
        use hermes_desktop_gateway::local::{lock_holder, LockHolder};
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while (matches!(lock_holder(&home), Ok(LockHolder::Held(_)))
            || signalled.is_some_and(gateway_pid_is_alive))
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
}

async fn await_gateway_shutdown<F: std::future::Future<Output = ()>>(
    shutdown: Result<F, AgentError>,
) -> Result<(), AgentError> {
    match shutdown {
        Ok(signal) => {
            signal.await;
            Ok(())
        }
        Err(err) => Err(err),
    }
}

#[cfg(any(not(windows), test))]
fn finish_gateway_pid_terminate(pid: u32, pid_path: &Path, result: std::io::Result<()>) {
    match result {
        Ok(()) => {
            println!("Sent SIGTERM to gateway PID {}.", pid);
            cleanup_stale_gateway_metadata(pid_path);
            println!("Removed {}.", pid_path.display());
        }
        Err(e) => println!("Gateway stop: failed to signal PID {}: {}", pid, e),
    }
}

fn run_sessions_db_auto_maintenance(config: &GatewayConfig) {
    if !config.sessions.auto_prune {
        return;
    }
    let home = config
        .home_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(hermes_home);
    let sp = SessionPersistence::new(&home);
    let result = sp.maybe_auto_prune_and_vacuum(
        config.sessions.retention_days,
        config.sessions.min_interval_hours,
        config.sessions.vacuum_after_prune,
    );
    if let Some(err) = result.error {
        tracing::debug!("sessions db auto-maintenance skipped: {}", err);
    } else if !result.skipped && result.pruned > 0 {
        let suffix = if result.vacuumed { " + vacuum" } else { "" };
        tracing::info!(
            "sessions db auto-maintenance pruned {} session(s){suffix}",
            result.pruned
        );
    }
}

/// One-command always-on runtime UX.
///
/// This intentionally composes the existing gateway service manager instead of
/// creating a parallel daemon path. On platforms without service-install
/// support, it still prints the gateway service/status contract so operators
/// know the fallback command.
async fn run_up(force: bool, dry_run: bool) -> Result<(), AgentError> {
    println!("Reformed Agent up");
    if dry_run {
        install_gateway_service(force, true)?;
        #[cfg(target_os = "macos")]
        if let Some(service_state) = gateway_service_status()? {
            println!("{service_state}");
        } else {
            println!(
                "Gateway service: service install/start is not implemented for this platform."
            );
        }
        #[cfg(not(target_os = "macos"))]
        println!("Gateway service: service install/start is not implemented for this platform.");
        println!(
            "Dry-run: would ensure the gateway service is installed, start it, then print status."
        );
        return Ok(());
    }

    install_gateway_service(force, false)?;
    #[cfg(target_os = "macos")]
    {
        if try_start_gateway_service()? {
            println!("Gateway service started.");
        } else {
            println!(
                "Gateway service start is not available on this platform; use `reformed gateway start` for foreground runtime."
            );
        }
        if let Some(service_state) = gateway_service_status()? {
            println!("{service_state}");
        }
    }
    #[cfg(not(target_os = "macos"))]
    println!(
        "Gateway service start is not available on this platform; use `reformed gateway start` for foreground runtime."
    );
    println!("Use `reformed logs --follow` for runtime logs.");
    Ok(())
}

fn gateway_memory_notifications_enabled(config: &GatewayConfig) -> bool {
    config.display.memory_notifications_enabled()
}

async fn prompt_yes_no(question: &str, default_yes: bool) -> Result<bool, AgentError> {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    let ans = prompt_line(format!("{question} {hint}: ")).await?;
    if ans.trim().is_empty() {
        return Ok(default_yes);
    }
    let v = ans.trim().to_ascii_lowercase();
    Ok(matches!(v.as_str(), "y" | "yes" | "1" | "true" | "on"))
}

fn parse_csv_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn enabled_flag(platform: Option<&PlatformConfig>) -> &'static str {
    if platform.map(|p| p.enabled).unwrap_or(false) {
        "enabled"
    } else {
        "disabled"
    }
}

fn set_extra_string_if_nonempty(platform: &mut PlatformConfig, key: &str, value: &str) {
    let v = value.trim();
    if !v.is_empty() {
        platform
            .extra
            .insert(key.to_string(), serde_json::Value::String(v.to_string()));
    }
}

async fn configure_platform_basic_prompts(
    disk: &mut hermes_config::GatewayConfig,
    key: &str,
) -> Result<(), AgentError> {
    let p = disk.platforms.entry(key.to_string()).or_default();
    p.enabled = true;

    match key {
        "discord" => {
            let token = prompt_line("Discord bot token: ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let app_id = prompt_line("Discord application_id (optional): ").await?;
            set_extra_string_if_nonempty(p, "application_id", &app_id);
            let allowed =
                prompt_line("Discord allowed users (comma-separated, optional): ").await?;
            if !allowed.trim().is_empty() {
                p.allowed_users = parse_csv_list(&allowed);
            }
            let home = prompt_line("Discord home channel (optional): ").await?;
            if !home.trim().is_empty() {
                p.home_channel = Some(home.trim().to_string());
            }
        }
        "slack" => {
            let token = prompt_line("Slack bot token (xoxb-...): ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let app_token = prompt_line("Slack app token (xapp-..., optional): ").await?;
            set_extra_string_if_nonempty(p, "app_token", &app_token);
            let socket_mode = prompt_yes_no("Slack use socket_mode?", true).await?;
            p.extra.insert(
                "socket_mode".to_string(),
                serde_json::Value::Bool(socket_mode),
            );
        }
        "matrix" => {
            let homeserver =
                prompt_line("Matrix homeserver_url (e.g. https://matrix.org): ").await?;
            set_extra_string_if_nonempty(p, "homeserver_url", &homeserver);
            let user_id = prompt_line("Matrix user_id (e.g. @bot:matrix.org): ").await?;
            set_extra_string_if_nonempty(p, "user_id", &user_id);
            let token = prompt_line("Matrix access token: ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let room = prompt_line("Matrix home room_id (optional): ").await?;
            set_extra_string_if_nonempty(p, "room_id", &room);
        }
        "mattermost" => {
            let server_url = prompt_line("Mattermost server_url: ").await?;
            set_extra_string_if_nonempty(p, "server_url", &server_url);
            let token = prompt_line("Mattermost bot token: ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let team_id = prompt_line("Mattermost team_id (optional): ").await?;
            set_extra_string_if_nonempty(p, "team_id", &team_id);
            let home = prompt_line("Mattermost home channel (optional): ").await?;
            if !home.trim().is_empty() {
                p.home_channel = Some(home.trim().to_string());
            }
        }
        "signal" => {
            let account = prompt_line("Signal phone_number/account (e.g. +15551234567): ").await?;
            set_extra_string_if_nonempty(p, "phone_number", &account);
            let api_url = prompt_line("Signal api_url (default http://localhost:8080): ").await?;
            set_extra_string_if_nonempty(p, "api_url", &api_url);
        }
        "whatsapp" => {
            let token = prompt_line("WhatsApp Cloud API token: ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let phone_id = prompt_line("WhatsApp phone_number_id: ").await?;
            set_extra_string_if_nonempty(p, "phone_number_id", &phone_id);
            let verify = prompt_line("WhatsApp verify_token (optional): ").await?;
            set_extra_string_if_nonempty(p, "verify_token", &verify);
            let home = prompt_line("WhatsApp home channel (optional): ").await?;
            if !home.trim().is_empty() {
                p.home_channel = Some(home.trim().to_string());
            }
        }
        "dingtalk" => {
            let client_id = prompt_line("DingTalk client_id/appkey: ").await?;
            set_extra_string_if_nonempty(p, "client_id", &client_id);
            let client_secret = prompt_line("DingTalk client_secret: ").await?;
            set_extra_string_if_nonempty(p, "client_secret", &client_secret);
        }
        "feishu" => {
            let app_id = prompt_line("Feishu/Lark app_id: ").await?;
            set_extra_string_if_nonempty(p, "app_id", &app_id);
            let app_secret = prompt_line("Feishu/Lark app_secret: ").await?;
            set_extra_string_if_nonempty(p, "app_secret", &app_secret);
            let verify = prompt_line("Feishu verification_token (optional): ").await?;
            set_extra_string_if_nonempty(p, "verification_token", &verify);
            let encrypt_key = prompt_line("Feishu encrypt_key (optional): ").await?;
            set_extra_string_if_nonempty(p, "encrypt_key", &encrypt_key);
        }
        "wecom" => {
            let corp_id = prompt_line("WeCom corp_id: ").await?;
            set_extra_string_if_nonempty(p, "corp_id", &corp_id);
            let agent_id = prompt_line("WeCom agent_id: ").await?;
            set_extra_string_if_nonempty(p, "agent_id", &agent_id);
            let secret = prompt_line("WeCom secret: ").await?;
            set_extra_string_if_nonempty(p, "secret", &secret);
        }
        "wecom_callback" => {
            let corp_id = prompt_line("WeCom callback corp_id: ").await?;
            set_extra_string_if_nonempty(p, "corp_id", &corp_id);
            let corp_secret = prompt_line("WeCom callback corp_secret: ").await?;
            set_extra_string_if_nonempty(p, "corp_secret", &corp_secret);
            let agent_id = prompt_line("WeCom callback agent_id: ").await?;
            set_extra_string_if_nonempty(p, "agent_id", &agent_id);
            let token = prompt_line("WeCom callback token: ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let aes = prompt_line("WeCom callback encoding_aes_key: ").await?;
            set_extra_string_if_nonempty(p, "encoding_aes_key", &aes);
            let host = prompt_line("WeCom callback host (default 0.0.0.0): ").await?;
            set_extra_string_if_nonempty(p, "host", &host);
            let port = prompt_line("WeCom callback port (default 8645): ").await?;
            if let Ok(v) = port.trim().parse::<u16>() {
                p.extra
                    .insert("port".to_string(), serde_json::Value::from(v));
            }
            let path = prompt_line("WeCom callback path (default /wecom/callback): ").await?;
            set_extra_string_if_nonempty(p, "path", &path);
        }
        "qqbot" => {
            let app_id = prompt_line("QQBot app_id: ").await?;
            set_extra_string_if_nonempty(p, "app_id", &app_id);
            let secret = prompt_line("QQBot client_secret: ").await?;
            set_extra_string_if_nonempty(p, "client_secret", &secret);
            let markdown = prompt_yes_no("QQBot markdown_support?", true).await?;
            p.extra.insert(
                "markdown_support".to_string(),
                serde_json::Value::Bool(markdown),
            );
        }
        "bluebubbles" => {
            let server_url = prompt_line("BlueBubbles server_url: ").await?;
            set_extra_string_if_nonempty(p, "server_url", &server_url);
            let password = prompt_line("BlueBubbles password: ").await?;
            set_extra_string_if_nonempty(p, "password", &password);
        }
        "email" => {
            let username = prompt_line("Email username/address: ").await?;
            set_extra_string_if_nonempty(p, "username", &username);
            let password = prompt_line("Email password/app password: ").await?;
            set_extra_string_if_nonempty(p, "password", &password);
            let imap_host = prompt_line("Email imap_host: ").await?;
            set_extra_string_if_nonempty(p, "imap_host", &imap_host);
            let smtp_host = prompt_line("Email smtp_host: ").await?;
            set_extra_string_if_nonempty(p, "smtp_host", &smtp_host);
            let imap_port = prompt_line("Email imap_port (default 993): ").await?;
            if let Ok(v) = imap_port.trim().parse::<u16>() {
                p.extra
                    .insert("imap_port".to_string(), serde_json::Value::from(v));
            }
            let smtp_port = prompt_line("Email smtp_port (default 587): ").await?;
            if let Ok(v) = smtp_port.trim().parse::<u16>() {
                p.extra
                    .insert("smtp_port".to_string(), serde_json::Value::from(v));
            }
        }
        "sms" => {
            let sid = prompt_line("Twilio account_sid: ").await?;
            set_extra_string_if_nonempty(p, "account_sid", &sid);
            let auth = prompt_line("Twilio auth_token: ").await?;
            set_extra_string_if_nonempty(p, "auth_token", &auth);
            let from = prompt_line("Twilio from_number (E.164): ").await?;
            set_extra_string_if_nonempty(p, "from_number", &from);
        }
        "homeassistant" => {
            let base_url =
                prompt_line("HomeAssistant base_url (e.g. http://127.0.0.1:8123): ").await?;
            set_extra_string_if_nonempty(p, "base_url", &base_url);
            let token = prompt_line("HomeAssistant long_lived_token: ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let webhook_id = prompt_line("HomeAssistant webhook_id (optional): ").await?;
            set_extra_string_if_nonempty(p, "webhook_id", &webhook_id);
        }
        "ntfy" => {
            let topic = prompt_line("ntfy subscribe topic: ").await?;
            set_extra_string_if_nonempty(p, "topic", &topic);
            let server = prompt_line("ntfy server URL (default https://ntfy.sh): ").await?;
            set_extra_string_if_nonempty(p, "server", &server);
            let publish_topic = prompt_line("ntfy publish topic (optional): ").await?;
            set_extra_string_if_nonempty(p, "publish_topic", &publish_topic);
            let token = prompt_line("ntfy auth token (optional): ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
        }
        "webhook" => {
            let secret = prompt_line("Webhook secret: ").await?;
            set_extra_string_if_nonempty(p, "secret", &secret);
            let port = prompt_line("Webhook port (default 9000): ").await?;
            if let Ok(v) = port.trim().parse::<u16>() {
                p.extra
                    .insert("port".to_string(), serde_json::Value::from(v));
            }
            let path = prompt_line("Webhook path (default /webhook): ").await?;
            set_extra_string_if_nonempty(p, "path", &path);
        }
        "api_server" => {
            let host = prompt_line("API server host (default 127.0.0.1): ").await?;
            set_extra_string_if_nonempty(p, "host", &host);
            let port = prompt_line("API server port (default 8090): ").await?;
            if let Ok(v) = port.trim().parse::<u16>() {
                p.extra
                    .insert("port".to_string(), serde_json::Value::from(v));
            }
            let token =
                prompt_line("API server auth_token (required for non-loopback host): ").await?;
            set_extra_string_if_nonempty(p, "auth_token", &token);
        }
        _ => {}
    }
    Ok(())
}

async fn run_gateway_setup(cli: &Cli) -> Result<(), AgentError> {
    println!("Gateway setup wizard");
    println!("--------------------");
    let cfg_path = hermes_state_root(cli).join("config.yaml");
    let disk =
        load_user_config_file(&cfg_path).map_err(|e| AgentError::Config(e.to_string()))?;
    let platform_catalog: &[(&str, &str)] = &[
        ("weixin", "Weixin"),
        ("qqbot", "QQBot"),
        ("telegram", "Telegram"),
        ("discord", "Discord"),
        ("slack", "Slack"),
        ("matrix", "Matrix"),
        ("mattermost", "Mattermost"),
        ("whatsapp", "WhatsApp"),
        ("signal", "Signal"),
        ("dingtalk", "DingTalk"),
        ("feishu", "Feishu"),
        ("wecom", "WeCom"),
        ("wecom_callback", "WeCom Callback"),
        ("bluebubbles", "BlueBubbles"),
        ("email", "Email"),
        ("sms", "SMS"),
        ("homeassistant", "HomeAssistant"),
        ("ntfy", "ntfy"),
        ("webhook", "Webhook"),
        ("api_server", "API Server"),
    ];
    println!("This wizard configures messaging platforms in config.yaml.");
    println!("Current platform status:");
    for (k, label) in platform_catalog {
        println!("  - {:<13} {}", label, enabled_flag(disk.platforms.get(*k)));
    }
    println!();
    println!("Use SPACE to toggle platforms and ENTER to confirm.");
    let mut pre_selected: HashSet<usize> = HashSet::new();
    for (idx, (key, _)) in platform_catalog.iter().enumerate() {
        if disk
            .platforms
            .get(*key)
            .map(|cfg| cfg.enabled)
            .unwrap_or(false)
        {
            pre_selected.insert(idx);
        }
    }
    let selection_items: Vec<String> = platform_catalog
        .iter()
        .map(|(key, label)| format!("{:<13} {}", label, enabled_flag(disk.platforms.get(*key))))
        .collect();
    let selected_result = hermes_cli::curses_checklist(
        "Select platforms to configure",
        &selection_items,
        &pre_selected,
        Some(&|selected| {
            if selected.is_empty() {
                "none selected".to_string()
            } else {
                format!("{} selected", selected.len())
            }
        }),
    );
    if !selected_result.confirmed {
        println!("Gateway setup cancelled.");
        return Ok(());
    }
    let mut selected: Vec<String> = selected_result
        .selected
        .iter()
        .copied()
        .filter_map(|idx| platform_catalog.get(idx).map(|(key, _)| key.to_string()))
        .collect();
    selected.sort();
    selected.dedup();
    if selected.is_empty() {
        println!("No valid platforms selected.");
        return Ok(());
    }

    // Login writes its own settings. Finish those writes before taking the
    // snapshot so a later login cannot discard earlier platform edits.
    for key in &selected {
        if matches!(key.as_str(), "weixin" | "telegram") {
            run_auth(
                cli.clone(),
                Some("login".to_string()),
                Some(key.clone()),
                None,
                None,
                None,
                None,
                key == "weixin",
            )
            .await?;
        }
    }
    let (mut disk, edit) = hermes_config::UserConfigEdit::open(&cfg_path)
        .map_err(|e| AgentError::Config(e.to_string()))?;
    for key in selected {
        println!();
        println!("Configuring {}...", key);
        match key.as_str() {
            "weixin" => {
                let wx = disk
                    .platforms
                    .entry("weixin".to_string())
                    .or_insert_with(PlatformConfig::default);
                wx.enabled = true;
                println!("Direct message policy: 1)pairing 2)open 3)allowlist 4)disabled");
                let dm_choice = prompt_line("Choose [1-4] (default 1): ").await?;
                match dm_choice.trim() {
                    "2" => {
                        wx.extra
                            .insert("dm_policy".to_string(), serde_json::json!("open"));
                        wx.extra
                            .insert("allow_from".to_string(), serde_json::json!([]));
                    }
                    "3" => {
                        let ids = parse_csv_list(
                            &prompt_line("Allowed Weixin user IDs (comma-separated): ").await?,
                        );
                        wx.extra
                            .insert("dm_policy".to_string(), serde_json::json!("allowlist"));
                        wx.extra.insert(
                            "allow_from".to_string(),
                            serde_json::Value::Array(
                                ids.into_iter().map(serde_json::Value::String).collect(),
                            ),
                        );
                    }
                    "4" => {
                        wx.extra
                            .insert("dm_policy".to_string(), serde_json::json!("disabled"));
                        wx.extra
                            .insert("allow_from".to_string(), serde_json::json!([]));
                    }
                    _ => {
                        wx.extra
                            .insert("dm_policy".to_string(), serde_json::json!("pairing"));
                        wx.extra
                            .insert("allow_from".to_string(), serde_json::json!([]));
                    }
                }
                println!("Group policy: 1)disabled 2)open 3)allowlist");
                let group_choice = prompt_line("Choose [1-3] (default 1): ").await?;
                match group_choice.trim() {
                    "2" => {
                        wx.extra
                            .insert("group_policy".to_string(), serde_json::json!("open"));
                        wx.extra
                            .insert("group_allow_from".to_string(), serde_json::json!([]));
                    }
                    "3" => {
                        let ids = parse_csv_list(
                            &prompt_line("Allowed Weixin group IDs (comma-separated): ").await?,
                        );
                        wx.extra
                            .insert("group_policy".to_string(), serde_json::json!("allowlist"));
                        wx.extra.insert(
                            "group_allow_from".to_string(),
                            serde_json::Value::Array(
                                ids.into_iter().map(serde_json::Value::String).collect(),
                            ),
                        );
                    }
                    _ => {
                        wx.extra
                            .insert("group_policy".to_string(), serde_json::json!("disabled"));
                        wx.extra
                            .insert("group_allow_from".to_string(), serde_json::json!([]));
                    }
                }
                let home = prompt_line("Weixin home channel (optional): ").await?;
                if !home.trim().is_empty() {
                    wx.home_channel = Some(home.trim().to_string());
                }
            }
            "telegram" => {
                let tg = disk
                    .platforms
                    .entry("telegram".to_string())
                    .or_insert_with(PlatformConfig::default);
                tg.enabled = true;
                let polling = prompt_yes_no("Telegram use polling mode?", true).await?;
                tg.extra
                    .insert("polling".to_string(), serde_json::Value::Bool(polling));
                if !polling {
                    let webhook_url = prompt_line("Telegram webhook URL: ").await?;
                    if !webhook_url.trim().is_empty() {
                        tg.webhook_url = Some(webhook_url.trim().to_string());
                    }
                }
                let home = prompt_line("Telegram home channel (optional): ").await?;
                if !home.trim().is_empty() {
                    tg.home_channel = Some(home.trim().to_string());
                }
            }
            other => configure_platform_basic_prompts(&mut disk, other).await?,
        }
    }

    validate_config(&disk).map_err(|e| AgentError::Config(e.to_string()))?;
    edit.save(&disk).map_err(|e| AgentError::Config(e.to_string()))?;

    println!();
    println!("Gateway setup complete.");
    println!("Config saved: {}", cfg_path.display());
    println!("Next step: `reformed gateway start`");
    Ok(())
}

async fn maybe_respond_pending_clarify(
    clarify: &ClarifyDispatcher,
    messages: &[hermes_core::Message],
) -> Option<String> {
    let pending = clarify.take_next().await?;
    let answer = messages
        .iter()
        .rev()
        .find_map(|m| {
            (m.role == MessageRole::User)
                .then(|| m.content.clone())
                .flatten()
        })
        .unwrap_or_default();
    let _ = pending.respond(answer);
    Some("Clarification received. Continuing task execution...".to_string())
}

fn build_gateway_agent_callbacks(
    config: &GatewayConfig,
    gateway: &Arc<Gateway>,
    ctx: &GatewayRuntimeContext,
) -> AgentCallbacks {
    let background_review_callback = gateway_memory_notifications_enabled(config)
        .then_some(gateway.post_delivery_notify_callback(ctx));
    let gateway_for_status = gateway.clone();
    let gateway_for_status_hook = gateway.clone();
    let platform_for_status = ctx.platform.clone();
    let chat_for_status = ctx.chat_id.clone();
    let platform_for_status_hook = ctx.platform.clone();
    let user_for_status_hook = ctx.user_id.clone();
    let session_for_status_hook = ctx.session_key.clone();
    let status_cb = Arc::new(move |event_type: &str, message: &str| {
        if message.trim().is_empty() {
            return;
        }
        let gw = gateway_for_status.clone();
        let platform = platform_for_status.clone();
        let chat_id = chat_for_status.clone();
        let status_key = event_type.to_string();
        let msg = message.to_string();
        tokio::spawn(async move {
            let _ = gw
                .send_or_update_status(&platform, &chat_id, &status_key, &msg, None)
                .await;
        });
        let gw_hook = gateway_for_status_hook.clone();
        let platform = platform_for_status_hook.clone();
        let user_id = user_for_status_hook.clone();
        let session_id = session_for_status_hook.clone();
        let event_type = event_type.to_string();
        let message = message.to_string();
        tokio::spawn(async move {
            gw_hook
                .emit_hook_event(
                    "agent:status",
                    serde_json::json!({
                        "platform": platform,
                        "user_id": user_id,
                        "session_id": session_id,
                        "event_type": event_type,
                        "message": message
                    }),
                )
                .await;
        });
    });
    let tool_events = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let tool_events_for_start = tool_events.clone();
    let tool_progress_mode =
        resolve_gateway_tool_progress_mode(config, &ctx.platform, ctx.tool_progress.as_deref());
    let friendly_tool_labels = config.display.friendly_tool_labels_enabled();
    let tool_progress_seen = Arc::new(Mutex::new(HashSet::<String>::new()));
    let gateway_for_tool_progress = gateway.clone();
    let platform_for_tool_progress = ctx.platform.clone();
    let chat_for_tool_progress = ctx.chat_id.clone();
    let on_tool_start: ToolStartCallback = Box::new(move |name: &str, args: &serde_json::Value| {
        let preview =
            build_tool_label_from_value(name, args, 60, friendly_tool_labels).unwrap_or_default();
        let mut event = serde_json::json!({
            "phase": "start",
            "name": name,
            "emoji": tool_emoji(name)
        });
        if !preview.is_empty() {
            event["preview"] = serde_json::json!(preview);
        }
        if let Ok(mut guard) = tool_events_for_start.lock() {
            guard.push(event);
        }
        if let Some(message) =
            should_emit_gateway_tool_progress(&tool_progress_mode, name, &tool_progress_seen)
                .then(|| {
                    build_gateway_tool_progress_message_with_labels(
                        &platform_for_tool_progress,
                        name,
                        args,
                        &tool_progress_mode,
                        60,
                        friendly_tool_labels,
                    )
                })
                .flatten()
        {
            let gw = gateway_for_tool_progress.clone();
            let platform = platform_for_tool_progress.clone();
            let chat_id = chat_for_tool_progress.clone();
            let parse_mode = gateway_tool_progress_parse_mode(&platform, &message);
            tokio::spawn(async move {
                let _ = gw
                    .send_non_conversational_message(&platform, &chat_id, &message, parse_mode)
                    .await;
            });
        }
    });
    let tool_events_for_complete = tool_events.clone();
    let on_tool_complete: ToolCompleteCallback = Box::new(move |name: &str, result: &str| {
        if let Ok(mut guard) = tool_events_for_complete.lock() {
            guard.push(serde_json::json!({
                "phase": "complete",
                "name": name,
                "emoji": tool_emoji(name),
                "result": truncate_hook_tool_result(result)
            }));
        }
    });
    let tool_events_for_step = tool_events;
    let gateway_for_step_hook = gateway.clone();
    let platform_for_step_hook = ctx.platform.clone();
    let user_for_step_hook = ctx.user_id.clone();
    let session_for_step_hook = ctx.session_key.clone();
    let on_step_complete: Box<dyn Fn(u32) + Send + Sync> = Box::new(move |iteration: u32| {
        let tools = tool_events_for_step
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        let tool_names: Vec<String> = tools
            .iter()
            .filter_map(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_string))
            .collect();
        let gw_hook = gateway_for_step_hook.clone();
        let platform = platform_for_step_hook.clone();
        let user_id = user_for_step_hook.clone();
        let session_id = session_for_step_hook.clone();
        tokio::spawn(async move {
            gw_hook
                .emit_hook_event(
                    "agent:step",
                    serde_json::json!({
                        "platform": platform,
                        "user_id": user_id,
                        "session_id": session_id,
                        "iteration": iteration,
                        "tool_names": tool_names,
                        "tools": tools
                    }),
                )
                .await;
        });
    });
    AgentCallbacks {
        background_review_callback,
        status_callback: Some(status_cb),
        on_tool_start: Some(on_tool_start),
        on_tool_complete: Some(on_tool_complete),
        on_step_complete: Some(on_step_complete),
        ..Default::default()
    }
}

async fn prepare_gateway_agent_turn(
    config: &GatewayConfig,
    runtime_tools: &Arc<ToolRegistry>,
    terminal_backend: &Arc<dyn hermes_core::TerminalBackend>,
    gateway: &Arc<Gateway>,
    ctx: &GatewayRuntimeContext,
    streaming: bool,
) -> (Vec<hermes_core::ToolSchema>, AgentLoop, String) {
    let tool_schemas = resolve_platform_tool_schemas(config, &ctx.platform, runtime_tools);
    let agent_tools = Arc::new(bridge_offered_tools_with(
        runtime_tools,
        &tool_schemas,
        gateway_turn_tool_overrides(terminal_backend, gateway, ctx),
    ));
    let effective_model =
        resolve_model_for_gateway(config.model.as_deref().unwrap_or("gpt-5.5"), ctx);
    let tool_defs = tool_definition_summary(&tool_schemas);
    gateway
        .emit_hook_event(
            "agent:tool_definitions",
            serde_json::json!({
                "platform": ctx.platform,
                "chat_id": ctx.chat_id,
                "user_id": ctx.user_id,
                "session_id": ctx.session_key,
                "streaming": streaming,
                "tools": tool_defs
            }),
        )
        .await;
    let callbacks = build_gateway_agent_callbacks(config, gateway, ctx);
    let agent = build_agent_for_gateway_context(config, ctx, agent_tools).with_callbacks(callbacks);
    if let Some(registration) = ctx.busy_control.clone() {
        let _ = registration
            .attach(Arc::new(GatewayAgentBusyControl::new(
                agent.interrupt.clone(),
            )))
            .await;
    }
    (tool_schemas, agent, effective_model)
}

fn handle_gateway_stream_chunk(
    chunk: StreamChunk,
    ui_state: &Mutex<(bool, bool)>,
    emit: &dyn Fn(String),
) {
    let Some(delta) = chunk.delta else {
        return;
    };
    if let Some(control) = delta
        .extra
        .as_ref()
        .and_then(|e| e.get("control"))
        .and_then(|v| v.as_str())
    {
        if control == "mute_post_response" {
            let enabled = delta
                .extra
                .as_ref()
                .and_then(|e| e.get("enabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if let Ok(mut st) = ui_state.lock() {
                st.0 = enabled;
            }
        } else if control == "stream_break" {
            if let Ok(mut st) = ui_state.lock() {
                st.1 = true;
            }
        }
    }
    if let Some(text) = delta.content {
        if let Ok(mut st) = ui_state.lock() {
            if st.0 {
                return;
            }
            if st.1 {
                emit("\n\n".to_string());
                st.1 = false;
            }
        }
        emit(text);
    }
}

fn gateway_turn_err(e: impl std::fmt::Display) -> hermes_gateway::GatewayError {
    hermes_gateway::GatewayError::Platform(e.to_string())
}

fn build_gateway_message_handlers(
    config: Arc<GatewayConfig>,
    tool_registry: Arc<ToolRegistry>,
    terminal_backend: Arc<dyn hermes_core::TerminalBackend>,
    gateway: Arc<Gateway>,
    clarify_dispatcher: ClarifyDispatcher,
) -> (
    hermes_gateway::gateway::MessageHandlerWithContext,
    hermes_gateway::gateway::StreamingMessageHandlerWithContext,
) {
    let tool_registry_for_msg = tool_registry.clone();
    let tool_registry_for_stream = tool_registry;
    let terminal_for_msg = terminal_backend.clone();
    let terminal_for_stream = terminal_backend;
    let clarify_for_msg = clarify_dispatcher.clone();
    let clarify_for_stream = clarify_dispatcher;
    let config_arc = config.clone();
    let config_arc_stream = config;
    let gateway_for_review = gateway.clone();
    let gateway_for_review_stream = gateway;
    let msg_handler: hermes_gateway::gateway::MessageHandlerWithContext =
        Arc::new(move |messages, ctx| {
            let config = config_arc.clone();
            let runtime_tools = tool_registry_for_msg.clone();
            let terminal_backend = terminal_for_msg.clone();
            let gateway_for_review = gateway_for_review.clone();
            let clarify = clarify_for_msg.clone();
            Box::pin(async move {
                if let Some(reply) = maybe_respond_pending_clarify(&clarify, &messages).await {
                    return Ok(reply);
                }
                let (tool_schemas, agent, effective_model) = prepare_gateway_agent_turn(
                    config.as_ref(),
                    &runtime_tools,
                    &terminal_backend,
                    &gateway_for_review,
                    &ctx,
                    false,
                )
                .await;
                let result = agent
                    .run(messages, Some(tool_schemas))
                    .await
                    .map_err(gateway_turn_err)?;
                ctx.add_session_spent_usd(result.session_cost_usd);
                persist_gateway_result(
                    ctx.home.as_deref().or(config.home_dir.as_deref()),
                    &ctx.session_key,
                    &result,
                    &effective_model,
                    &ctx.platform,
                );
                Ok(extract_last_assistant_reply(&result.messages))
            })
        });
    let stream_handler: hermes_gateway::gateway::StreamingMessageHandlerWithContext =
        Arc::new(move |messages, ctx, on_chunk| {
            let config = config_arc_stream.clone();
            let runtime_tools = tool_registry_for_stream.clone();
            let terminal_backend = terminal_for_stream.clone();
            let gateway_for_review = gateway_for_review_stream.clone();
            let clarify = clarify_for_stream.clone();
            Box::pin(async move {
                if let Some(reply) = maybe_respond_pending_clarify(&clarify, &messages).await {
                    return Ok(reply);
                }
                let (tool_schemas, agent, effective_model) = prepare_gateway_agent_turn(
                    config.as_ref(),
                    &runtime_tools,
                    &terminal_backend,
                    &gateway_for_review,
                    &ctx,
                    true,
                )
                .await;
                let emit = on_chunk.clone();
                let ui_state = Arc::new(Mutex::new((false, false))); // (muted, needs_break)
                let ui_state_cb = ui_state.clone();
                let stream_cb: Box<dyn Fn(StreamChunk) + Send + Sync> =
                    Box::new(move |chunk: StreamChunk| {
                        handle_gateway_stream_chunk(chunk, &ui_state_cb, &*emit);
                    });

                let result = agent
                    .run_stream(messages, Some(tool_schemas), Some(stream_cb))
                    .await
                    .map_err(gateway_turn_err)?;
                ctx.add_session_spent_usd(result.session_cost_usd);
                persist_gateway_result(
                    ctx.home.as_deref().or(config.home_dir.as_deref()),
                    &ctx.session_key,
                    &result,
                    &effective_model,
                    &ctx.platform,
                );
                Ok(extract_last_assistant_reply(&result.messages))
            })
        });
    (msg_handler, stream_handler)
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "gateway_command_coverage_gen.rs"]
mod coverage_gen_main_gateway_command;

#[cfg(test)]
mod gateway_command_cov_tests {
    use super::*;

    fn cli_with_dir(dir: &Path) -> Cli {
        let mut cli = <Cli as clap::Parser>::try_parse_from(["reformed"]).unwrap();
        cli.config_dir = Some(dir.to_str().unwrap().to_string());
        cli
    }

    #[tokio::test]
    async fn gateway_actions_clarify_callbacks_stream_chunks_and_up() {
        let tmp = tempfile::tempdir().unwrap();
        #[cfg(not(target_os = "macos"))]
        {
            for action in ["install", "uninstall", "migrate-legacy"] {
                run_gateway(
                    cli_with_dir(tmp.path()),
                    Some(action.to_string()),
                    None,
                    false,
                    false,
                    false,
                    None,
                    false,
                    true,
                    false,
                    false,
                )
                .await
                .unwrap();
            }
            run_up(false, true).await.unwrap();
            run_up(false, false).await.unwrap();
        }

        // Enabled platform with missing secret fails adapter registration
        std::fs::write(
            tmp.path().join("config.yaml"),
            "platforms:\n  webhook:\n    enabled: true\n",
        )
        .unwrap();
        let pid_path = gateway_pid_path_for_cli(&cli_with_dir(tmp.path()));
        if let Some(parent) = pid_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&pid_path, "2147483647\n").unwrap();
        assert!(run_gateway(
            cli_with_dir(tmp.path()),
            Some("run".to_string()),
            None,
            false,
            false,
            false,
            None,
            false,
            false,
            false,
            false,
        )
        .await
        .is_err());

        // Clarify helper
        let clarify = ClarifyDispatcher::new();
        let backend = hermes_gateway::tool_backends::ChannelClarifyBackend::new(clarify.clone());
        let ask = tokio::spawn(async move {
            use hermes_tools::ClarifyBackend;
            backend.ask("question?", None).await
        });
        while clarify.pending().await == 0 {
            tokio::task::yield_now().await;
        }
        let reply =
            maybe_respond_pending_clarify(&clarify, &[hermes_core::Message::user("answer-1")])
                .await;
        assert!(reply.unwrap().contains("Clarification received"));
        assert!(ask
            .await
            .unwrap()
            .unwrap()
            .contains("\"answer\":\"answer-1\""));

        // Callbacks helper (empty status message returns early)
        let sessions = Arc::new(SessionManager::new(Default::default()));
        let dm = DmManager::new(
            HashSet::new(),
            HashSet::new(),
            UnauthorizedDmBehavior::Ignore,
        );
        let gw = Arc::new(Gateway::new(sessions, dm, RuntimeGatewayConfig::default()));
        let ctx = GatewayRuntimeContext {
            platform: "telegram".into(),
            chat_id: "c1".into(),
            user_id: "u1".into(),
            session_key: "s1".into(),
            ..Default::default()
        };
        let cbs = build_gateway_agent_callbacks(&GatewayConfig::default(), &gw, &ctx);
        (cbs.status_callback.unwrap())("info", "   ");
        (cbs.on_tool_start.unwrap())("read_file", &serde_json::json!({"path": "a.txt"}));
        let mut ctx_off = ctx.clone();
        ctx_off.tool_progress = Some("off".into());
        let cbs_off = build_gateway_agent_callbacks(&GatewayConfig::default(), &gw, &ctx_off);
        (cbs_off.on_tool_start.unwrap())("read_file", &serde_json::json!({"path": "a.txt"}));

        let tools = Arc::new(ToolRegistry::new());
        let term = build_terminal_backend(&GatewayConfig::default());
        let _ =
            prepare_gateway_agent_turn(&GatewayConfig::default(), &tools, &term, &gw, &ctx, false)
                .await;
        assert!(gateway_turn_err("boom").to_string().contains("boom"));

        let clarify_h = ClarifyDispatcher::new();
        let (msg_handler, stream_handler) = build_gateway_message_handlers(
            Arc::new(GatewayConfig::default()),
            tools,
            term,
            gw.clone(),
            clarify_h.clone(),
        );
        let noop: Arc<dyn Fn(String) + Send + Sync> = Arc::new(|_| {});
        noop(String::new());
        for is_stream in [false, true] {
            let backend =
                hermes_gateway::tool_backends::ChannelClarifyBackend::new(clarify_h.clone());
            let ask = tokio::spawn(async move {
                use hermes_tools::ClarifyBackend;
                backend.ask("q?", None).await
            });
            while clarify_h.pending().await == 0 {
                tokio::task::yield_now().await;
            }
            let reply = if is_stream {
                stream_handler(
                    vec![hermes_core::Message::user("ans")],
                    ctx.clone(),
                    noop.clone(),
                )
                .await
                .unwrap()
            } else {
                msg_handler(vec![hermes_core::Message::user("ans")], ctx.clone())
                    .await
                    .unwrap()
            };
            assert!(reply.contains("Clarification received"));
            let _ = ask.await.unwrap().unwrap();
        }

        // Stream chunk helper (mute_post_response + stream_break)
        let ui_state = Mutex::new((false, false));
        let emitted = std::sync::Mutex::new(Vec::<String>::new());
        let emit = |s: String| emitted.lock().unwrap().push(s);
        handle_gateway_stream_chunk(
            StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: Some("suppressed".into()),
                    tool_calls: None,
                    extra: Some(
                        serde_json::json!({"control": "mute_post_response", "enabled": true}),
                    ),
                }),
                finish_reason: None,
                usage: None,
            },
            &ui_state,
            &emit,
        );
        handle_gateway_stream_chunk(
            StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: None,
                    tool_calls: None,
                    extra: Some(
                        serde_json::json!({"control": "mute_post_response", "enabled": false}),
                    ),
                }),
                finish_reason: None,
                usage: None,
            },
            &ui_state,
            &emit,
        );
        handle_gateway_stream_chunk(
            StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: Some("after-break".into()),
                    tool_calls: None,
                    extra: Some(serde_json::json!({"control": "stream_break"})),
                }),
                finish_reason: None,
                usage: None,
            },
            &ui_state,
            &emit,
        );
        handle_gateway_stream_chunk(
            StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: Some("plain".into()),
                    tool_calls: None,
                    extra: Some(serde_json::json!({"control": "noop"})),
                }),
                finish_reason: None,
                usage: None,
            },
            &ui_state,
            &emit,
        );
        assert_eq!(
            *emitted.lock().unwrap(),
            vec!["\n\n", "after-break", "plain"]
        );

        let poisoned = Mutex::new((false, false));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = poisoned.lock().unwrap();
            panic!("poison");
        }));
        handle_gateway_stream_chunk(
            StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: Some("poisoned-ok".into()),
                    tool_calls: None,
                    extra: None,
                }),
                finish_reason: None,
                usage: None,
            },
            &poisoned,
            &emit,
        );
        assert_eq!(
            emitted.lock().unwrap().last().map(String::as_str),
            Some("poisoned-ok")
        );
    }

    #[test]
    fn sessions_auto_maintenance_prunes_with_and_without_vacuum() {
        for vacuum in [false, true] {
            let db_dir = tempfile::tempdir().unwrap();
            let store = SessionPersistence::new(db_dir.path());
            store
                .persist_session(
                    "expired-gw",
                    &[hermes_core::Message::user("old")],
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
            let conn = rusqlite::Connection::open(store.db_path()).unwrap();
            conn.execute(
                "UPDATE sessions SET updated_at = 1 WHERE id = 'expired-gw'",
                [],
            )
            .unwrap();
            drop(conn);
            let mut cfg = GatewayConfig {
                home_dir: Some(db_dir.path().display().to_string()),
                ..Default::default()
            };
            cfg.sessions.auto_prune = true;
            cfg.sessions.retention_days = 1;
            cfg.sessions.min_interval_hours = 0;
            cfg.sessions.vacuum_after_prune = vacuum;
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_writer(std::io::sink)
                .finish();
            tracing::subscriber::with_default(subscriber, || {
                run_sessions_db_auto_maintenance(&cfg);
            });
            let verify = rusqlite::Connection::open(store.db_path()).unwrap();
            let remaining: i64 = verify
                .query_row(
                    "SELECT COUNT(*) FROM sessions WHERE id = 'expired-gw'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(remaining, 0);
        }
    }

    #[tokio::test]
    async fn gateway_command_recovery_and_shutdown_helpers_cover_error_paths() {
        log_recovered_pending_replies(0);
        log_recovered_pending_replies(2);

        let err = await_gateway_shutdown::<std::future::Ready<()>>(Err(AgentError::Io(
            "signal install failed".into(),
        )))
        .await
        .unwrap_err();
        assert!(
            matches!(&err, AgentError::Io(msg) if msg == "signal install failed"),
            "{err:?}"
        );

        let dir = tempfile::tempdir().unwrap();
        let pid_path = dir.path().join("gateway.pid");
        std::fs::write(&pid_path, "12345").unwrap();
        finish_gateway_pid_terminate(12345, &pid_path, Err(std::io::Error::other("EPERM")));
        assert!(pid_path.exists());

        #[cfg(any(unix, windows))]
        {
            handle_desktop_runtime_serve_result::<&str>(Ok(()), &pid_path)
                .await
                .unwrap();
            let err = handle_desktop_runtime_serve_result(Err("socket bind failed"), &pid_path)
                .await
                .unwrap_err();
            assert!(
                matches!(&err, AgentError::Config(msg) if msg == "Desktop local runtime: socket bind failed"),
                "{err:?}"
            );
            assert!(!pid_path.exists());
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn ensure_starts_no_gateway_when_its_streams_stay_attached() {
        let (line, code) = ensure_verdict_after(
            Err(std::io::Error::other("stream busy")),
            std::time::Duration::ZERO,
        );
        assert_eq!(code, 7);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            serde_json::json!({
                "client_code_sha": null, "detail": "stream busy", "endpoint": null,
                "reason_code": "runtime_start_failed", "state": "inaccessible"
            })
        );
    }

    #[cfg(windows)]
    #[test]
    fn absent_streams_are_skipped_and_an_unusable_one_is_reported() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;

        let absent = std::ptr::null_mut();
        stop_inheriting([absent, INVALID_HANDLE_VALUE, absent]).unwrap();
        let file = tempfile::tempfile().unwrap();
        stop_inheriting([file.as_raw_handle(), absent, absent]).unwrap();
        // The low 2 bits of a handle are tags, so this value names no object.
        let unusable = std::ptr::without_provenance_mut(1);
        assert!(stop_inheriting([absent, absent, unusable]).is_err());
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn windows_local_mode_off_only_where_no_control_pipe_can_exist() {
        // A share is refused from its path alone, before any access.
        let share = Path::new(r"\\localhost\share\agent");
        assert!(claim_desktop_runtime(share).unwrap().is_none());
        windows_gateway_status(share).unwrap();
        stop_windows_gateway(share).await.unwrap();
        // A held pipe name refuses a second run, whoever holds it.
        let dir = tempfile::tempdir().unwrap();
        windows_gateway_status(dir.path()).unwrap();
        let _held = claim_desktop_runtime(dir.path()).unwrap().expect("held");
        let err = claim_desktop_runtime(dir.path()).err().expect("refused");
        assert!(
            matches!(&err, AgentError::Config(msg) if msg.starts_with("Desktop local runtime: ")),
            "{err:?}"
        );
        // A home that is not a directory is an error, not a quiet fallback.
        let file = dir.path().join("not-a-profile");
        std::fs::write(&file, b"untouched").unwrap();
        assert!(claim_desktop_runtime(&file).is_err());
    }

}
