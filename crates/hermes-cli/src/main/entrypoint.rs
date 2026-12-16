/// Stack size for the thread that runs the async runtime's main future.
///
/// Windows gives the main thread 1 MiB of stack; Linux and macOS give it 8 MiB.
/// A debug build of this binary needs more than 1 MiB for ordinary commands, so
/// every platform runs the runtime on a thread with the Linux and macOS size.
const MAIN_RUNTIME_STACK_BYTES: usize = 8 * 1024 * 1024;

/// Fast-path version output for bare `--version` / `-V` invocations so they
/// return immediately without spawning the 8 MiB runtime thread, building the
/// Clap command tree, or starting the multi-threaded Tokio runtime.
fn fast_version_output(args: &[std::ffi::OsString]) -> Option<String> {
    if args.len() == 2 && matches!(args[1].to_str(), Some("--version" | "-V")) {
        return Some(format!("Reformed Agent {}\n", env!("CARGO_PKG_VERSION")));
    }
    None
}

fn main() -> ExitCode {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if let Some(version) = fast_version_output(&raw_args) {
        print!("{version}");
        return ExitCode::SUCCESS;
    }
    let runtime_thread = std::thread::Builder::new()
        .name("hermes-main".to_string())
        .stack_size(MAIN_RUNTIME_STACK_BYTES)
        .spawn(move || {
            let cli = Cli::parse_from(raw_args);
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("Failed building the Runtime")
                .block_on(run_main_with_cli(cli))
        })
        .expect("failed to spawn the main runtime thread");
    join_main(runtime_thread)
}

