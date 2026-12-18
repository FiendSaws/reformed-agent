#[test]
fn sanitize_env_lines_splits_concatenated_assignments() {
    let raw = "TELEGRAM_BOT_TOKEN=12345ANTHROPIC_API_KEY=sk-ant-test\n";
    let sanitized = sanitize_env_lines(raw);
    assert_eq!(
        sanitized,
        "TELEGRAM_BOT_TOKEN=12345\nANTHROPIC_API_KEY=sk-ant-test\n"
    );
}

#[test]
fn sanitize_env_lines_preserves_unrecognised_lines() {
    let raw = "# Fixture environment\ninvalid assignment\n=empty-key\nEXAMPLE_URL=https://fixture.invalid/?X=1\n";
    assert_eq!(sanitize_env_lines(raw), raw);
}

#[test]
fn load_dotenv_file_sanitizes_project_env_before_loading() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let project = tempdir().expect("project tempdir");
    let project_env = project.path().join(".env");

    std::fs::write(
        &project_env,
        "TELEGRAM_BOT_TOKEN=abc123ANTHROPIC_API_KEY=sk-ant-test\n",
    )
    .expect("write project env");

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::set_var("TELEGRAM_BOT_TOKEN", "stale");
        std::env::remove_var("ANTHROPIC_API_KEY");
    }

    sanitize_env_file_if_needed(&project_env);
    load_dotenv_file(&project_env, true);

    assert_eq!(
        std::env::var("TELEGRAM_BOT_TOKEN").ok().as_deref(),
        Some("abc123")
    );
    assert_eq!(
        std::env::var("ANTHROPIC_API_KEY").ok().as_deref(),
        Some("sk-ant-test")
    );
    let rewritten = std::fs::read_to_string(&project_env).expect("read sanitized env");
    assert!(rewritten.contains("\nANTHROPIC_API_KEY="));

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("TELEGRAM_BOT_TOKEN");
        std::env::remove_var("ANTHROPIC_API_KEY");
    }
}

#[test]
fn load_dotenv_file_reads_export_lines() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir().expect("tempdir");
    let env = dir.path().join(".env");
    std::fs::write(
        &env,
        "export FAKE_EXPORTED_KEY=fake-value\nexport\t FAKE_TABBED_KEY=\"fake-tab\"\nexported_fake_key=kept\n",
    )
    .expect("write env");
    let names = ["FAKE_EXPORTED_KEY", "FAKE_TABBED_KEY", "exported_fake_key"];
    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe { names.iter().for_each(|name| std::env::remove_var(name)) };

    load_dotenv_file(&env, true);

    let values = names.map(|name| std::env::var(name).ok());
    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe { names.iter().for_each(|name| std::env::remove_var(name)) };
    assert_eq!(
        values,
        [
            Some("fake-value".to_string()),
            Some("fake-tab".to_string()),
            Some("kept".to_string()),
        ]
    );
}

#[test]
fn save_env_key_value_replaces_an_export_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    let env = dir.path().join(".env");
    std::fs::write(&env, "export GLM_API_KEY=fake-old\nOTHER=kept\n").expect("write env");

    save_env_key_value(&env, "GLM_API_KEY", "fake-new").expect("save env key");

    assert_eq!(
        std::fs::read_to_string(&env).expect("read env"),
        "GLM_API_KEY=fake-new\nOTHER=kept\n"
    );
}

#[cfg(unix)]
#[test]
fn save_env_key_value_refuses_a_link_whose_target_folder_is_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    // As a link into a file system that is not mounted leaves it.
    let missing = dir.path().join("unmounted");
    let env = dir.path().join(".env");
    std::os::unix::fs::symlink(missing.join(".env"), &env).expect("link");

    assert!(save_env_key_value(&env, "GLM_API_KEY", "fake-new").is_err());
    assert!(!missing.exists(), "the link's target folder was created");
}

#[test]
fn project_env_only_fills_missing_when_user_env_loaded() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir().expect("tempdir");
    let user_env = dir.path().join("user.env");
    let project_env = dir.path().join("project.env");
    std::fs::write(&user_env, "OPENAI_API_KEY=user-key\n").expect("write user env");
    std::fs::write(
        &project_env,
        "OPENAI_API_KEY=project-key\nEXA_API_KEY=exa-key\n",
    )
    .expect("write project env");

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("OPENAI_API_KEY");
        std::env::remove_var("EXA_API_KEY");
    }

    load_dotenv_file(&user_env, true);
    load_dotenv_file(&project_env, false);

    assert_eq!(
        std::env::var("OPENAI_API_KEY").ok().as_deref(),
        Some("user-key")
    );
    assert_eq!(
        std::env::var("EXA_API_KEY").ok().as_deref(),
        Some("exa-key")
    );

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("OPENAI_API_KEY");
        std::env::remove_var("EXA_API_KEY");
    }
}

