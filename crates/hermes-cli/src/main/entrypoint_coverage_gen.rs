use super::*;

const PROBE_ENV: &str = "HERMES_ENTRYPOINT_COVERAGE_PROBE";
const CLI_ARGS_ENV: &str = "HERMES_ENTRYPOINT_CLI_ARGS";
const EXPECT_EXIT_ENV: &str = "HERMES_ENTRYPOINT_EXPECT_EXIT";

fn sandboxed_command(program: &std::path::Path, root: &std::path::Path) -> std::process::Command {
    let user_home = root.join("user");
    let hermes_home = root.join("hermes");
    std::fs::create_dir_all(&user_home).expect("create temporary user home");
    std::fs::create_dir_all(&hermes_home).expect("create temporary Hermes home");

    let mut command = std::process::Command::new(program);
    command
        .env_clear()
        .current_dir(root)
        .env("HOME", &user_home)
        .env("USERPROFILE", &user_home)
        .env("APPDATA", user_home.join("appdata"))
        .env("LOCALAPPDATA", user_home.join("local-appdata"))
        .env("XDG_CONFIG_HOME", user_home.join("config"))
        .env("XDG_DATA_HOME", user_home.join("data"))
        .env("XDG_CACHE_HOME", user_home.join("cache"))
        .env("XDG_STATE_HOME", user_home.join("state"))
        .env("HERMES_HOME", hermes_home)
        .stdin(std::process::Stdio::null());

    // Resolve relative profile paths before changing the child's working directory.
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        let profile = std::env::current_dir()
            .expect("locate parent working directory")
            .join(profile);
        command.env("LLVM_PROFILE_FILE", profile);
    }

    command
}

fn run_child(command: std::process::Command) -> std::process::Output {
    let description = format!("{command:?}");
    let output = assert_cmd::Command::from_std(command)
        .timeout(std::time::Duration::from_secs(20))
        .output()
        .expect("run isolated child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{description} returned {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status,
    );
    output
}

fn test_probe(full_name: &str, mode: &str, root: &std::path::Path) -> std::process::Command {
    let (_, test_name) = full_name
        .split_once("::")
        .expect("test name starts with the crate name");
    let executable = std::env::current_exe().expect("locate unit-test executable"); // nosemgrep: rust.lang.security.current-exe.current-exe
    let mut command = sandboxed_command(&executable, root);
    command
        .args(["--exact", test_name, "--nocapture"])
        .env(PROBE_ENV, mode);
    command
}

fn entrypoint_command<I, S>(args: I, root: &std::path::Path) -> std::process::Command
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    let encoded = serde_json::to_string(&args).expect("encode probe CLI args");
    let mut command = test_probe(
        concat!(module_path!(), "::entrypoint_cli_probe"),
        "cli",
        root,
    );
    command.env(CLI_ARGS_ENV, encoded);
    command
}

#[test]
fn entrypoint_cli_probe() {
    let Ok(raw_args) = std::env::var(CLI_ARGS_ENV) else {
        return;
    };
    let args: Vec<String> = serde_json::from_str(&raw_args).expect("decode probe CLI args");
    let cli =
        <Cli as clap::Parser>::try_parse_from(std::iter::once("reformed".to_string()).chain(args))
            .expect("parse probe CLI args");
    let code = std::thread::Builder::new()
        .name("hermes-main-probe".to_string())
        .stack_size(MAIN_RUNTIME_STACK_BYTES)
        .spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("Failed building the Runtime")
                .block_on(run_main_with_cli(cli))
        })
        .expect("spawn main probe thread")
        .join()
        .expect("join main probe thread");
    if let Ok(expected) = std::env::var(EXPECT_EXIT_ENV) {
        assert_eq!(code, ExitCode::from(expected.parse::<u8>().unwrap()));
    }
}

#[test]
fn the_runtime_threads_exit_code_or_panic_reaches_the_caller() {
    assert_eq!(
        format!("{:?}", join_main(std::thread::spawn(|| ExitCode::from(7)))),
        format!("{:?}", ExitCode::from(7))
    );
    let panic = std::panic::catch_unwind(|| {
        join_main(std::thread::spawn(|| std::panic::panic_any("runtime failed")))
    })
    .expect_err("the panic stops the caller");
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"runtime failed"));
}

fn parse_command(args: &[&str]) -> CliCommand {
    <Cli as clap::Parser>::try_parse_from(std::iter::once("reformed").chain(args.iter().copied()))
        .expect("valid CLI arguments")
        .effective_command()
}