/// A panic on the runtime thread ends the process as one on the main thread would.
fn join_main(runtime_thread: std::thread::JoinHandle<ExitCode>) -> ExitCode {
    match runtime_thread.join() {
        Ok(code) => code,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

async fn run_main_with_cli(mut cli: Cli) -> ExitCode {
    let effective_command = cli.effective_command();
    if matches!(&effective_command, CliCommand::Gateway(args) if args.multiplex && args.action.as_deref() != Some("migrate"))
    {
        eprintln!("Error: --multiplex is only valid with 'gateway migrate'.");
        return ExitCode::FAILURE;
    }
    let runs_before_oneshot = runs_before_oneshot(&effective_command)
        || matches!(effective_command, CliCommand::Storage(_));
    if (cli.oneshot.is_none() || runs_before_oneshot)
        && !matches!(
            &effective_command,
            CliCommand::Chat(args) if args.query.is_some() || args.query_file.is_some()
        )
    {
        refuse_run_limits(
            cli.run_limits,
            "apply only to query runs (`-z`, `chat --query` or `chat --query-file`)",
        );
    }
    if cli.oneshot.is_some() && matches!(effective_command, CliCommand::Resume(_)) {
        eprintln!(
            "Error: `resume` cannot be combined with -z/--oneshot, which starts a fresh session \
             without the saved history. Run `reformed resume <id>` in a terminal instead."
        );
        std::process::exit(1);
    }
    if cli.oneshot.is_some() && matches!(effective_command, CliCommand::Policy(_)) {
        eprintln!("Error: `policy` cannot be combined with -z/--oneshot.");
        std::process::exit(1);
    }
    let is_pre_home = matches!(
        effective_command,
        CliCommand::Policy(_) | CliCommand::Audit(_) | CliCommand::ImportHermesSessions(_)
    );
    // Before --profile, which names a folder under the home this selects, and
    // before anything writes to it. --config-dir names the home itself.
    if !is_pre_home {
        if cli.config_dir.is_none() {
            match hermes_config::select_home_at_start() {
                Ok(notice) => notice.into_iter().for_each(|notice| eprintln!("{notice}")),
                Err(refusal) => {
                    eprintln!("{refusal}");
                    std::process::exit(1);
                }
            }
        }
        if let Some(name) = cli.profile.as_deref() {
            if cli.config_dir.is_some() {
                eprintln!(
                    "Error: --profile and --config-dir each choose the home; give one of them."
                );
                std::process::exit(1);
            }
            match hermes_cli::profiles::profile_home(name) {
                Ok(home) => std::env::set_var("HERMES_HOME", home),
                Err(error) => {
                    eprintln!("Error: {error}");
                    std::process::exit(1);
                }
            }
        }
        if let Some(config_dir) = cli.config_dir.as_deref() {
            std::env::set_var("HERMES_HOME", config_dir);
        }
        hermes_config::normalize_hermes_home_env();
        // The flag's later readers get the folder the environment now names, so a
        // quoted `~/x` is one folder for the configuration and for the state.
        if let (Some(config_dir), Ok(home)) =
            (cli.config_dir.as_mut(), std::env::var("HERMES_HOME"))
        {
            *config_dir = home;
        }
    }

    let global_model_override = cli.model.clone();
    let global_provider_override = cli.provider.clone();
    let global_allow_tools_override = cli.allow_tools;

    if !runs_before_oneshot {
        let starts_session = cli.oneshot.is_some()
            || matches!(
                &effective_command,
                CliCommand::Hermes
                    | CliCommand::Chat(_)
                    | CliCommand::Resume(_)
                    | CliCommand::Up(_)
                    | CliCommand::Dashboard(_)
                    | CliCommand::Serve(_)
                    | CliCommand::DesktopGateway(_)
            )
            || matches!(&effective_command, CliCommand::Mcp(args) if args.action.as_deref() == Some("serve"))
            || matches!(&effective_command, CliCommand::Acp(args) if matches!(
                acp_action_from_flags(args.action.clone(), args.check, args.setup, args.setup_browser, args.version).as_deref(), Some("start" | "restart")))
            || matches!(&effective_command, CliCommand::Gateway(args) if matches!(args.action.as_deref(), None | Some("run" | "start" | "restart" | "ensure" | "install")));
        if starts_session && hermes_config::paths::needs_profile_choice() {
            eprintln!("{}", hermes_config::paths::profile_choice_message());
            std::process::exit(2);
        }
        if cli.ignore_user_config {
            std::env::set_var("HERMES_IGNORE_USER_CONFIG", "1");
        }
        if cli.ignore_rules {
            std::env::set_var("HERMES_IGNORE_RULES", "1");
            std::env::set_var("HERMES_AGENT_SKIP_CONTEXT_FILES", "1");
        }
        let run_limits = cli.run_limits;
        run_limits.install();
        let oneshot_auth_model_hint = global_model_override.clone().or_else(|| {
            load_config(cli.config_dir.as_deref())
                .ok()
                .and_then(|config| config.model)
        });

        // Initialize tracing
        init_tracing(
            cli.verbose,
            matches!(
                effective_command,
                CliCommand::Hermes | CliCommand::Resume(_)
            ),
        );
        if let Err(err) = hydrate_provider_env_from_vault_for_cli(&cli).await {
            tracing::warn!("Secret-vault hydration skipped: {}", err);
        }
        if let Ok(cfg) = load_config(cli.config_dir.as_deref()) {
            let applied = hydrate_env_from_config(&cfg);
            tracing::debug!(
                applied_env_vars = applied,
                "Hydrated environment from config.yaml"
            );
        }
        let route_autotune_applied = apply_route_autotune_env_overrides(&cli);
        if !route_autotune_applied.is_empty() {
            tracing::debug!(
                applied_env_vars = ?route_autotune_applied,
                "Hydrated environment from route-autotune overrides"
            );
        }
        if let Err(err) = scrub_unusable_nous_api_key_for_oauth_state() {
            tracing::warn!("Nous API-key scrub skipped: {}", err);
        }

        tracing::debug!("Hermes Agent starting");

        if let Some(prompt) = cli.oneshot.clone() {
            match handle_local_slash_query(cli.clone(), &prompt).await {
                Ok(true) => return ExitCode::SUCCESS,
                Ok(false) => {}
                Err(err) => {
                    eprintln!("Error: {}", err);
                    std::process::exit(1);
                }
            }
            if oneshot_should_use_app_runtime(&prompt) {
                refuse_run_limits(
                    run_limits,
                    "do not apply to one-shot runs that HERMES_ONESHOT_APP_RUNTIME or HERMES_QUORUM_AUTO_ARM sends to the app runtime. Unset them to use the flags",
                );
                let mut app = match App::new(cli.clone()).await {
                    Ok(app) => app,
                    Err(err) => {
                        eprintln!("Error: {}", err);
                        std::process::exit(1);
                    }
                };
                if let Err(err) = app.handle_input(&prompt).await {
                    eprintln!("Error: {}", err);
                    // `exit` skips destructors; dropping the app releases any
                    // cloud browser session its tools hold.
                    drop(app);
                    std::process::exit(1);
                }
                print_app_oneshot_result(&app);
                return ExitCode::SUCCESS;
            }
            let mut result = hermes_cli::commands::handle_cli_chat(
                Some(prompt),
                None,
                false,
                global_model_override.clone(),
                global_provider_override.clone(),
                global_allow_tools_override,
            )
            .await;
            if let Err(err) = &result {
                if let Some(provider) = oneshot_auto_verify_oauth_provider(
                    err,
                    global_provider_override.as_deref(),
                    oneshot_auth_model_hint.as_deref(),
                ) {
                    eprintln!(
                        "Detected OAuth auth failure for provider '{}' in one-shot mode; running `reformed auth verify {}` and retrying once...",
                        provider, provider
                    );
                    if let Err(verify_err) = run_auth(
                        cli.clone(),
                        Some("verify".to_string()),
                        Some(provider.clone()),
                        None,
                        None,
                        None,
                        None,
                        false,
                    )
                    .await
                    {
                        eprintln!(
                            "Warning: automatic `auth verify {}` failed: {}",
                            provider, verify_err
                        );
                    }
                    if let Err(hydrate_err) = hydrate_provider_env_from_vault_for_cli(&cli).await {
                        eprintln!(
                            "Warning: automatic credential hydration after `auth verify {}` failed: {}",
                            provider, hydrate_err
                        );
                    }
                    result = hermes_cli::commands::handle_cli_chat(
                        Some(cli.oneshot.clone().unwrap_or_default()),
                        None,
                        false,
                        global_model_override.clone(),
                        global_provider_override.clone(),
                        global_allow_tools_override,
                    )
                    .await;
                    if let Some((login_provider, force_fresh)) =
                        result.as_ref().err().and_then(|retry_err| {
                            oneshot_auto_verify_oauth_provider(
                                retry_err,
                                Some(provider.as_str()),
                                oneshot_auth_model_hint.as_deref(),
                            )
                            .map(|p| (p, oneshot_auth_requires_fresh_login(retry_err)))
                        })
                    {
                        // Every provider that reaches here supports `auth login`.
                        if !oneshot_login_prompt_available() {
                            eprintln!(
                                "OAuth still invalid for provider '{}', but this process is not attached to an interactive terminal. Run `reformed auth login {}` in a real terminal, then retry.",
                                login_provider, login_provider
                            );
                        } else {
                            let freshness = if force_fresh { "fresh " } else { "" };
                            eprintln!(
                                "OAuth still invalid for provider '{}'; launching `reformed auth login {}` for a {}login and retrying once...",
                                login_provider, login_provider, freshness
                            );
                            let login_result = run_oneshot_oauth_login_repair(
                                cli.clone(),
                                &login_provider,
                                force_fresh,
                            )
                            .await;
                            let retry_fut = hermes_cli::commands::handle_cli_chat(
                                Some(cli.oneshot.clone().unwrap_or_default()),
                                None,
                                false,
                                global_model_override.clone(),
                                global_provider_override.clone(),
                                global_allow_tools_override,
                            );
                            result = finish_oneshot_oauth_login_repair(
                                &cli,
                                &login_provider,
                                login_result,
                                result,
                                retry_fut,
                            )
                            .await;
                        }
                    }
                }
            }
            if let Err(e) = result.map(exit_on_run_limit) {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
            return ExitCode::SUCCESS;
        }
    }

    let effective_command = match effective_command {
        CliCommand::Chat(mut args) => {
            let stdin = std::io::stdin().lock();
            let reads_stdin = args
                .query_file
                .as_deref()
                .map_or(args.query.as_deref() == Some("-"), |path| {
                    path.as_os_str() == "-"
                });
            hermes_cli::commands::announce_stdin_prompt(
                reads_stdin && stdin.is_terminal(),
                std::io::stderr(),
            );
            let (result, error_code) = match args.query_file.as_deref() {
                Some(path) => (
                    hermes_cli::commands::read_chat_query_file(path, stdin).map(Some),
                    2,
                ),
                None => (hermes_cli::commands::read_chat_query(args.query, stdin), 1),
            };
            match result {
                Ok(query) => {
                    args.query = query;
                    CliCommand::Chat(args)
                }
                Err(e) => {
                    eprintln!("Error: {}", e);
                    std::process::exit(error_code);
                }
            }
        }
        other => other,
    };

    let result = match effective_command {
        CliCommand::Hermes => run_interactive(cli).await,
        CliCommand::Chat(ChatArgs {
            query,
            preload_skill,
            yolo,
            ..
        }) => {
            if let Some(prompt) = query.clone() {
                match handle_local_slash_query(cli.clone(), &prompt).await {
                    Ok(true) => Ok(()),
                    Ok(false) => hermes_cli::commands::handle_cli_chat(
                        query,
                        preload_skill,
                        yolo,
                        global_model_override.clone(),
                        global_provider_override.clone(),
                        global_allow_tools_override,
                    )
                    .await
                    .map(exit_on_run_limit),
                    Err(err) => Err(err),
                }
            } else {
                hermes_cli::commands::handle_cli_chat(
                    query,
                    preload_skill,
                    yolo,
                    global_model_override.clone(),
                    global_provider_override.clone(),
                    global_allow_tools_override,
                )
                .await
                .map(exit_on_run_limit)
            }
        }
        CliCommand::Model(ModelArgs {
            completion_values,
            completion_providers,
            provider_model,
        }) => {
            if completion_values || completion_providers {
                run_model_completion_values(cli, completion_providers).await
            } else {
                run_model(cli, provider_model).await
            }
        }
        CliCommand::Tools(ToolsArgs {
            action,
            name,
            platform,
            summary,
        }) => run_tools(cli, action, name, platform, summary).await,
        CliCommand::ComputerUse(ComputerUseArgs {
            action,
            json,
            include,
            skip,
        }) => run_computer_use(action, json, include, skip).await,
        CliCommand::Config(ConfigArgs { action, key, value }) => {
            run_config(cli, action, key, value)
        }
        CliCommand::Gateway(GatewayArgs {
            action, timeout, ..
        }) if action.as_deref() == Some("ensure") => return run_gateway_ensure(&timeout),
        CliCommand::Gateway(args) if args.action.as_deref() == Some("migrate") => {
            return run_gateway_migrate_here(&args)
        }
        CliCommand::Gateway(GatewayArgs {
            action,
            platform,
            system,
            all,
            force,
            run_as_user,
            replace,
            dry_run,
            multiplex: _,
            yes,
            deep,
            json: _,
            timeout: _,
            quiet: _,
        }) => {
            run_gateway(
                cli,
                action,
                platform,
                system,
                all,
                force,
                run_as_user,
                replace,
                dry_run,
                yes,
                deep,
            )
            .await
        }
        CliCommand::Up(UpArgs { force, dry_run }) => run_up(force, dry_run).await,
        CliCommand::Setup(SetupArgs { portal }) => {
            if portal {
                run_portal(cli, Some("setup".to_string())).await
            } else {
                run_setup(cli).await
            }
        }
        CliCommand::Portal(PortalArgs { action }) => run_portal(cli, action).await,
        CliCommand::Billing(BillingArgs { args }) => run_billing(args).await,
        CliCommand::Doctor(DoctorArgs {
            deep,
            self_heal,
            snapshot,
            snapshot_path,
            bundle,
        }) => run_doctor(cli, deep, self_heal, snapshot, snapshot_path, bundle).await,
        CliCommand::Update(UpdateArgs { apply, .. }) => run_update(apply).await,
        CliCommand::EliteCheck(EliteCheckArgs { json, strict }) => {
            run_elite_check(cli, json, strict).await
        }
        CliCommand::Systems(SystemsArgs {
            action,
            topic,
            json,
            output,
            host,
            port,
            once,
        }) => {
            hermes_cli::systems::handle_cli_systems(hermes_cli::systems::SystemsCliOptions {
                config_dir: cli.config_dir.clone(),
                action,
                topic,
                json_only: json,
                output,
                host,
                port,
                once,
            })
            .await
        }
        CliCommand::VerifyProvenance(VerifyProvenanceArgs {
            path,
            signature,
            strict,
            json,
        }) => run_verify_provenance(cli, path, signature, strict, json).await,
        CliCommand::RotateProvenanceKey(RotateProvenanceKeyArgs { json }) => {
            run_rotate_provenance_key(cli, json)
        }
        CliCommand::RouteLearning(RouteLearningArgs { action, json }) => {
            run_route_learning(cli, action, json)
        }
        CliCommand::RouteHealth(RouteHealthArgs { action, json }) => {
            run_route_health(cli, action, json)
        }
        CliCommand::RouteAutotune(RouteAutotuneArgs {
            action,
            apply,
            strict,
            json,
        }) => run_route_autotune(cli, action, apply, strict, json),
        CliCommand::IncidentPack(IncidentPackArgs {
            snapshot,
            output,
            json,
        }) => run_incident_pack(cli, snapshot, output, json),
        CliCommand::Status => run_status(cli),
        CliCommand::Kanban(KanbanArgs { args }) => run_kanban(cli, args).await,
        CliCommand::Dashboard(DashboardArgs {
            host,
            port,
            no_open,
            insecure,
        })
        | CliCommand::Serve(DashboardArgs {
            host,
            port,
            no_open,
            insecure,
        }) => run_dashboard(cli, host, port, no_open, insecure).await,
        CliCommand::DesktopGateway(_) => run_desktop_gateway(&cli).await,
        CliCommand::Debug(DebugArgs {
            action,
            url,
            lines,
            expire,
            local,
        }) => run_debug(cli, action, url, lines, expire, local).await,
        CliCommand::Logs(LogsArgs { lines, follow }) => run_logs(cli, lines, follow).await,
        CliCommand::Profile(ProfileArgs {
            action,
            name,
            secondary,
            output,
            import_name,
            alias_name,
            remove,
            yes,
            clone,
            clone_all,
            clone_from,
            no_alias,
            no_skills,
        }) => {
            run_profile(
                cli,
                action,
                name,
                secondary,
                output,
                import_name,
                alias_name,
                remove,
                yes,
                clone,
                clone_all,
                clone_from,
                no_alias,
                no_skills,
            )
            .await
        }
        CliCommand::Auth(AuthArgs {
            action,
            provider,
            target,
            auth_type,
            label,
            api_key,
            qr,
        }) => run_auth(cli, action, provider, target, auth_type, label, api_key, qr).await,
        CliCommand::Secrets(SecretsArgs {
            action,
            provider,
            value,
            show,
        }) => run_secrets(cli, action, provider, value, show).await,
        CliCommand::Skills(SkillsArgs {
            action,
            name,
            extra,
            remove,
            yes,
            sync,
        }) => hermes_cli::commands::handle_cli_skills(action, name, extra, remove, yes, sync).await,
        CliCommand::Plugins(PluginsArgs {
            action,
            name,
            git_ref,
            allow_untrusted_git_host,
            local,
        }) => {
            hermes_cli::commands::handle_cli_plugins(
                action,
                name,
                git_ref,
                allow_untrusted_git_host,
                local,
            )
            .await
        }
        CliCommand::Memory(MemoryArgs {
            action,
            target,
            yes,
            mode,
            host,
            api_key,
            dry_run,
        }) => {
            hermes_cli::commands::handle_cli_memory(
                action,
                target,
                hermes_cli::commands::MemorySetupCliOptions {
                    yes,
                    mode,
                    host,
                    api_key,
                    dry_run,
                },
            )
            .await
        }
        CliCommand::Mcp(McpArgs {
            action,
            name,
            server,
            url,
            command,
            parallel_tools,
        }) => {
            hermes_cli::commands::handle_cli_mcp(action, name, server, url, command, parallel_tools)
                .await
        }
        CliCommand::Sessions(SessionsArgs {
            action,
            session,
            id,
            session_id,
            name,
            format,
            only,
            output,
            redact,
            yes,
            source,
            older_than,
        }) => {
            hermes_cli::commands::handle_cli_sessions(hermes_cli::commands::CliSessionsOptions {
                action,
                session,
                id,
                session_id,
                name,
                format,
                only,
                output,
                redact,
                yes,
                source,
                older_than,
            })
            .await
        }
        CliCommand::Resume(ResumeArgs { session_id }) => run_resume(cli, session_id).await,
        CliCommand::Insights(InsightsArgs { days, source }) => {
            hermes_cli::commands::handle_cli_insights(days, source).await
        }
        CliCommand::Login(LoginArgs { provider }) => {
            run_auth(
                cli,
                Some("login".to_string()),
                provider,
                None,
                None,
                None,
                None,
                false,
            )
            .await
        }
        CliCommand::Logout(LogoutArgs { provider }) => {
            run_auth(
                cli,
                Some("logout".to_string()),
                provider,
                None,
                None,
                None,
                None,
                false,
            )
            .await
        }
        CliCommand::Whatsapp(WhatsappArgs { action }) => {
            hermes_cli::commands::handle_cli_whatsapp(action).await
        }
        CliCommand::Pairing(PairingArgs { action, device_id }) => {
            hermes_cli::commands::handle_cli_pairing(action, device_id).await
        }
        CliCommand::Claw(ClawArgs { action }) => {
            hermes_cli::commands::handle_cli_claw(action).await
        }
        CliCommand::Acp(AcpArgs {
            action,
            check,
            setup,
            setup_browser,
            version,
            yes,
        }) => {
            let action = acp_action_from_flags(action, check, setup, setup_browser, version);
            if action.as_deref() == Some("setup") {
                let mut result = run_model(cli, None).await;
                if result.is_ok() {
                    if yes {
                        result = hermes_cli::commands::handle_cli_acp(
                            Some("setup-browser".to_string()),
                            true,
                        )
                        .await;
                    } else if std::io::stdin().is_terminal() {
                        print!("Set up ACP browser tools now? [y/N] ");
                        let _ = std::io::stdout().flush();
                        let mut answer = String::new();
                        if std::io::stdin().read_line(&mut answer).is_ok()
                            && acp_setup_browser_answer_is_yes(&answer)
                        {
                            result = hermes_cli::commands::handle_cli_acp(
                                Some("setup-browser".to_string()),
                                false,
                            )
                            .await;
                        }
                    }
                }
                result
            } else {
                hermes_cli::commands::handle_cli_acp(action, yes).await
            }
        }
        CliCommand::Backup(BackupArgs { output }) => {
            hermes_cli::commands::handle_cli_backup(output).await
        }
        CliCommand::Storage(hermes_cli::cli::StorageArgs { json }) => {
            println!("{}", hermes_cli::commands::handle_cli_storage(json));
            Ok(())
        }
        CliCommand::Import(ImportArgs { path }) => {
            hermes_cli::commands::handle_cli_import(path).await
        }
        CliCommand::Policy(PolicyArgs {
            action,
            file,
            mode,
            json,
        }) => {
            if let Err(error) = hermes_cli::policy_cli::handle_cli_policy(
                hermes_cli::policy_cli::PolicyCliOptions {
                    action,
                    file,
                    mode,
                    provider: cli.provider.clone(),
                    json,
                },
            ) {
                eprintln!("Error: {error}");
                std::process::exit(1);
            }
            return ExitCode::SUCCESS;
        }
        CliCommand::Audit(AuditArgs {
            command:
                AuditSubcommand::VerifyLedger {
                    path,
                    expected_checkpoint,
                    json,
                },
        }) => {
            let (code, output) = hermes_cli::commands::run_verify_ledger(
                &path,
                expected_checkpoint.as_deref(),
                json,
            );
            println!("{output}");
            if code != 0 {
                std::process::exit(code);
            }
            return ExitCode::SUCCESS;
        }
        CliCommand::ImportHermesSessions(ImportHermesSessionsArgs {
            export,
            profile_dir,
        }) => {
            // The import writes to the new folder --profile-dir names; a named profile's home
            // already exists, so --profile or --config-dir would be silently ignored here.
            if cli.profile.is_some() || cli.config_dir.is_some() {
                eprintln!(
                    "Error: --profile and --config-dir do not apply to import-hermes-sessions, which writes to --profile-dir."
                );
                std::process::exit(1);
            }
            match hermes_cli::commands::import_hermes_sessions(&export, &profile_dir) {
                Ok(summary) => println!(
                    "Imported {} sessions with {} active messages into {}. Excluded {} inactive or metadata rows.",
                    summary.sessions, summary.messages, profile_dir.display(), summary.excluded_rows,
                ),
                Err(error) => {
                    eprintln!("Error: {error}");
                    std::process::exit(1);
                }
            }
            return ExitCode::SUCCESS;
        }
        CliCommand::Migrate(MigrateArgs {
            from,
            to,
            apply,
            into_existing,
        }) => {
            let from = from.unwrap_or_else(hermes_cli::commands::default_hermes_home);
            let to = to.unwrap_or_else(hermes_config::hermes_home);
            let request = hermes_cli::commands::MigrateRequest {
                from: &from,
                to: &to,
                apply,
                into_existing,
            };
            match hermes_cli::commands::migrate_hermes(&request) {
                Ok(report) => {
                    for line in &report.lines {
                        println!("{line}");
                    }
                    if report.failed {
                        std::process::exit(1);
                    }
                }
                Err(error) => {
                    eprintln!("Error: {error}");
                    std::process::exit(1);
                }
            }
            return ExitCode::SUCCESS;
        }
        CliCommand::ImportAgent(ImportAgentArgs {
            agent,
            source,
            apply,
        }) => {
            let code = run_import_agent_with(
                agent,
                source,
                apply,
                hermes_cli::agent_import::default_source_dir,
            );
            if code != 0 {
                std::process::exit(code);
            }
            return ExitCode::SUCCESS;
        }
        CliCommand::Bench(BenchArgs { iterations, json }) => {
            match hermes_cli::commands::run_offline_bench(iterations)
                .and_then(|r| hermes_cli::commands::format_bench_report(&r, json))
            {
                Ok(rendered) => println!("{rendered}"),
                Err(err) => {
                    eprintln!("Error: {err}");
                    std::process::exit(2);
                }
            }
            return ExitCode::SUCCESS;
        }
        CliCommand::SloRollback(args) => {
            let options = hermes_cli::commands::SloRollbackOptions {
                repo_root: args.repo_root,
                check_cmd: args.check_cmd,
                rollback_cmd: args.rollback_cmd,
                dry_run: args.dry_run,
                report_path: args.report_path,
                json: args.json,
            };
            match hermes_cli::commands::run_slo_rollback_cli(options).await {
                Ok(false) => return ExitCode::SUCCESS,
                Ok(true) => std::process::exit(1),
                Err(error) => {
                    eprintln!("Error: {error}");
                    std::process::exit(1);
                }
            }
        }
        CliCommand::SessionEval(args) => {
            let options = hermes_cli::commands::SessionEvalOptions {
                sessions_dir: args.sessions_dir,
                max_sessions: args.max_sessions,
                out_json: args.out_json,
                json: args.json,
            };
            if let Err(error) = hermes_cli::commands::run_session_eval_cli(options) {
                eprintln!("Error: {error}");
                std::process::exit(1);
            }
            return ExitCode::SUCCESS;
        }
        CliCommand::Version => hermes_cli::commands::handle_cli_version(),
        CliCommand::Cron(CronArgs {
            action,
            job_id,
            id,
            schedule,
            prompt,
            name,
            deliver,
            deliver_chat_id,
            repeat,
            skills,
            add_skills,
            remove_skills,
            clear_skills,
            script,
            no_agent,
            agent,
            script_timeout_seconds,
            script_shell,
            workdir,
            all,
        }) => {
            run_cron(
                cli,
                action,
                job_id,
                id,
                schedule,
                prompt,
                name,
                deliver,
                deliver_chat_id,
                repeat,
                skills,
                add_skills,
                remove_skills,
                clear_skills,
                script,
                no_agent,
                agent,
                script_timeout_seconds,
                script_shell,
                workdir,
                all,
            )
            .await
        }
        CliCommand::Webhook(WebhookArgs {
            action,
            name,
            url,
            id,
            prompt,
            events,
            description,
            skills,
            deliver,
            deliver_chat_id,
            secret,
            deliver_only,
            payload,
        }) => {
            run_webhook(
                cli,
                action,
                name,
                url,
                id,
                prompt,
                events,
                description,
                skills,
                deliver,
                deliver_chat_id,
                secret,
                deliver_only,
                payload,
            )
            .await
        }
        CliCommand::Cloudflare(CloudflareArgs { action, selftest }) => {
            hermes_cli::cloudflare::handle_cli_cloudflare(action, selftest).await
        }
        CliCommand::TeamsPipeline(TeamsPipelineArgs {
            action,
            id,
            limit,
            status,
            store_path,
            meeting_id,
            join_web_url,
            tenant_id,
            call_record_id,
            resource,
            notification_url,
            change_type,
            expiration,
            client_state,
            lifecycle_notification_url,
            latest_supported_tls_version,
            force_refresh,
            renew_within_hours,
            extend_hours,
            dry_run,
        }) => {
            hermes_cli::teams_pipeline_cli::handle_cli_teams_pipeline(
                hermes_cli::teams_pipeline_cli::TeamsPipelineCliOptions {
                    config_dir: cli.config_dir.clone(),
                    action,
                    id,
                    limit,
                    status,
                    store_path,
                    meeting_id,
                    join_web_url,
                    tenant_id,
                    call_record_id,
                    resource,
                    notification_url,
                    change_type,
                    expiration,
                    client_state,
                    lifecycle_notification_url,
                    latest_supported_tls_version,
                    force_refresh,
                    renew_within_hours,
                    extend_hours,
                    dry_run,
                },
            )
            .await
        }
        CliCommand::Dump(DumpArgs { session, output }) => run_dump(cli, session, output),
        CliCommand::Completion(CompletionArgs { shell }) => run_completion(shell),
        CliCommand::Uninstall(UninstallArgs {
            yes,
            force,
            purge_data,
        }) => {
            run_uninstall(hermes_cli::uninstall::UninstallOptions {
                yes,
                force,
                purge_data,
            })
            .await
        }
        CliCommand::Lumio(LumioArgs { action, model }) => run_lumio(action, model).await,
        CliCommand::PluginExternal(raw) => {
            hermes_cli::commands::handle_cli_external_plugin_subcommand(raw).await
        }
    };

    if let Err(e) = result {
        eprintln!("Error: {}", e);
        std::process::exit(1);
    }
    ExitCode::SUCCESS
}

async fn finish_oneshot_oauth_login_repair<T>(
    cli: &Cli,
    login_provider: &str,
    login_result: Result<(), AgentError>,
    previous: Result<T, AgentError>,
    retry_fut: impl std::future::Future<Output = Result<T, AgentError>>,
) -> Result<T, AgentError> {
    if let Err(login_err) = login_result {
        eprintln!(
            "Warning: automatic `auth login {}` failed: {}",
            login_provider, login_err
        );
        eprintln!(
            "Action required: run `reformed auth login {}` in a real terminal, then retry this command.",
            login_provider
        );
        return previous;
    }
    if let Err(hydrate_err) = hydrate_provider_env_from_vault_for_cli(cli).await {
        eprintln!(
            "Warning: automatic credential hydration after `auth login {}` failed: {}",
            login_provider, hydrate_err
        );
    }
    retry_fut.await
}

/// Initialize the tracing subscriber with env filter.
fn init_tracing(verbose: bool, interactive_tui: bool) {
    let default = if interactive_tui {
        if verbose {
            "info"
        } else {
            "error"
        }
    } else if verbose {
        "debug"
    } else {
        "warn"
    };
    if interactive_tui
        && std::env::var("HERMES_TUI_ALLOW_STDERR_LOGS")
            .ok()
            .as_deref()
            != Some("1")
    {
        std::env::set_var("RUST_LOG", default);
    }
    init_telemetry_from_env("hermes-cli", default);
}

fn run_import_agent_with(
    agent: hermes_cli::agent_import::SourceAgent,
    source: Option<std::path::PathBuf>,
    apply: bool,
    default_dir: impl FnOnce(hermes_cli::agent_import::SourceAgent) -> Option<std::path::PathBuf>,
) -> i32 {
    use hermes_cli::agent_import::{import_agent, AgentImportRequest};
    let Some(source) = source.or_else(|| default_dir(agent)) else {
        eprintln!("Error: no home folder found; name the agent's folder with --source.");
        return 1;
    };
    let home = hermes_config::hermes_home();
    let report = import_agent(&AgentImportRequest {
        agent,
        source: &source,
        home: &home,
        apply,
    });
    for line in &report.lines {
        println!("{line}");
    }
    i32::from(report.failed)
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "entrypoint_coverage_gen.rs"]
mod coverage_gen_main_entrypoint;