#[test]
fn apply_env_overrides_ignores_empty_provider_keys() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::set_var("OPENROUTER_API_KEY", "");
        std::env::set_var("MINIMAX_API_KEY", "   ");
        std::env::remove_var("NOUS_API_KEY");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    assert!(
        !cfg.llm_providers.contains_key("openrouter"),
        "empty OPENROUTER_API_KEY should not create provider entry"
    );
    assert!(
        !cfg.llm_providers.contains_key("minimax"),
        "empty MINIMAX_API_KEY should not create provider entry"
    );

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("OPENROUTER_API_KEY");
        std::env::remove_var("MINIMAX_API_KEY");
    }
}

#[test]
fn apply_env_overrides_supports_kanban_dispatch_gate() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        std::env::set_var("HERMES_KANBAN_DISPATCH_IN_GATEWAY", "false");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);
    assert!(!cfg.kanban.dispatch_in_gateway);

    unsafe {
        std::env::remove_var("HERMES_KANBAN_DISPATCH_IN_GATEWAY");
    }
}

#[test]
fn apply_env_overrides_supports_agent_api_max_retries() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        std::env::set_var("HERMES_AGENT_API_MAX_RETRIES", "9");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);
    assert_eq!(cfg.agent.api_max_retries, Some(9));

    unsafe {
        std::env::remove_var("HERMES_AGENT_API_MAX_RETRIES");
    }
}

#[test]
fn apply_env_overrides_openai_falls_back_when_primary_env_is_empty() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::set_var("HERMES_OPENAI_API_KEY", "");
        std::env::set_var("OPENAI_API_KEY", "fallback-openai-key");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    assert_eq!(
        cfg.llm_providers
            .get("openai")
            .and_then(|p| p.api_key.as_deref()),
        Some("fallback-openai-key")
    );

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("HERMES_OPENAI_API_KEY");
        std::env::remove_var("OPENAI_API_KEY");
    }
}

#[test]
fn apply_env_overrides_supports_codex_and_qwen_oauth_env_vars() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::set_var("HERMES_OPENAI_CODEX_API_KEY", "codex-token");
        std::env::set_var("HERMES_QWEN_OAUTH_API_KEY", "qwen-oauth-token");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    assert_eq!(
        cfg.llm_providers
            .get("openai-codex")
            .and_then(|p| p.api_key.as_deref()),
        Some("codex-token")
    );
    assert_eq!(
        cfg.llm_providers
            .get("qwen-oauth")
            .and_then(|p| p.api_key.as_deref()),
        Some("qwen-oauth-token")
    );

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("HERMES_OPENAI_CODEX_API_KEY");
        std::env::remove_var("HERMES_QWEN_OAUTH_API_KEY");
    }
}

#[test]
fn apply_env_overrides_supports_copilot_env_var_precedence() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::set_var("COPILOT_GITHUB_TOKEN", "copilot-primary");
        std::env::set_var("GITHUB_COPILOT_TOKEN", "legacy-fallback");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    assert_eq!(
        cfg.llm_providers
            .get("copilot")
            .and_then(|p| p.api_key.as_deref()),
        Some("copilot-primary")
    );

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("COPILOT_GITHUB_TOKEN");
        std::env::remove_var("GITHUB_COPILOT_TOKEN");
    }
}