#[test]
fn verbose_tracing_uses_different_defaults_for_tui_and_cli() {
    match std::env::var(PROBE_ENV).as_deref() {
        Ok("tui-tracing") => {
            init_tracing(true, true);
            assert_eq!(std::env::var("RUST_LOG").as_deref(), Ok("info"));
            assert!(tracing::enabled!(tracing::Level::INFO));
            assert!(!tracing::enabled!(tracing::Level::DEBUG));
            println!("tui tracing verified");
        }
        Ok("cli-tracing") => {
            init_tracing(true, false);
            assert!(tracing::enabled!(tracing::Level::DEBUG));
            assert!(!tracing::enabled!(tracing::Level::TRACE));
            println!("cli tracing verified");
        }
        _ => {
            // A global subscriber cannot be reset, so use a fresh process for each default.
            for (mode, marker) in [
                ("tui-tracing", "tui tracing verified"),
                ("cli-tracing", "cli tracing verified"),
            ] {
                let root = tempfile::tempdir().expect("create tracing sandbox");
                let mut command = test_probe(
                    concat!(
                        module_path!(),
                        "::verbose_tracing_uses_different_defaults_for_tui_and_cli"
                    ),
                    mode,
                    root.path(),
                );
                if mode == "tui-tracing" {
                    command.env("RUST_LOG", "trace");
                }
                let output = run_child(command);
                assert!(String::from_utf8_lossy(&output.stdout).contains(marker));
            }
        }
    }
}

#[test]
fn completion_writes_a_bash_registration() {
    let args = [
        "--ignore-user-config",
        "--ignore-rules",
        "completion",
        "bash",
    ];
    assert!(matches!(
        parse_command(&args),
        CliCommand::Completion(CompletionArgs { shell: Some(ref s) }) if s == "bash"
    ));

    let root = tempfile::tempdir().expect("create completion sandbox");
    let command = entrypoint_command(args, root.path());
    let output = run_child(command);
    let script = String::from_utf8_lossy(&output.stdout);
    assert!(script.contains("COMPREPLY"), "{script}");
    assert!(
        script
            .lines()
            .any(|line| line.trim_start().starts_with("complete ")),
        "{script}"
    );
    assert!(script.contains("chat"), "{script}");
}

#[test]
fn acp_version_flag_selects_version_action() {
    let args = ["acp", "--version"];
    assert!(matches!(
        parse_command(&args),
        CliCommand::Acp(AcpArgs {
            action,
            check,
            setup,
            setup_browser,
            version,
            ..
        }) if acp_action_from_flags(action.clone(), check, setup, setup_browser, version).as_deref()
            == Some("version")
    ));

    let root = tempfile::tempdir().expect("create ACP sandbox");
    let command = entrypoint_command(args, root.path());
    let output = run_child(command);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.lines().any(|line| {
            line.trim()
                .strip_prefix("Reformed Agent v")
                .is_some_and(|version| version.starts_with(|ch: char| ch.is_ascii_digit()))
        }),
        "expected the Reformed Agent version banner, got {stdout:?}"
    );
}

#[test]
fn local_list_commands_select_their_own_handlers() {
    for (name, expected_words) in [
        ("cron", ["cron", "job"]),
        ("webhook", ["webhook", "route"]),
        ("mcp", ["mcp", "server"]),
    ] {
        let args = [name, "list"];
        assert!(
            matches!(
                (name, parse_command(&args)),
                ("cron", CliCommand::Cron(CronArgs { action: Some(ref a), .. }))
                    | ("webhook", CliCommand::Webhook(WebhookArgs { action: Some(ref a), .. }))
                    | ("mcp", CliCommand::Mcp(McpArgs { action: Some(ref a), .. }))
                    if a == "list"
            ),
            "{name} list selected the wrong command"
        );

        let root = tempfile::tempdir().expect("create empty list-command sandbox");
        let command = entrypoint_command(args, root.path());
        let output = run_child(command);
        let text = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
        assert!(
            text.lines().any(|line| line.trim() == "[]")
                || expected_words.iter().any(|word| text.contains(*word)),
            "{name} list did not describe its inventory: {text:?}"
        );
    }
}