#[test]
fn apply_env_overrides_supports_direct_provider_env_vars() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        std::env::set_var("ARCEEAI_API_KEY", "arcee-token");
        std::env::set_var("XIAOMI_API_KEY", "xiaomi-token");
        std::env::set_var("TOKENHUB_API_KEY", "tokenhub-token");
        std::env::set_var("TOKENHUB_BASE_URL", "https://tokenhub.example/v1");
        std::env::set_var("LLAMA_CPP_API_KEY", "llama-cpp-token");
        std::env::set_var("LLAMA_CPP_BASE_URL", "http://127.0.0.1:8080/v1");
        std::env::set_var("LMSTUDIO_API_KEY", "lmstudio-token");
        std::env::set_var("LMSTUDIO_BASE_URL", "http://127.0.0.1:1234/v1");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    assert_eq!(
        cfg.llm_providers
            .get("arcee")
            .and_then(|p| p.api_key.as_deref()),
        Some("arcee-token")
    );
    assert_eq!(
        cfg.llm_providers
            .get("xiaomi")
            .and_then(|p| p.api_key.as_deref()),
        Some("xiaomi-token")
    );
    let tokenhub = cfg
        .llm_providers
        .get("tencent-tokenhub")
        .expect("tokenhub provider");
    assert_eq!(tokenhub.api_key.as_deref(), Some("tokenhub-token"));
    assert_eq!(
        tokenhub.base_url.as_deref(),
        Some("https://tokenhub.example/v1")
    );
    let llama_cpp = cfg
        .llm_providers
        .get("llama-cpp")
        .expect("llama-cpp provider");
    assert_eq!(llama_cpp.api_key.as_deref(), Some("llama-cpp-token"));
    assert_eq!(
        llama_cpp.base_url.as_deref(),
        Some("http://127.0.0.1:8080/v1")
    );
    let lmstudio = cfg
        .llm_providers
        .get("lmstudio")
        .expect("lmstudio provider");
    assert_eq!(lmstudio.api_key.as_deref(), Some("lmstudio-token"));
    assert_eq!(
        lmstudio.base_url.as_deref(),
        Some("http://127.0.0.1:1234/v1")
    );

    unsafe {
        std::env::remove_var("ARCEEAI_API_KEY");
        std::env::remove_var("XIAOMI_API_KEY");
        std::env::remove_var("TOKENHUB_API_KEY");
        std::env::remove_var("TOKENHUB_BASE_URL");
        std::env::remove_var("LLAMA_CPP_API_KEY");
        std::env::remove_var("LLAMA_CPP_BASE_URL");
        std::env::remove_var("LMSTUDIO_API_KEY");
        std::env::remove_var("LMSTUDIO_BASE_URL");
    }
}

#[test]
fn apply_env_overrides_bridges_catalogue_plugin_provider_env_vars() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let vars = [
        ("COREWEAVE_API_KEY", "coreweave-token"),
        ("TOGETHER_API_KEY", "together-token"),
        ("TOGETHER_BASE_URL", "https://together.example/v1"),
        ("REKA_API_KEY", "reka-token"),
        ("REKA_BASE_URL", "https://reka.example/v1"),
        ("BF16_API_KEY", "  bf16-token  "),
        ("BF16_BASE_URL", "  https://bf16.example/v1  "),
    ];
    unsafe {
        for (name, value) in vars {
            std::env::set_var(name, value);
        }
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    unsafe {
        for (name, _) in vars {
            std::env::remove_var(name);
        }
    }
    let provider = |id: &str| cfg.llm_providers.get(id).expect(id);
    assert_eq!(
        provider("coreweave").api_key.as_deref(),
        Some("coreweave-token")
    );
    assert_eq!(
        provider("together").api_key.as_deref(),
        Some("together-token")
    );
    assert_eq!(
        provider("together").base_url.as_deref(),
        Some("https://together.example/v1")
    );
    assert_eq!(provider("reka").api_key.as_deref(), Some("reka-token"));
    assert_eq!(
        provider("reka").base_url.as_deref(),
        Some("https://reka.example/v1")
    );
    assert_eq!(provider("bf16").api_key.as_deref(), Some("bf16-token"));
    assert_eq!(
        provider("bf16").base_url.as_deref(),
        Some("https://bf16.example/v1")
    );
}

#[test]
fn apply_env_overrides_ignores_generic_github_tokens_for_copilot() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("COPILOT_GITHUB_TOKEN");
        std::env::remove_var("GITHUB_COPILOT_TOKEN");
        std::env::set_var("GH_TOKEN", "generic-gh-token");
        std::env::set_var("GITHUB_TOKEN", "generic-github-token");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    assert!(
        !cfg.llm_providers.contains_key("copilot"),
        "generic GitHub tokens should not auto-configure the Copilot provider"
    );

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("GH_TOKEN");
        std::env::remove_var("GITHUB_TOKEN");
    }
}

#[test]
fn apply_env_overrides_slack_env_token_enables_platform_by_default() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        std::env::set_var("SLACK_BOT_TOKEN", "[REDACTED_SLACK_TOKEN]");
    }

    let mut cfg = GatewayConfig::default();
    let slack = cfg
        .platforms
        .entry("slack".to_string())
        .or_insert_with(crate::platform::PlatformConfig::default);
    slack.enabled = false;
    slack.extra.insert(
        "channel_prompts".to_string(),
        serde_json::json!({"C1":"ops"}),
    );

    apply_env_overrides(&mut cfg);

    let slack = cfg.platforms.get("slack").expect("slack config");
    assert!(slack.enabled, "env token should auto-enable slack");
    assert_eq!(slack.token.as_deref(), Some("[REDACTED_SLACK_TOKEN]"));

    unsafe {
        std::env::remove_var("SLACK_BOT_TOKEN");
    }
}

#[test]
fn apply_env_overrides_slack_env_token_respects_explicit_disable_marker() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        std::env::set_var("SLACK_BOT_TOKEN", "[REDACTED_SLACK_TOKEN]");
    }

    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.yaml");
    std::fs::write(&path, "platforms: {slack: {enabled: false}}\n").unwrap();
    let mut cfg = load_user_config_file(&path).unwrap();

    apply_env_overrides(&mut cfg);

    let slack = cfg.platforms.get("slack").expect("slack config");
    assert!(
        !slack.enabled,
        "explicitly disabled slack config must remain disabled"
    );
    assert_eq!(slack.token.as_deref(), Some("[REDACTED_SLACK_TOKEN]"));

    unsafe {
        std::env::remove_var("SLACK_BOT_TOKEN");
    }
}

#[test]
fn apply_env_overrides_respects_ignore_rules_flags() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        std::env::set_var("HERMES_IGNORE_RULES", "1");
    }
    let mut cfg = GatewayConfig::default();
    cfg.agent.skip_context_files = false;
    apply_env_overrides(&mut cfg);
    assert!(cfg.agent.skip_context_files);
    unsafe {
        std::env::remove_var("HERMES_IGNORE_RULES");
    }
}

#[test]
fn load_config_ignore_user_config_uses_defaults_when_files_exist() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = tempdir().expect("tempdir");
    let cfg_path = home.path().join("config.yaml");
    std::fs::write(&cfg_path, "max_turns: 777\n").expect("write config");
    unsafe {
        std::env::set_var("HERMES_IGNORE_USER_CONFIG", "1");
    }
    let cfg = load_config(Some(home.path().to_string_lossy().as_ref())).expect("load config");
    assert_eq!(cfg.max_turns, GatewayConfig::default().max_turns);
    unsafe {
        std::env::remove_var("HERMES_IGNORE_USER_CONFIG");
    }
}

/// A backend name this build does not know, given through TERMINAL_ENV or
/// TERMINAL_BACKEND, stops loading: the configured backend would otherwise
/// stay local, so the user's chosen isolation would run on this machine.
#[test]
fn an_unknown_terminal_backend_in_the_environment_stops_loading() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for key in ["TERMINAL_ENV", "TERMINAL_BACKEND"] {
        clear_terminal_env_bridge_vars();
        let dir = tempfile::tempdir().unwrap();
        set_test_env("HERMES_HOME", dir.path());
        set_test_env(key, "vercel_sandbox");
        let result = load_config(Some(dir.path().to_string_lossy().as_ref()));
        remove_test_env(key);
        remove_test_env("HERMES_HOME");
        // The loaded config is not printed: it can hold keys from the
        // environment.
        let Err(err) = result else {
            panic!("{key}: an unknown backend loaded as local");
        };
        let err = err.to_string();
        assert!(err.contains("`vercel_sandbox`"), "{key}: {err}");
    }
}