fn run_child_expect_exit(command: std::process::Command, expect_success: bool) {
    let output = assert_cmd::Command::from_std(command)
        .timeout(std::time::Duration::from_secs(20))
        .output()
        .expect("run isolated child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.success(),
        expect_success,
        "unexpected exit {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
}

#[tokio::test]
async fn finish_oneshot_oauth_login_repair_covers_ok_hydration_err_and_login_err() {
    let dir = tempfile::tempdir().unwrap();
    let cli = <Cli as clap::Parser>::try_parse_from([
        "reformed",
        "--config-dir",
        dir.path().to_str().unwrap(),
    ])
    .unwrap();

    // Login error returns previous error unchanged.
    let err = finish_oneshot_oauth_login_repair(
        &cli,
        "nous",
        Err(AgentError::AuthFailed("login failed".into())),
        Err::<(), _>(AgentError::AuthFailed("orig".into())),
        std::future::pending(),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("orig"));

    // Login ok with normal vault hydrates and awaits retry_fut.
    let ok = finish_oneshot_oauth_login_repair(
        &cli,
        "nous",
        Ok(()),
        Err(AgentError::AuthFailed("orig".into())),
        async { Ok(42usize) },
    )
    .await
    .unwrap();
    assert_eq!(ok, 42);

    // Login ok when vault path is a directory logs hydration warning and still awaits retry_fut.
    std::fs::create_dir_all(secret_vault_path_for_cli(&cli)).unwrap();
    let ok2 = finish_oneshot_oauth_login_repair(
        &cli,
        "nous",
        Ok(()),
        Err(AgentError::AuthFailed("orig".into())),
        async { Ok(7usize) },
    )
    .await
    .unwrap();
    assert_eq!(ok2, 7);
}

#[test]
fn standalone_dispatch_covers_remaining_entrypoint_arms() {
    // Success paths: billing help, lumio status, chat local slash query.
    for args in [
        vec!["billing", "help"],
        vec!["lumio", "status"],
        vec!["chat", "-q", "/help"],
    ] {
        let root = tempfile::tempdir().unwrap();
        let cmd = entrypoint_command(&args, root.path());
        run_child(cmd);
    }

    // Corrupt auth.json triggers scrub_unusable_nous_api_key_for_oauth_state warning path.
    {
        let root = tempfile::tempdir().unwrap();
        let cmd = entrypoint_command(["version"], root.path());
        std::fs::write(root.path().join("hermes").join("auth.json"), "{corrupt").unwrap();
        run_child(cmd);
    }

    // Migrate report.failed exits 1.
    {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let to = root.path().join("to");
        std::fs::create_dir_all(from.join("cron")).unwrap();
        std::fs::write(from.join("cron").join("jobs.json"), b"not json {{{").unwrap();
        let cmd = entrypoint_command(
            [
                "migrate",
                "--from",
                from.to_str().unwrap(),
                "--to",
                to.to_str().unwrap(),
            ],
            root.path(),
        );
        run_child_expect_exit(cmd, false);
    }

    // ImportAgent with an unknown source or unset HOME exits 1 without scanning the host home.
    {
        let root = tempfile::tempdir().unwrap();
        let cmd = entrypoint_command(["import-agent", "unknown-coverage-source"], root.path());
        run_child_expect_exit(cmd, false);
        let mut no_home = entrypoint_command(["import-agent", "openclaw"], root.path());
        no_home.env_remove("HOME").env_remove("USERPROFILE");
        run_child_expect_exit(no_home, false);
        assert_eq!(
            run_import_agent_with(
                hermes_cli::agent_import::SourceAgent::Codex,
                None,
                false,
                |_| None,
            ),
            1
        );
    }

    // Failure dispatch arms: setup --portal (closed port), serve (invalid host),
    // cloudflare unknown action, external plugin, oneshot app runtime handle_input error.
    for (args, extra_env) in [
        (
            vec!["setup", "--portal"],
            vec![
                ("HERMES_NO_BROWSER", "1"),
                ("HERMES_PORTAL_BASE_URL", "http://127.0.0.1:1"),
            ],
        ),
        (vec!["serve", "--host", "999.999.999.999"], vec![]),
        (vec!["cloudflare", "unknown-coverage-action"], vec![]),
        (vec!["nonexistent-coverage-plugin-cmd"], vec![]),
        (
            vec!["-z", "hello"],
            vec![("HERMES_ONESHOT_APP_RUNTIME", "1")],
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut cmd = entrypoint_command(&args, root.path());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        run_child_expect_exit(cmd, false);
    }

    // Invalid config.yaml (max_turns: 0 fails validation) covers local slash query Err (-z and chat), App::new Err, and acp setup Err.
    for (args, extra_env) in [
        (vec!["-z", "/help"], vec![]),
        (vec!["chat", "-q", "/help"], vec![]),
        (
            vec!["-z", "hello"],
            vec![("HERMES_ONESHOT_APP_RUNTIME", "1")],
        ),
        (vec!["acp", "setup"], vec![]),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut cmd = entrypoint_command(&args, root.path());
        std::fs::write(
            root.path().join("hermes").join("config.yaml"),
            "max_turns: 0\n",
        )
        .unwrap();
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        run_child_expect_exit(cmd, false);
    }
}

/// Every path under `root`, with a SHA-256 of each file's bytes.
fn tree_snapshot(
    root: &std::path::Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    let mut out = std::collections::BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).expect("list sandbox folder") {
            let path = entry.expect("read sandbox entry").path();
            if path.is_dir() {
                folders.push(path.clone());
                out.insert(path, None);
            } else {
                let bytes = std::fs::read(&path).expect("read sandbox file");
                out.insert(path, Some(Sha256::digest(bytes).to_vec()));
            }
        }
    }
    out
}