/// A configuration file that names a terminal backend other than local but
/// cannot be loaded stops loading: skipping it would leave the backend local,
/// so commands would run on this machine in place of the isolation chosen.
#[test]
fn a_config_file_naming_a_backend_that_cannot_load_stops_loading() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (file, text, name) in [
        ("config.yaml", "terminal:\n  backend: vercel_sandbox\n", "vercel_sandbox"),
        ("config.yaml", "terminal:\n  backend: Docker\n", "Docker"),
        ("config.yaml", "terminal:\n  backend: apptainer\n", "apptainer"),
        ("config.yaml", "terminal:\n  env_type: vercel_sandbox\n", "vercel_sandbox"),
        ("config.yaml", "terminal:\n  backend: docker\n  timeout: soon\n", "docker"),
        ("config.yaml", "terminal:\n  backend: docker\nx: 1\nx: 2\n", "docker"),
        ("cli-config.yaml", "terminal:\n  backend: vercel_sandbox\n", "vercel_sandbox"),
        ("gateway.json", r#"{"terminal": {"backend": "vercel_sandbox"}}"#, "vercel_sandbox"),
    ] {
        clear_managed_scope_test_env();
        clear_terminal_env_bridge_vars();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(file), text).unwrap();
        set_test_env("HERMES_HOME", dir.path());
        let result = load_config(Some(dir.path().to_string_lossy().as_ref()));
        clear_managed_scope_test_env();
        clear_terminal_env_bridge_vars();
        // The loaded config is not printed: it can hold keys from the
        // environment.
        let Err(err) = result else {
            panic!("{file} naming `{name}` loaded with the backend left local");
        };
        let err = err.to_string();
        assert!(err.contains(&format!("`{name}`")), "{file}: {err}");
    }
}

/// A configuration file that cannot be loaded and names no backend other
/// than local is still skipped with a warning.
#[test]
fn a_config_file_that_cannot_load_and_names_no_other_backend_is_skipped() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for text in [
        "terminal:\n  backend: local\n  timeout: soon\n",
        "max_turns: many\n",
        "terminal: [\n",
    ] {
        clear_managed_scope_test_env();
        clear_terminal_env_bridge_vars();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.yaml"), text).unwrap();
        set_test_env("HERMES_HOME", dir.path());
        let result = load_config(Some(dir.path().to_string_lossy().as_ref()));
        clear_managed_scope_test_env();
        clear_terminal_env_bridge_vars();
        assert!(
            result.is_ok_and(|config| config.terminal.backend == TerminalBackendType::Local),
            "{text:?} did not load as the local backend"
        );
    }
}

#[test]
fn load_config_reads_the_env_file_of_the_home_it_is_given() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let given = tempdir().expect("tempdir");
    let other = tempdir().expect("tempdir");
    std::fs::write(given.path().join(".env"), "R2952_DOTENV_PROBE=given\n").expect("write");
    std::fs::write(other.path().join(".env"), "R2952_DOTENV_PROBE=other\n").expect("write");
    remove_test_env("R2952_DOTENV_PROBE");
    set_test_env("HERMES_HOME", other.path());
    let loaded = load_config(Some(given.path().to_string_lossy().as_ref()));
    remove_test_env("HERMES_HOME");
    let probe = std::env::var("R2952_DOTENV_PROBE");
    remove_test_env("R2952_DOTENV_PROBE");
    loaded.expect("load config");
    assert_eq!(probe.as_deref(), Ok("given"));
}

/// Where variable names ignore case (Windows), the `.env` writer refuses a name that steers
/// the next process in any letter case, and compares names upper-cased.
#[test]
fn a_platform_whose_names_ignore_case_refuses_a_steering_name_in_any_case() {
    for name in ["path", "Ld_Preload", "git_config_key_0", "node_options"] {
        assert!(!env_name_writable_on(name, true), "{name}");
        assert!(env_name_writable_on(name, false), "{name}");
    }
    assert!(env_name_writable_on("openai_api_key", true));
    assert_eq!(env_name_key_on("Openai_Api_Key", true), "OPENAI_API_KEY");
    assert_eq!(env_name_key_on("Openai_Api_Key", false), "Openai_Api_Key");
    assert_eq!(env_name_key("PATH"), "PATH");
}

/// The variables that choose what a launch runs (the `copilot-acp` command and its arguments,
/// the `hermes` wrapper's target, the tool, cron, SLO, doctor and Matrix commands) are refused, as upstream's launch denylist refuses an
/// external-process provider's command and argument variables.
#[test]
fn a_variable_that_chooses_what_a_launch_runs_is_never_written() {
    for name in [
        "HERMES_COPILOT_ACP_COMMAND",
        "COPILOT_CLI_PATH",
        "HERMES_COPILOT_ACP_ARGS",
        "REFORMED_AGENT_BIN",
        "HERMES_WRAPPER_BIN",
        "REFORMED_AGENT_HOME",
        "HERMES_AGENT_ULTRA_HOME",
        "HERMES_CUA_DRIVER_CMD",
        "PIPER_BINARY",
        "SINGULARITY_BINARY",
        "HERMES_CRON_SCRIPT_SHELL",
        "HERMES_CRON_PYTHON",
        "PYTHON",
        "HERMES_SLO_CHECK_CMD",
        "HERMES_SLO_ROLLBACK_CMD",
        "HERMES_ELITE_GATE_CMD",
        "HERMES_MATRIX_DECRYPT_FFI_COMMAND",
        "HERMES_MATRIX_DECRYPT_FFI_ARGS",
    ] {
        assert!(!env_name_writable_on(name, false), "{name}");
        assert!(!env_name_writable_on(&name.to_ascii_lowercase(), true), "{name}");
    }
}