#[test]
fn gateway_migrate_skips_the_startup_that_loads_and_writes_the_home() {
    assert!(runs_before_oneshot(&parse_command(&[
        "gateway",
        "migrate",
        "--multiplex"
    ])));
    assert!(!runs_before_oneshot(&parse_command(&["gateway", "status"])));
    assert!(!runs_before_oneshot(&parse_command(&["gateway"])));
}

#[test]
fn gateway_migrate_rejects_other_actions_and_ignores_blank_launch_tokens() {
    let root = tempfile::tempdir().unwrap();
    let mut invalid = entrypoint_command(["gateway", "status", "--multiplex"], root.path());
    invalid.env(EXPECT_EXIT_ENV, "1");
    let before = tree_snapshot(root.path());
    let output = run_child(invalid);
    assert!(String::from_utf8_lossy(&output.stderr).contains("--multiplex is only valid"));
    let mut clean = entrypoint_command(["gateway", "migrate", "--multiplex"], root.path());
    clean
        .env(EXPECT_EXIT_ENV, "0")
        .env("TELEGRAM_BOT_TOKEN", " \t");
    let output = run_child(clean);
    assert!(String::from_utf8_lossy(&output.stdout).contains("Result: clean"));
    assert_eq!(tree_snapshot(root.path()), before);
}

#[test]
fn gateway_migrate_multiplex_dry_run_reads_the_home_and_writes_nothing() {
    let token = "8841920077:QzXv-KpWj_RtYmLs9";
    let root = tempfile::tempdir().expect("create migrate sandbox");
    let mut command = entrypoint_command(
        ["gateway", "migrate", "--multiplex", "--dry-run", "--json"],
        root.path(),
    );
    command.env(EXPECT_EXIT_ENV, "4");
    let home = root.path().join("hermes");
    let work = home.join("profiles").join("work");
    std::fs::create_dir_all(&work).expect("create profile");
    std::fs::write(home.join(".env"), format!("TELEGRAM_BOT_TOKEN={token}\n")).unwrap();
    std::fs::write(work.join(".env"), format!("TELEGRAM_BOT_TOKEN={token}\n")).unwrap();
    std::fs::write(home.join("profiles").join("aliases.json"), "{}").unwrap();
    let before = tree_snapshot(root.path());

    let output = run_child(command);
    assert_eq!(tree_snapshot(root.path()), before);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().find(|line| line.starts_with('{'));
    let plan: serde_json::Value =
        serde_json::from_str(line.expect("the plan is printed")).expect("the plan is JSON");
    assert_eq!(plan["status"], "blocked");
    assert_eq!(plan["served"], serde_json::json!(["default", "work"]));
    for start in 0..=token.len() - 6 {
        assert!(!stdout.contains(&token[start..start + 6]), "{stdout}");
    }
}

#[test]
fn an_unknown_gateway_action_names_migrate() {
    let root = tempfile::tempdir().expect("create gateway sandbox");
    let output = run_child(entrypoint_command(["gateway", "bogus"], root.path()));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Unknown gateway action: bogus.")
            && stdout.contains("'migrate-legacy' or 'migrate --multiplex'"),
        "{stdout}"
    );
}

#[test]
fn fast_version_output_matches_clap_and_skips_other_invocations() {
    let expected = Cli::command().render_version();
    for flag in ["--version", "-V"] {
        let args = vec![std::ffi::OsString::from("reformed"), flag.into()];
        assert_eq!(fast_version_output(&args).as_deref(), Some(expected.as_str()));
    }
    assert!(fast_version_output(&[std::ffi::OsString::from("reformed")]).is_none());
    assert!(fast_version_output(&[
        std::ffi::OsString::from("reformed"),
        "--help".into()
    ])
    .is_none());
    assert!(fast_version_output(&[
        std::ffi::OsString::from("reformed"),
        "chat".into(),
        "--version".into()
    ])
    .is_none());
}