/// The start-up-only switch is matched as each platform compares names, and
/// the `.env` writer never writes it.
#[test]
fn the_start_up_only_switch_is_matched_in_any_case_where_names_ignore_it() {
    let key = "HERMES_REQUIRE_RECORDED_PLUGINS";
    for (name, windows, unix) in [
        (key, true, true),
        ("Hermes_Require_Recorded_Plugins", true, false),
        ("HERMES_REQUIRE_RECORDED_PLUGINS_X", false, false),
    ] {
        assert_eq!(startup_only_on(name, true), windows, "{name}");
        assert_eq!(startup_only_on(name, false), unix, "{name}");
        assert_eq!(env_name_writable_on(name, true), !windows, "{name}");
        assert_eq!(env_name_writable_on(name, false), !unix, "{name}");
    }
}

#[test]
fn dotenv_files_never_set_or_change_the_recorded_plugins_switch() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let key = "HERMES_REQUIRE_RECORDED_PLUGINS";
    let neighbour = "FAKE_SWITCH_NEIGHBOUR";
    let home = tempdir().expect("home tempdir");
    let env = home.path().join(".env");
    // The exact name, and the same name in another letter case, which Windows
    // reads as the same variable.
    for spelling in [key, "Hermes_Require_Recorded_Plugins"] {
        let reset = |value: Option<&str>| {
            // SAFETY: test process serialises env mutation via ENV_LOCK.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
                std::env::remove_var(neighbour);
            }
        };
        // Each loader path: the home `.env` (through `load_dotenv_in`), a file
        // loaded over the environment (home and managed `.env`) and one that
        // only fills gaps (project `.env`), in each direction.
        for (start, line) in [(Some("1"), "0"), (None, "1")] {
            std::fs::write(&env, format!("{spelling}={line}\n{neighbour}=set\n"))
                .expect("write env");
            reset(start);
            load_dotenv_in(home.path());
            assert_eq!(std::env::var(key).ok().as_deref(), start, "{spelling}");
            assert_eq!(std::env::var(neighbour).ok().as_deref(), Some("set"));
            for override_existing in [true, false] {
                reset(start);
                load_dotenv_file(&env, override_existing);
                assert_eq!(
                    std::env::var(key).ok().as_deref(),
                    start,
                    "{spelling} {override_existing}"
                );
            }
            reset(None);
            let values = dotenv_values_in(home.path());
            assert!(
                !values
                    .keys()
                    .any(|name| name.eq_ignore_ascii_case(key) && cfg!(windows)
                        || name == key),
                "{spelling}: {values:?}"
            );
        }
    }
    // SAFETY: test process serialises env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var(key);
        std::env::remove_var(neighbour);
        std::env::remove_var("Hermes_Require_Recorded_Plugins");
    }
}

#[test]
fn load_config_keeping_env_reads_the_home_without_loading_its_env_file() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().expect("home tempdir");
    std::fs::write(home.path().join(".env"), "KEEPING_ENV_TEST_KEY=from-file\n").expect("env");
    std::fs::write(home.path().join("config.yaml"), "model:\n  default: kept-model\n")
        .expect("config");
    set_test_env("KEEPING_ENV_TEST_KEY", "from-host");

    let config = load_config_keeping_env(Some(home.path().to_str().unwrap())).expect("config");
    assert_eq!(config.model.as_deref(), Some("kept-model"));
    assert_eq!(
        std::env::var("KEEPING_ENV_TEST_KEY").as_deref(),
        Ok("from-host")
    );
    // `load_config` still loads it, the home's file overriding the shell's value.
    load_config(Some(home.path().to_str().unwrap())).expect("config");
    assert_eq!(
        std::env::var("KEEPING_ENV_TEST_KEY").as_deref(),
        Ok("from-file")
    );
    remove_test_env("KEEPING_ENV_TEST_KEY");
}
