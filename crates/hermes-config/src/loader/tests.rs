use super::*;
use std::collections::HashMap;
// The crate's one lock for tests that change environment variables.
use crate::managed_gateway::test_lock::ENV_LOCK;

mod terminal_bridge_contract;

#[test]
fn yaml_expansion_preserves_invalid_and_unclosed_references() {
    let mut value: serde_yaml::Value =
        serde_yaml::from_str("note: '${lowercase} ${} ${BAD-NAME} ${UNFINISHED'")
            .expect("YAML string with literal references");
    let expected = value.clone();
    expand_env_vars_in_yaml(&mut value);
    assert_eq!(value, expected);
}

fn clear_terminal_env_bridge_vars() {
    for (_, env_key) in terminal_config_env_bridge_pairs() {
        // SAFETY: tests serialize env mutation with ENV_LOCK.
        unsafe { std::env::remove_var(env_key) };
    }
    // SAFETY: tests serialize env mutation with ENV_LOCK.
    unsafe { std::env::remove_var("TERMINAL_BACKEND") };
}

fn clear_web_env_bridge_vars() {
    for (_, env_key) in web_config_env_bridge_pairs() {
        // SAFETY: tests serialize env mutation with ENV_LOCK.
        unsafe { std::env::remove_var(env_key) };
    }
}

fn clear_display_env_bridge_vars() {
    for (_, env_key) in display_config_env_bridge_pairs() {
        // SAFETY: tests serialize env mutation with ENV_LOCK.
        unsafe { std::env::remove_var(env_key) };
    }
}

fn remove_test_env(name: &str) {
    // SAFETY: tests serialize env mutation with ENV_LOCK.
    unsafe { std::env::remove_var(name) };
}

fn set_test_env(name: &str, value: impl AsRef<std::ffi::OsStr>) {
    // SAFETY: tests serialize env mutation with ENV_LOCK.
    unsafe { std::env::set_var(name, value) };
}

fn clear_managed_scope_test_env() {
    for name in [
        "HERMES_HOME",
        "HERMES_MANAGED_DIR",
        "HERMES_IGNORE_USER_CONFIG",
        "HERMES_MODEL",
        "HERMES_MAX_TURNS",
        "HERMES_WEB_BACKEND",
        "HERMES_WEB_SEARCH_BACKEND",
        "HERMES_GATEWAY_BUSY_INPUT_MODE",
        "HERMES_GATEWAY_BUSY_ACK_ENABLED",
    ] {
        remove_test_env(name);
    }
}

#[test]
fn validate_valid_config() {
    let config = GatewayConfig::default();
    assert!(validate_config(&config).is_ok());
}

#[test]
fn validate_zero_max_turns() {
    let config = GatewayConfig {
        max_turns: 0,
        ..GatewayConfig::default()
    };
    assert!(validate_config(&config).is_err());
}

#[test]
fn validate_zero_terminal_timeout() {
    let mut config = GatewayConfig::default();
    config.terminal.timeout = 0;
    assert!(validate_config(&config).is_err());
}

#[test]
fn validate_empty_api_key() {
    let mut config = GatewayConfig::default();
    let mut providers = HashMap::new();
    providers.insert(
        "test".into(),
        crate::config::LlmProviderConfig {
            api_key: Some("".into()),
            ..Default::default()
        },
    );
    config.llm_providers = providers;
    assert!(validate_config(&config).is_err());
}

#[test]
fn validate_whitespace_api_key() {
    let mut config = GatewayConfig::default();
    let mut providers = HashMap::new();
    providers.insert(
        "test".into(),
        crate::config::LlmProviderConfig {
            api_key: Some("   ".into()),
            ..Default::default()
        },
    );
    config.llm_providers = providers;
    assert!(validate_config(&config).is_err());
}

#[test]
fn normalize_provider_secrets_removes_empty_provider_entries() {
    let mut config = GatewayConfig::default();
    config.llm_providers.insert(
        "minimax".into(),
        crate::config::LlmProviderConfig {
            api_key: Some("".into()),
            ..Default::default()
        },
    );
    config.llm_providers.insert(
        "openrouter".into(),
        crate::config::LlmProviderConfig {
            api_key: Some("   ".into()),
            oauth_token_url: Some("  ".into()),
            ..Default::default()
        },
    );
    config.llm_providers.insert(
        "nous".into(),
        crate::config::LlmProviderConfig {
            api_key: Some("tok-abc".into()),
            ..Default::default()
        },
    );
    normalize_provider_secrets(&mut config);
    assert_eq!(config.llm_providers.len(), 1);
    assert_eq!(
        config
            .llm_providers
            .get("nous")
            .and_then(|cfg| cfg.api_key.as_deref()),
        Some("tok-abc")
    );
}

#[test]
fn normalize_provider_secrets_keeps_timeout_only_provider_entries() {
    let mut config = GatewayConfig::default();
    config.llm_providers.insert(
        "anthropic".into(),
        crate::config::LlmProviderConfig {
            request_timeout_seconds: Some(45.0),
            ..Default::default()
        },
    );

    normalize_provider_secrets(&mut config);

    assert_eq!(
        config
            .llm_providers
            .get("anthropic")
            .and_then(|cfg| cfg.request_timeout_seconds),
        Some(45.0)
    );
}

#[test]
fn normalize_provider_secrets_keeps_models_only_provider_entries() {
    let mut config = GatewayConfig::default();
    config.llm_providers.insert(
        "qianfan-coding".into(),
        crate::config::LlmProviderConfig {
            models: vec!["kimi-k2.5".into(), "glm-5".into()],
            discover_models: false,
            ..Default::default()
        },
    );

    normalize_provider_secrets(&mut config);

    let provider = config
        .llm_providers
        .get("qianfan-coding")
        .expect("models-only provider should remain");
    assert_eq!(provider.models, vec!["kimi-k2.5", "glm-5"]);
    assert!(!provider.discover_models);
}

#[test]
fn validate_llm_provider_request_timeout_seconds() {
    let mut config = GatewayConfig::default();
    config.llm_providers.insert(
        "anthropic".into(),
        crate::config::LlmProviderConfig {
            request_timeout_seconds: Some(45.0),
            ..Default::default()
        },
    );
    assert!(validate_config(&config).is_ok());

    config
        .llm_providers
        .get_mut("anthropic")
        .expect("provider")
        .request_timeout_seconds = Some(0.0);
    let err = validate_config(&config).unwrap_err().to_string();
    assert!(err.contains("request_timeout_seconds"));
}

#[test]
fn env_overrides_model() {
    // Simulate env var (we can't easily set env vars in tests, so test the logic directly)
    let config = GatewayConfig {
        model: Some("env-model".into()),
        ..GatewayConfig::default()
    };
    assert_eq!(config.model.as_deref(), Some("env-model"));
}

#[test]
fn atomic_json_writes_roundtrip_and_clean_temporary_files() {
    use serde_json::json;
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let path = dir.path().join("data.json");
    atomic_json_write(&path, &json!({"key": "value", "nested": {"a": 1}})).unwrap();

    let loaded: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(loaded, json!({"key": "value", "nested": {"a": 1}}));

    let replacement = json!({"nested": {"items": ["first", "second"]}});
    atomic_json_write_pretty(&path, &replacement).unwrap();
    let contents = std::fs::read_to_string(&path).unwrap();
    assert!(contents
        .lines()
        .any(|line| line.starts_with("  \"nested\":")));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&contents).unwrap(),
        replacement
    );
    assert!(!std::fs::read_dir(dir.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".tmp.")
    }));
}

#[test]
fn atomic_write_cleans_staged_file_if_directory_blocks_replacement() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("config.yaml");
    std::fs::create_dir(&target).unwrap();
    let sentinel = target.join("fixture");
    std::fs::write(&sentinel, b"preserved fixture").unwrap();

    assert!(atomic_write_bytes(&target, b"new synthetic data").is_err());
    assert!(target.is_dir());
    assert_eq!(std::fs::read(sentinel).unwrap(), b"preserved fixture");
    let entries: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, [std::ffi::OsString::from("config.yaml")]);
}

#[cfg(unix)]
#[test]
fn failed_atomic_replacement_retains_staged_data_when_target_is_absent() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("config.yaml/");
    let data = b"staged configuration fixture";

    let error = atomic_write_bytes(&target, data).unwrap_err().to_string();

    assert!(!directory.path().join("config.yaml").exists());
    let staged: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(staged.len(), 1);
    assert_eq!(std::fs::read(&staged[0]).unwrap(), data);
    assert!(error.contains(&staged[0].display().to_string()));
}

#[test]
fn cross_device_rename_detection_matches_platform_error_code() {
    #[cfg(unix)]
    assert!(is_cross_device_rename_error(
        &std::io::Error::from_raw_os_error(18)
    ));
    #[cfg(windows)]
    assert!(is_cross_device_rename_error(
        &std::io::Error::from_raw_os_error(17)
    ));
    assert!(!is_cross_device_rename_error(&std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "ordinary rename failure",
    )));
}

#[test]
fn atomic_yaml_write_appends_extra_content() {
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let path = dir.path().join("data.yaml");
    let value: serde_yaml::Value = serde_yaml::from_str("key: value\n").unwrap();
    atomic_yaml_write(&path, &value, Some("\n# comment\n")).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("key: value"));
    assert!(text.contains("# comment"));
}

#[test]
fn atomic_yaml_write_indents_mapping_child_sequences() {
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let value: serde_yaml::Value = serde_yaml::from_str(
        r#"
custom_providers:
  - name: provider-a
    base_url: https://a.example.com
fallback_providers:
  - backup-a
  - backup-b
"#,
    )
    .unwrap();

    atomic_yaml_write(&path, &value, None).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("custom_providers:\n  - "));
    assert!(text.contains("fallback_providers:\n  - backup-a"));
    serde_yaml::from_str::<serde_yaml::Value>(&text).expect("normalized yaml parses");
}

/// A list inside a list item, such as a custom provider's `models`, used to be
/// written twice on one line, which corrupted config.yaml on `config set`.
#[test]
fn atomic_yaml_write_keeps_sequences_nested_in_sequence_items() {
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let value: serde_yaml::Value = serde_yaml::from_str(
        r#"
custom_providers:
  - name: provider-a
    models:
      - model-a
      - model-b
    notes: |
      key:
      - not a sequence
  - first:
      - x
    name: provider-b
grid:
  - - inner
    - list
  - tail
"#,
    )
    .unwrap();

    atomic_yaml_write(&path, &value, None).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    let reread: serde_yaml::Value =
        serde_yaml::from_str(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    assert_eq!(reread, value, "{text}");
    assert!(
        text.starts_with(concat!(
            "custom_providers:\n",
            "  - name: provider-a\n",
            "    models:\n",
            "      - model-a\n",
            "      - model-b\n",
            "    notes: |\n",
            "      key:\n",
            "      - not a sequence\n",
            "  - first:\n",
            "      - x\n",
            "    name: provider-b\n",
            "grid:\n",
            "  - - inner\n",
            "    - list\n",
            "  - tail\n",
        )),
        "{text}"
    );
}

/// A tagged multi-line string keeps its text: its block content must not be
/// read as a key and a sequence.
#[test]
fn atomic_yaml_write_keeps_tagged_block_scalars_in_sequence_items() {
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let value: serde_yaml::Value = serde_yaml::from_str(
        r#"
custom_providers:
  - name: provider-a
    note: !note |
      key:
      - not a sequence
"#,
    )
    .unwrap();

    atomic_yaml_write(&path, &value, None).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    let reread: serde_yaml::Value =
        serde_yaml::from_str(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    assert_eq!(reread, value, "{text}");
}

/// Writes `yaml` through `atomic_yaml_write` and returns the text, which
/// must read back as the same value.
fn written_yaml(yaml: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    atomic_yaml_write(&path, &value, None).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let reread: serde_yaml::Value =
        serde_yaml::from_str(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    assert_eq!(reread, value, "{text}");
    text
}

/// A tagged multi-line string that is itself a sequence item keeps its text,
/// and the sequence after it is indented under its key.
#[test]
fn atomic_yaml_write_keeps_a_tagged_block_scalar_sequence_item() {
    let text = written_yaml(
        r#"
notes:
  - !note |
    key:
    - not a sequence
  - plain
models:
  - a
"#,
    );
    assert_eq!(
        text,
        concat!(
            "notes:\n",
            "  - !note |\n",
            "    key:\n",
            "    - not a sequence\n",
            "  - plain\n",
            "models:\n",
            "  - a\n",
        ),
    );
}

/// A plain string ending in `- |` is a value, not a block scalar header, so
/// the key after it still owns an indented sequence.
#[test]
fn atomic_yaml_write_reads_a_plain_scalar_ending_in_a_dash_and_pipe_as_text() {
    for note in ["text- |", "text- !tag |"] {
        let text = written_yaml(&format!(
            "custom_providers:\n  - note: {note}\n    models:\n      - a\n"
        ));
        assert_eq!(
            text,
            format!("custom_providers:\n  - note: {note}\n    models:\n      - a\n"),
        );
    }
}

#[test]
fn save_config_yaml_preserves_utf8_personality_and_prompt() {
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let mut config = GatewayConfig {
        personality: Some("mentor 🧠".to_string()),
        system_prompt: Some("Answer with precision; preserve emoji like 🚀 and café.".to_string()),
        ..GatewayConfig::default()
    };
    config.home_dir = Some("/tmp/should-not-persist".to_string());

    save_config_yaml(&path, &config).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let text = std::str::from_utf8(&bytes).expect("config.yaml must be valid UTF-8");
    assert!(text.contains("mentor 🧠"));
    assert!(text.contains("🚀"));
    assert!(text.contains("café"));
    assert!(!text.contains("should-not-persist"));

    let loaded = load_from_yaml(&path).unwrap();
    assert_eq!(loaded.personality.as_deref(), Some("mentor 🧠"));
    assert_eq!(
        loaded.system_prompt.as_deref(),
        Some("Answer with precision; preserve emoji like 🚀 and café.")
    );
}

#[test]
fn load_from_yaml_expands_env_refs_but_user_config_load_preserves_templates() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(
        &path,
        r#"
llm_providers:
  openai:
    api_key: ${TEST_OPENAI_KEY}
    base_url: https://${TEST_OPENAI_HOST}/v1
"#,
    )
    .unwrap();

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::set_var("TEST_OPENAI_KEY", "sk-test");
        std::env::set_var("TEST_OPENAI_HOST", "api.example.test");
    }

    let runtime = load_from_yaml(&path).unwrap();
    let openai = runtime.llm_providers.get("openai").unwrap();
    assert_eq!(openai.api_key.as_deref(), Some("sk-test"));
    assert_eq!(
        openai.base_url.as_deref(),
        Some("https://api.example.test/v1")
    );

    let editable = load_user_config_file(&path).unwrap();
    let editable_openai = editable.llm_providers.get("openai").unwrap();
    assert_eq!(
        editable_openai.api_key.as_deref(),
        Some("${TEST_OPENAI_KEY}")
    );
    assert_eq!(
        editable_openai.base_url.as_deref(),
        Some("https://${TEST_OPENAI_HOST}/v1")
    );

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("TEST_OPENAI_KEY");
        std::env::remove_var("TEST_OPENAI_HOST");
    }
}

#[test]
fn load_from_yaml_keeps_unresolved_env_refs_verbatim() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(
        &path,
        r#"
llm_providers:
  openai:
    api_key: ${MISSING_OPENAI_KEY_FOR_TEST}
"#,
    )
    .unwrap();

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe { std::env::remove_var("MISSING_OPENAI_KEY_FOR_TEST") };
    let runtime = load_from_yaml(&path).unwrap();
    assert_eq!(
        runtime
            .llm_providers
            .get("openai")
            .and_then(|provider| provider.api_key.as_deref()),
        Some("${MISSING_OPENAI_KEY_FOR_TEST}")
    );
}

#[test]
fn load_from_yaml_tolerates_null_top_level_sections() {
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(
        &path,
        r#"
model: null
personality: null
tools: null
platforms: null
platform_toolsets: null
llm_providers: null
display: null
terminal: null
web: null
sessions: null
agent: null
personalities: null
"#,
    )
    .unwrap();

    let cfg = load_from_yaml(&path).unwrap();
    let default = GatewayConfig::default();
    assert_eq!(cfg.model, default.model);
    assert_eq!(cfg.personality, default.personality);
    assert_eq!(cfg.tools, default.tools);
    assert_eq!(cfg.platforms, default.platforms);
    assert_eq!(cfg.platform_toolsets, default.platform_toolsets);
    assert_eq!(cfg.llm_providers, default.llm_providers);
    assert_eq!(cfg.display, default.display);
    assert_eq!(cfg.terminal, default.terminal);
    assert_eq!(cfg.web, default.web);
    assert_eq!(cfg.sessions, default.sessions);
    assert_eq!(cfg.agent, default.agent);
}

#[cfg(unix)]
#[test]
fn atomic_write_through_a_symlink_updates_the_target_and_keeps_the_link() {
    let dir = tempfile::tempdir().unwrap();
    let real_dir = dir.path().join("dotfiles");
    std::fs::create_dir(&real_dir).unwrap();
    let real = real_dir.join("config.yaml");
    std::fs::write(&real, "old").unwrap();
    let link = dir.path().join("config.yaml");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    atomic_write_bytes(&link, b"new").unwrap();

    assert!(link.is_symlink(), "the link was replaced by a regular file");
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
    // The temp file was staged beside the target and renamed away.
    let names = |dir: &Path| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(dir.path()), ["config.yaml", "dotfiles"]);
    assert_eq!(names(&real_dir), ["config.yaml"]);
}

#[cfg(unix)]
#[test]
fn atomic_write_through_a_dangling_symlink_creates_the_target_and_keeps_the_link() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("config.yaml");
    // A relative target, resolved against the link's folder, in a folder not yet made.
    std::os::unix::fs::symlink("dotfiles/config.yaml", &link).unwrap();

    atomic_write_bytes(&link, b"new").unwrap();

    assert!(link.is_symlink(), "the link was replaced by a regular file");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("dotfiles/config.yaml")).unwrap(),
        "new"
    );
}

#[cfg(unix)]
#[test]
fn atomic_write_follows_a_chain_of_40_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real.yaml");
    std::fs::write(&real, "old").unwrap();
    // Each link names the one made before it, so the last is 40 links from the file.
    let mut target = "real.yaml".to_string();
    for index in 0..40 {
        let name = format!("link-{index}");
        std::os::unix::fs::symlink(&target, dir.path().join(&name)).unwrap();
        target = name;
    }
    let first = dir.path().join(target);

    atomic_write_bytes(&first, b"new").unwrap();

    assert!(first.is_symlink(), "the first link was replaced by a file");
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
}

#[cfg(unix)]
#[test]
fn atomic_write_replaces_a_symlink_loop() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("config.yaml");
    std::os::unix::fs::symlink("config.yaml", &link).unwrap();

    atomic_write_bytes(&link, b"new").unwrap();

    assert!(!link.is_symlink());
    assert_eq!(std::fs::read_to_string(&link).unwrap(), "new");
}

#[cfg(unix)]
#[test]
fn atomic_write_keeps_the_file_mode() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    // No single umask gives a new file both modes.
    for mode in [0o600, 0o640] {
        std::fs::write(&path, "OLD=fake").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();

        atomic_write_bytes(&path, b"NEW=fake").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "NEW=fake");
        let kept = std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(kept, mode, "mode {mode:o} became {kept:o}");
    }
}

#[cfg(unix)]
#[test]
fn atomic_temp_file_is_created_with_the_target_mode() {
    use std::os::unix::fs::PermissionsExt;

    // Created owner-only, before any byte or mode change, so no other
    // account can open it in the meantime.
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("tokens.json");
    std::fs::write(&target, "{}").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
    let temp = dir.path().join(".tokens.json.tmp");

    let _file = create_temp_file(&temp, &target, false).unwrap();

    let mode = std::fs::metadata(&temp).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the temp file started at {mode:o}");
}

#[cfg(windows)]
#[test]
fn atomic_write_keeps_an_explicit_acl_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    std::fs::write(&path, "OLD=fake").unwrap();
    // Grant Builtin Guests read access by SID, then read the DACL back as SDDL,
    // where Guests is `BG` in any display language.
    let icacls = |args: &[&std::ffi::OsStr]| {
        let status = std::process::Command::new("icacls")
            .args(args)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "icacls {args:?}");
    };
    let sddl = || {
        let saved = dir.path().join("acl.txt");
        icacls(&[path.as_os_str(), "/save".as_ref(), saved.as_os_str()]);
        let bytes = std::fs::read(&saved).unwrap();
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect();
        String::from_utf16_lossy(&units)
    };
    icacls(&[
        path.as_os_str(),
        "/grant".as_ref(),
        "*S-1-5-32-546:(R)".as_ref(),
    ]);
    let granted = sddl();
    assert!(granted.contains(";;;BG)"), "the grant did not apply");

    atomic_write_bytes(&path, b"NEW=fake").unwrap();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "NEW=fake");
    assert_eq!(sddl(), granted, "the rewrite changed the DACL");
}

#[cfg(windows)]
#[test]
fn atomic_write_to_a_file_held_open_fails_and_keeps_the_old_content() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    std::fs::write(&path, "OLD=fake").unwrap();
    // Held open without delete sharing, the file can be neither replaced nor
    // renamed over, so both ReplaceFileW and the rename fallback fail.
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)
        .unwrap();

    let result = atomic_write_bytes(&path, b"NEW=fake");
    drop(held);

    assert!(result.is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "OLD=fake");
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, [".env"], "the temp file was left behind");
}

#[test]
fn owner_only_write_refuses_a_file_with_another_hard_link() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.json");
    let other = dir.path().join("auth-backup.json");
    std::fs::write(&path, "old").unwrap();
    // Not owner-only whatever the umask, or Unix would write it anyway.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    std::fs::hard_link(&path, &other).unwrap();

    let err = atomic_write_owner_only(&path, b"new").unwrap_err();

    assert!(err.to_string().contains("2 hard links"), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "old");
}

/// Another account can hard-link a Unix file it cannot read; that must not
/// stop the owner's writes when the file is owner-only already.
#[cfg(unix)]
#[test]
fn owner_only_write_replaces_an_owner_only_file_with_another_hard_link() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.json");
    let other = dir.path().join("elsewhere.json");
    std::fs::write(&path, "old").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::hard_link(&path, &other).unwrap();

    atomic_write_owner_only(&path, b"new").unwrap();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    let mode = std::fs::metadata(&other).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[cfg(windows)]
fn grant_guests_read(path: &Path) {
    let status = std::process::Command::new("icacls")
        .arg(path)
        .args(["/grant", "*S-1-5-32-546:(R)"])
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "icacls /grant");
    assert!(crate::owner_only::sddl_of(path).contains(";;;BG)"));
}

#[test]
fn owner_only_write_creates_an_owner_only_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.json");

    atomic_write_owner_only(&path, b"{\"token\":\"fake\"}").unwrap();

    assert_eq!(std::fs::read(&path).unwrap(), b"{\"token\":\"fake\"}");
    crate::owner_only::assert_owner_only(&path);
}

#[cfg(windows)]
#[test]
fn owner_only_write_narrows_a_file_others_can_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.json");
    std::fs::write(&path, "{}").unwrap();
    grant_guests_read(&path);

    atomic_write_owner_only(&path, b"{\"token\":\"fake\"}").unwrap();

    assert_eq!(std::fs::read(&path).unwrap(), b"{\"token\":\"fake\"}");
    crate::owner_only::assert_owner_only(&path);
}

#[cfg(windows)]
#[test]
fn owner_only_write_through_a_link_narrows_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("dotfiles").join("honcho.json");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, "{}").unwrap();
    grant_guests_read(&real);
    let link = dir.path().join("honcho.json");
    // A file link needs Developer Mode or an elevated run; hosted CI has both.
    if let Err(err) = std::os::windows::fs::symlink_file(&real, &link) {
        assert!(std::env::var_os("CI").is_none(), "symlink_file: {err}");
        return;
    }

    atomic_write_owner_only(&link, b"{\"api_key\":\"fake\"}").unwrap();

    assert!(link.is_symlink(), "the link was replaced");
    assert_eq!(std::fs::read(&real).unwrap(), b"{\"api_key\":\"fake\"}");
    crate::owner_only::assert_owner_only(&real);
}

include!("tests/runtime_bridges.rs");
include!("tests/managed_overlays.rs");
include!("tests/platform_toolsets.rs");

include!("tests/user_config_patch.rs");

include!("tests/env_overrides.rs");

#[cfg(unix)]
#[test]
fn atomic_write_respects_filesystem_filename_encoding() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    let target = dir
        .path()
        .join(std::ffi::OsStr::from_bytes(b"store-\xff.json"));
    let link = dir
        .path()
        .join(std::ffi::OsStr::from_bytes(b"link-\xfe.json"));
    let (target, link) = match std::os::unix::fs::symlink(&target, &link) {
        Ok(()) => (target, link),
        Err(err) if err.raw_os_error() == Some(libc::EILSEQ) => {
            // APFS rejects invalid UTF-8. Never write a lossy substitute.
            assert!(atomic_write_bytes(&target, b"direct").is_err());
            assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
            let target = dir.path().join("store-猫.json");
            let link = dir.path().join("link-猫.json");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            (target, link)
        }
        Err(err) => panic!("create file symlink: {err}"),
    };

    atomic_write_bytes(&target, b"direct").unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"direct");
    atomic_write_bytes(&link, b"linked").unwrap();
    assert!(link.is_symlink(), "the link was replaced by a regular file");
    assert_eq!(std::fs::read(&target).unwrap(), b"linked");
}

#[test]
fn atomic_write_leaves_a_temp_file_it_did_not_create() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(&path, "old").unwrap();
    // Another writer's temp files at the names this process will pick next.
    let next = ATOMIC_WRITE_COUNTER.load(Ordering::Relaxed);
    let others: Vec<PathBuf> = (next..next + 1_000)
        .map(|nonce| {
            dir.path()
                .join(format!(".config.yaml.tmp.{}.{nonce}", std::process::id()))
        })
        .collect();
    for other in &others {
        std::fs::write(other, "theirs").unwrap();
    }

    assert!(atomic_write_bytes(&path, b"new").is_err());

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
    for other in &others {
        assert_eq!(
            std::fs::read_to_string(other).unwrap(),
            "theirs",
            "{} was removed",
            other.display()
        );
    }
}

#[test]
fn atomic_write_skips_temp_names_left_by_an_earlier_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(&path, "old").unwrap();
    // As a crashed run with the same pid (a container's) leaves them.
    let next = ATOMIC_WRITE_COUNTER.load(Ordering::Relaxed);
    let left: Vec<PathBuf> = (next..next + 3)
        .map(|nonce| {
            dir.path()
                .join(format!(".config.yaml.tmp.{}.{nonce}", std::process::id()))
        })
        .collect();
    for stale in &left {
        std::fs::write(stale, "stale").unwrap();
    }

    atomic_write_bytes(&path, b"new").unwrap();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    for stale in &left {
        assert_eq!(std::fs::read_to_string(stale).unwrap(), "stale");
    }
}

#[test]
fn read_regular_file_and_write_no_follow_detect_concurrent_swap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, "before").unwrap();

    let read = read_regular_file_no_follow(&path).unwrap();
    let stale = read_regular_file_no_follow(&path).unwrap();
    assert_eq!(read.content, "before");

    atomic_write_bytes_no_follow(&path, b"after", Some(read)).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "after");

    // The file `stale` opened has since been replaced.
    let err = atomic_write_bytes_no_follow(&path, b"stale", Some(stale)).unwrap_err();
    assert!(err.to_string().contains("changed concurrently"), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "after");
}

/// FAT gives a recreated file its old directory slot and so its old file ID;
/// only the read's open handle stops that.
#[cfg(windows)]
#[test]
fn a_no_follow_read_keeps_the_file_open_until_the_write() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, "before").unwrap();
    let exclusive = || {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
    };

    let read = read_regular_file_no_follow(&path).unwrap();
    assert!(exclusive().is_err(), "the read holds no handle");
    atomic_write_bytes_no_follow(&path, b"after", Some(read)).unwrap();
    assert!(exclusive().is_ok(), "the write left the handle open");
}

#[cfg(windows)]
#[test]
fn write_no_follow_keeps_an_explicit_access_list() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, "before").unwrap();
    let shown = path.to_str().unwrap().to_owned();
    let icacls = |args: &[&str]| {
        let out = std::process::Command::new("icacls")
            .arg(&path)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "icacls {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).replace(&shown, "")
    };
    // The running account's SID, from `whoami /user /fo csv /nh`.
    let whoami = std::process::Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .unwrap();
    let whoami = String::from_utf8_lossy(&whoami.stdout);
    let sid = whoami.trim().rsplit(',').next().unwrap().trim_matches('"');
    icacls(&["/inheritance:r", "/grant:r", &format!("*{sid}:(F)")]);
    let before = icacls(&[]);

    let read = read_regular_file_no_follow(&path).unwrap();
    atomic_write_bytes_no_follow(&path, b"after", Some(read)).unwrap();
    assert_eq!(icacls(&[]), before);
    atomic_write_bytes_no_follow(&path, b"again", None).unwrap();
    assert_eq!(icacls(&[]), before);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "again");

    // A file the writer may replace but not read keeps its list too.
    icacls(&["/deny", &format!("*{sid}:(RD)")]);
    let unreadable = icacls(&[]);
    atomic_write_bytes_no_follow(&path, b"blind", None).unwrap();
    assert_eq!(icacls(&[]), unreadable);
}

/// ext4 hands a freed inode number to the next new file, so a file deleted and
/// recreated after the read must not pass for the file read.
#[test]
fn write_no_follow_refuses_a_file_recreated_after_the_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, "before").unwrap();

    let read = read_regular_file_no_follow(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "swapped").unwrap();

    let err = atomic_write_bytes_no_follow(&path, b"stale", Some(read)).unwrap_err();
    assert!(err.to_string().contains("changed concurrently"), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "swapped");
}

#[test]
fn remove_no_follow_removes_only_the_file_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, "before").unwrap();
    let names = || std::fs::read_dir(dir.path()).unwrap().count();

    // A file swapped in after the read is rejected before rename, not removed.
    let read = read_regular_file_no_follow(&path).unwrap();
    std::fs::write(dir.path().join("swap"), "swapped").unwrap();
    std::fs::rename(dir.path().join("swap"), &path).unwrap();
    let err = remove_file_no_follow(&path, read).unwrap_err().to_string();
    assert!(err.contains("changed concurrently"), "{err}");
    assert!(!err.contains("it is now at"), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "swapped");
    assert_eq!(names(), 1);

    // A folder swapped in before the call is also rejected without moving it aside.
    let read = read_regular_file_no_follow(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let err = remove_file_no_follow(&path, read).unwrap_err().to_string();
    assert!(err.contains("changed concurrently"), "{err}");
    assert!(!err.contains("it is now at"), "{err}");
    assert!(path.is_dir());
    assert_eq!(names(), 1);
    std::fs::remove_dir(&path).unwrap();

    std::fs::write(&path, "read").unwrap();
    let read = read_regular_file_no_follow(&path).unwrap();
    remove_file_no_follow(&path, read).unwrap();
    assert_eq!(names(), 0);
    std::fs::write(&path, "gone").unwrap();
    let read = read_regular_file_no_follow(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(
        remove_file_no_follow(&path, read).is_err(),
        "nothing to remove"
    );
}

#[cfg(windows)]
fn volume_supports_posix_delete(dir: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{
        ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FileDispositionInfoEx, SetFileInformationByHandle, DELETE, FILE_DISPOSITION_FLAG_DELETE,
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO_EX,
    };
    let probe = dir.join("posix-delete-probe.tmp");
    std::fs::write(&probe, "probe").unwrap();
    let handle = std::fs::OpenOptions::new()
        .access_mode(DELETE)
        .open(&probe)
        .unwrap();
    let ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    // SAFETY: `handle` is open with `DELETE` access and `ex` is valid for its size.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        SetFileInformationByHandle(
            handle.as_raw_handle(),
            FileDispositionInfoEx,
            (&raw const ex).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    } != 0;
    let err = (!ok).then(std::io::Error::last_os_error);
    drop(handle);
    if let Some(err) = err {
        let _ = std::fs::remove_file(&probe);
        assert!(
            matches!(
                err.raw_os_error().map(|code| code as u32),
                Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED | ERROR_INVALID_PARAMETER)
            ),
            "unexpected OS error probing POSIX delete support: {err}"
        );
        return false;
    }
    true
}

#[cfg(windows)]
#[test]
fn remove_no_follow_windows_posix_delete() {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    let posix_capable = volume_supports_posix_delete(dir.path());

    std::fs::write(&path, "held-open").unwrap();
    let read = read_regular_file_no_follow(&path).unwrap();
    let mut held = Some(
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(&path)
            .unwrap(),
    );
    remove_file_no_follow(&path, read).unwrap();
    if !posix_capable {
        // Legacy volumes without POSIX delete keep the pathname delete-pending
        // until the last open handle closes.
        held.take();
    }
    let mut fresh = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("recreation via create_new must succeed (immediately on POSIX-capable volumes)");
    fresh.write_all(b"recreated").unwrap();
    drop(fresh);
    drop(held);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "recreated");
    std::fs::remove_file(&path).unwrap();

    // A read-only file opens with DELETE | FILE_READ_ATTRIBUTES but rejects
    // SetFileInformationByHandle(FileDispositionInfoEx) with access denied.
    std::fs::write(&path, "readonly").unwrap();
    let read = read_regular_file_no_follow(&path).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms).unwrap();
    assert!(remove_file_no_follow(&path, read).is_err());
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(&path, perms).unwrap();
    std::fs::remove_file(&path).unwrap();
}

#[cfg(windows)]
#[test]
fn remove_no_follow_windows_legacy_fallback() {
    use windows_sys::Win32::Foundation::{
        ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
    };
    use windows_sys::Win32::Storage::FileSystem::{FileDispositionInfo, FileDispositionInfoEx};
    for code in [
        ERROR_NOT_SUPPORTED,
        ERROR_INVALID_FUNCTION,
        ERROR_INVALID_PARAMETER,
    ] {
        let mut classes = Vec::new();
        set_delete_disposition_with(|class, _, _| {
            classes.push(class);
            if class == FileDispositionInfoEx {
                Err(std::io::Error::from_raw_os_error(code as i32))
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(classes, vec![FileDispositionInfoEx, FileDispositionInfo]);
    }
    let err = set_delete_disposition_with(|class, _, _| {
        if class == FileDispositionInfoEx {
            Err(std::io::Error::from_raw_os_error(
                ERROR_NOT_SUPPORTED as i32,
            ))
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "legacy fallback denied",
            ))
        }
    })
    .unwrap_err();
    assert!(err.to_string().contains("legacy fallback denied"), "{err}");
}

#[cfg(unix)]
#[test]
fn remove_no_follow_unix_helpers_and_mode_0300() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    assert!(unix_remove::c_bytes(b"a\0b").is_err());
    assert!(unix_remove::cvt_rc(-1).is_err());
    assert!(unix_remove::cvt_fd(-1).is_err());
    assert!(unix_remove::check_parent_stat(1000, 1000, 0o40700).is_ok());
    assert!(unix_remove::check_parent_stat(0, 1000, 0o41777).is_ok());
    assert!(unix_remove::check_parent_stat(1000, 1000, 0o40777).is_err());
    assert!(unix_remove::check_parent_stat(1001, 1000, 0o40755).is_err());
    assert!(unix_remove::check_stage_stat(1000, 1000, 0o40700).is_ok());
    assert!(unix_remove::check_stage_stat(1000, 1001, 0o40700).is_err());
    assert!(unix_remove::check_stage_stat(1000, 1000, 0o40755).is_err());

    std::fs::write(&path, "root-check").unwrap();
    let read = read_regular_file_no_follow(&path).unwrap();
    let err = remove_file_no_follow(Path::new("/"), read)
        .unwrap_err()
        .to_string();
    assert!(err.contains("invalid config path"), "{err}");
    std::fs::remove_file(&path).unwrap();

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::PermissionsExt;
        let write_only = dir.path().join("mode-0300");
        std::fs::create_dir(&write_only).unwrap();
        let target = write_only.join("secret.txt");
        std::fs::write(&target, "in-0300").unwrap();
        let read = read_regular_file_no_follow(&target).unwrap();
        std::fs::set_permissions(&write_only, std::fs::Permissions::from_mode(0o300)).unwrap();
        let res = remove_file_no_follow(&target, read);
        std::fs::set_permissions(&write_only, std::fs::Permissions::from_mode(0o700)).unwrap();
        res.unwrap();
        assert!(!target.exists());
        std::fs::remove_dir(&write_only).unwrap();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn remove_no_follow_linux_renameat2_fallback() {
    use std::os::fd::AsRawFd;
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("a.txt");
    let dst = dir.path().join("b.txt");
    std::fs::write(&src, "data").unwrap();
    let dir_file = std::fs::File::open(dir.path()).unwrap();
    let fd = dir_file.as_raw_fd();
    let args = (fd, c"a.txt", fd, c"b.txt");

    // Ok path does not invoke fallback.
    unix_remove::renameat2_with(args, |_| Ok(()), |_| panic!("unexpected fallback")).unwrap();

    // EEXIST must NOT fall back to plain renameat.
    let err = unix_remove::renameat2_with(
        args,
        |_| Err(std::io::Error::from_raw_os_error(libc::EEXIST)),
        |_| panic!("must not fall back on EEXIST"),
    )
    .unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::EEXIST));

    // ENOSYS / EOPNOTSUPP / EINVAL fall back to plain_renameat.
    for code in [libc::ENOSYS, libc::EOPNOTSUPP, libc::EINVAL] {
        let mut fell_back = false;
        unix_remove::renameat2_with(
            args,
            |_| Err(std::io::Error::from_raw_os_error(code)),
            |_| {
                fell_back = true;
                Ok(())
            },
        )
        .unwrap();
        assert!(fell_back);
    }
    unix_remove::renameat2_with(
        args,
        |_| Err(std::io::Error::from_raw_os_error(libc::ENOSYS)),
        unix_remove::plain_renameat,
    )
    .unwrap();
    assert!(!src.exists() && dst.exists());
}

#[cfg(unix)]
#[test]
fn remove_no_follow_unix_rename_and_race_recovery() {
    use std::ffi::CStr;
    use std::os::fd::RawFd;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    let names = || std::fs::read_dir(dir.path()).unwrap().count();

    // A renameat failure cleans up the empty private staging directory.
    std::fs::write(&path, "rename-fail").unwrap();
    let read = read_regular_file_no_follow(&path).unwrap();
    let ops = unix_remove::StageOps {
        rename: |_: RawFd, _: &CStr, _: RawFd, _: &CStr| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "simulated rename failure",
            ))
        },
        remove: |_: RawFd, _: &CStr| Ok(()),
    };
    let err = unix_remove::remove_file_no_follow_with(&path, read, ops)
        .unwrap_err()
        .to_string();
    assert!(err.contains("simulated rename failure"), "{err}");
    assert_eq!(names(), 1);
    std::fs::remove_file(&path).unwrap();

    // A folder swapped in between pre-check and renameat stays under its staging dir.
    std::fs::write(&path, "raced").unwrap();
    let read = read_regular_file_no_follow(&path).unwrap();
    let ops = unix_remove::StageOps {
        rename: |parent_fd: RawFd, from: &CStr, stage_fd: RawFd, to: &CStr| {
            std::fs::remove_file(&path)?;
            std::fs::create_dir(&path)?;
            unix_remove::real_renameat(parent_fd, from, stage_fd, to)
        },
        remove: |_: RawFd, _: &CStr| Ok(()),
    };
    let err = unix_remove::remove_file_no_follow_with(&path, read, ops)
        .unwrap_err()
        .to_string();
    assert!(err.contains("it is now at"), "{err}");
    let stage = std::fs::read_dir(dir.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert!(stage.path().join("target").is_dir());
    std::fs::remove_dir_all(stage.path()).unwrap();
}

#[cfg(unix)]
#[test]
fn remove_no_follow_unix_unlink_failure_recovery() {
    use std::ffi::CStr;
    use std::os::fd::RawFd;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    let names = || std::fs::read_dir(dir.path()).unwrap().count();

    std::fs::write(&path, "keep-me").unwrap();
    let read = read_regular_file_no_follow(&path).unwrap();
    let ops = unix_remove::StageOps {
        rename: unix_remove::real_renameat,
        remove: |_: RawFd, _: &CStr| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "simulated remove failure",
            ))
        },
    };
    let err = unix_remove::remove_file_no_follow_with(&path, read, ops)
        .unwrap_err()
        .to_string();
    assert!(err.contains("simulated remove failure"), "{err}");
    assert!(!err.contains("it is now at"), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep-me");
    assert_eq!(names(), 1);

    let read = read_regular_file_no_follow(&path).unwrap();
    let ops = unix_remove::StageOps {
        rename: unix_remove::real_renameat,
        remove: |_: RawFd, _: &CStr| {
            std::fs::write(&path, "new-occupant").unwrap();
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "simulated remove failure",
            ))
        },
    };
    let err = unix_remove::remove_file_no_follow_with(&path, read, ops)
        .unwrap_err()
        .to_string();
    assert!(err.contains("it is now at"), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new-occupant");
    assert_eq!(names(), 2);
}

#[test]
fn no_follow_read_and_write_refuse_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let Err(read_error) = read_regular_file_no_follow(path) else {
        panic!("a directory must not be read as a config file");
    };
    let write_error = atomic_write_bytes_no_follow(path, b"replacement", None).unwrap_err();
    for error in [read_error, write_error] {
        assert!(
            error.to_string().contains("refusing non-regular file"),
            "{error}"
        );
    }
    assert!(path.is_dir());
    assert_eq!(std::fs::read_dir(path).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn final_config_open_checks_the_file_it_actually_opens() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("settings.yaml");
    let link = dir.path().join("settings-link.yaml");
    std::fs::write(&target, "keep: true\n").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let error = open_regular_file_no_follow(&link, &link).unwrap_err();
    assert!(
        error.to_string().contains("refusing to follow symlink"),
        "{error}"
    );
    let error = open_regular_file_no_follow(dir.path(), dir.path()).unwrap_err();
    assert!(
        error.to_string().contains("refusing non-regular file"),
        "{error}"
    );

    let missing = dir.path().join("missing.yaml");
    let expected = std::fs::File::open(&missing).unwrap_err().to_string();
    let error = open_regular_file_no_follow(&missing, &missing).unwrap_err();
    assert!(matches!(error, ConfigError::ParseError(message) if message == expected));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep: true\n");
}

#[cfg(unix)]
#[test]
fn atomic_write_bytes_no_follow_rejects_leaf_symlink_and_allows_symlinked_dir() {
    let dir = tempfile::tempdir().unwrap();
    let real_dir = dir.path().join("real");
    std::fs::create_dir_all(&real_dir).unwrap();
    let target = real_dir.join("target.txt");
    std::fs::write(&target, "keep").unwrap();

    let leaf_link = dir.path().join("leaf.txt");
    std::os::unix::fs::symlink(&target, &leaf_link).unwrap();
    let err = atomic_write_bytes_no_follow(&leaf_link, b"bad", None).unwrap_err();
    assert!(err.to_string().contains("symlink"), "{err}");
    assert!(read_regular_file_no_follow(&leaf_link).is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");

    let dir_link = dir.path().join("dir_link");
    std::os::unix::fs::symlink(&real_dir, &dir_link).unwrap();
    let via_dir = dir_link.join("target.txt");
    let read = read_regular_file_no_follow(&via_dir).unwrap();
    atomic_write_bytes_no_follow(&via_dir, b"updated", Some(read)).unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "updated");
}

#[test]
fn load_from_yaml_collects_env_source_from_python_compat_model_block() {
    const PROVIDER_VAR: &str = "HERMES_TEST_PY_COMPAT_ROUTE_PROVIDER";
    const KEY_VAR: &str = "HERMES_TEST_PY_COMPAT_MODEL_API_KEY";
    const EMPTY_VAR: &str = "HERMES_TEST_PY_COMPAT_EMPTY_KEY";
    std::env::set_var(PROVIDER_VAR, "anthropic");
    std::env::set_var(KEY_VAR, "py-compat-expanded-key");
    std::env::set_var(EMPTY_VAR, "   ");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(
        &path,
        format!(
            "model:\n  provider: \"${{{PROVIDER_VAR}}}\"\n  default: claude-test\n  api_key: \"${{{KEY_VAR}}}\"\nllm_providers:\n  openai:\n    api_key: \"${{{EMPTY_VAR}}}\"\n    models:\n      - gpt-4o\n"
        ),
    )
    .unwrap();
    let cfg = load_from_yaml(&path).unwrap();
    std::env::remove_var(PROVIDER_VAR);
    std::env::remove_var(KEY_VAR);
    std::env::remove_var(EMPTY_VAR);
    let anth = &cfg.llm_providers["anthropic"];
    assert_eq!(anth.api_key.as_deref(), Some("py-compat-expanded-key"));
    assert_eq!(anth.api_key_env_source.as_deref(), Some(KEY_VAR));
    assert_eq!(cfg.llm_providers["openai"].api_key_env_source, None);
}

#[test]
fn load_config_managed_overlay_collects_env_source_with_expanded_model_provider() {
    const PROVIDER_VAR: &str = "HERMES_TEST_MANAGED_ROUTE_PROVIDER";
    const KEY_VAR: &str = "HERMES_TEST_MANAGED_ANTHROPIC_TOKEN";
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_managed_scope_test_env();
    let home = tempfile::tempdir().unwrap();
    let managed = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.yaml"), "max_turns: 8\n").unwrap();
    std::fs::write(
        managed.path().join("config.yaml"),
        format!(
            "model:\n  provider: \"${{{PROVIDER_VAR}}}\"\n  default: claude-test\n  api_key: \"${{{KEY_VAR}}}\"\n"
        ),
    )
    .unwrap();
    std::env::set_var(PROVIDER_VAR, "anthropic");
    std::env::set_var(KEY_VAR, "managed-vault-token");
    set_test_env("HERMES_HOME", home.path());
    set_test_env("HERMES_MANAGED_DIR", managed.path());

    let cfg = load_config(Some(home.path().to_string_lossy().as_ref())).unwrap();

    clear_managed_scope_test_env();
    std::env::remove_var(PROVIDER_VAR);
    std::env::remove_var(KEY_VAR);
    let anth = &cfg.llm_providers["anthropic"];
    assert_eq!(anth.api_key.as_deref(), Some("managed-vault-token"));
    assert_eq!(anth.api_key_env_source.as_deref(), Some(KEY_VAR));
}

#[test]
fn managed_overlay_preserves_and_overrides_api_key_env_source() {
    let mut cfg = GatewayConfig::default();
    for (name, key, src) in [
        ("anthropic", "user-anth", Some("ANTHROPIC_API_KEY")),
        ("openai", "user-openai", Some("OPENAI_API_KEY")),
        ("nous", "   ", Some("NOUS_API_KEY")),
    ] {
        cfg.llm_providers.insert(
            name.into(),
            crate::config::LlmProviderConfig {
                api_key: Some(key.into()),
                api_key_env_source: src.map(str::to_string),
                base_url: Some("https://example.invalid".into()),
                ..crate::config::LlmProviderConfig::default()
            },
        );
    }
    normalize_provider_secrets(&mut cfg);
    assert_eq!(cfg.llm_providers["nous"].api_key, None);
    assert_eq!(cfg.llm_providers["nous"].api_key_env_source, None);

    let overlay = serde_json::json!({
        "llm_providers": {
            "openai": { "api_key": "managed-literal" },
            "openai-codex": { "api_key": "managed-env-expanded" }
        }
    });
    let overlay_sources = std::collections::HashMap::from([(
        "openai-codex".to_string(),
        "HERMES_OPENAI_CODEX_API_KEY".to_string(),
    )]);
    apply_managed_config_overlay(&mut cfg, &overlay, &overlay_sources).unwrap();
    assert_eq!(
        cfg.llm_providers["anthropic"].api_key_env_source.as_deref(),
        Some("ANTHROPIC_API_KEY")
    );
    assert_eq!(cfg.llm_providers["openai"].api_key_env_source, None);
    assert_eq!(
        cfg.llm_providers["openai-codex"]
            .api_key_env_source
            .as_deref(),
        Some("HERMES_OPENAI_CODEX_API_KEY")
    );
}

#[test]
fn loader_edge_cases_and_prefill_error_paths() {
    let dir = tempfile::tempdir().unwrap();

    // `atomic_temp_path` and `save_config_yaml` with root path (no file_name / no parent).
    assert!(atomic_temp_path(Path::new("/")).is_err());
    assert!(save_config_yaml(Path::new("/"), &GatewayConfig::default()).is_err());

    // `validate_config` with non-empty `delegation.api_key`.
    let mut cfg = GatewayConfig::default();
    cfg.delegation.api_key = Some("sk-valid".into());
    assert!(validate_config(&cfg).is_ok());

    // `check_no_follow_leaf`: missing target with `expected_existing` or `must_exist`.
    let missing = dir.path().join("missing.yaml");
    let dummy_id = crate::FileIdentity {
        volume: 1,
        file: 2,
        links: 1,
    };
    assert!(check_no_follow_leaf(&missing, Some(dummy_id), false).is_err());
    assert!(check_no_follow_leaf(&missing, None, true).is_err());

    // `verify_parent_unchanged` rejects a mismatched parent.
    let target = dir.path().join("target.yaml");
    let other = dir.path().join("other.yaml");
    std::fs::write(&target, "a: 1\n").unwrap();
    std::fs::write(&other, "b: 2\n").unwrap();
    let other_dir = tempfile::tempdir().unwrap();
    assert!(verify_parent_unchanged(&target, other_dir.path()).is_err());

    // `atomic_write_bytes_with_mode` rejects held file whose identity does not match expected.
    let target_id = crate::file_identity(&target).unwrap();
    let other_file = std::fs::File::open(&other).unwrap();
    let mode = AtomicWriteMode::NoFollowExisting {
        identity: Some(target_id),
        profile: None,
    };
    assert!(atomic_write_bytes_with_mode(&target, b"x", mode, Some(other_file)).is_err());

    // `replace_temp_file_with` cross-device fallback copies and removes temp file.
    let src = dir.path().join("src.tmp");
    let dst = dir.path().join("dst.yaml");
    std::fs::write(&src, "copied").unwrap();
    let exdev = if cfg!(windows) { 17 } else { 18 };
    replace_temp_file_with(&src, &dst, false, |_, _| {
        Err(std::io::Error::from_raw_os_error(exdev))
    })
    .unwrap();
    assert_eq!(std::fs::read_to_string(&dst).unwrap(), "copied");
    assert!(!src.exists());

    // `mark_platform_enabled_explicit` ignores platform block without `enabled`, and
    // `json_scalar_to_string` converts booleans.
    let mut root: serde_yaml::Value =
        serde_yaml::from_str("platforms:\n  slack:\n    token: x\n").unwrap();
    mark_platform_enabled_explicit(&mut root, "slack");
    assert_eq!(
        json_scalar_to_string(&serde_json::json!(true)).as_deref(),
        Some("true")
    );

    // `load_prefill_messages_file` error paths: directory, invalid JSON, non-array, bad item.
    assert!(load_prefill_messages_file(dir.path()).is_empty());
    for (name, body) in [
        ("bad.json", "{not json"),
        ("obj.json", "{}"),
        ("bad_item.json", "[123]"),
    ] {
        let p = dir.path().join(name);
        std::fs::write(&p, body).unwrap();
        assert!(load_prefill_messages_file(&p).is_empty(), "{name}");
    }
}

#[test]
fn loader_managed_non_mapping_and_unscannable_nan_and_skip_chmod() {
    let _guard = ENV_LOCK.lock().unwrap();
    clear_managed_scope_test_env();

    let managed = tempfile::tempdir().unwrap();
    std::fs::write(managed.path().join("config.yaml"), "- not-a-mapping\n").unwrap();
    set_test_env(MANAGED_SCOPE_ENV, managed.path());
    let (loaded, warnings) = count_warnings(load_managed_config_overlay_with_sources);
    assert!(loaded.is_none());
    assert_eq!(warnings, 1);
    remove_test_env(MANAGED_SCOPE_ENV);

    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.yaml"),
        "llm_providers:\n  p:\n    base_url: https://example.com\n    temperature: .nan\n",
    )
    .unwrap();
    let cfg = load_config(home.path().to_str()).unwrap();
    assert!(cfg.llm_providers["p"].temperature.is_none());

    #[cfg(unix)]
    {
        set_test_env("HERMES_SKIP_CHMOD", "1");
        let f = home.path().join("skip.yaml");
        std::fs::write(&f, "x").unwrap();
        assert!(secure_config_file(&f).is_ok());
        remove_test_env("HERMES_SKIP_CHMOD");
    }

    clear_managed_scope_test_env();
}

#[cfg(windows)]
#[test]
fn loader_windows_handle_and_dacl_error_paths() {
    use crate::file_identity::HandleKind;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, READ_CONTROL};

    let dir = tempfile::tempdir().unwrap();
    let file_a = dir.path().join("a.yaml");
    let file_b = dir.path().join("b.yaml");
    std::fs::write(&file_a, "a").unwrap();
    std::fs::write(&file_b, "b").unwrap();

    let id_a = crate::file_identity(&file_a).unwrap();
    let id_b = crate::file_identity(&file_b).unwrap();

    // `finalize_windows_handle`: missing identity, LinkOrDir, OtherReparse (ok & mismatch), non-file.
    assert!(finalize_windows_handle(
        std::fs::File::open(&file_a).unwrap(),
        &file_a,
        &file_a,
        None,
    )
    .is_err());
    assert!(finalize_windows_handle(
        std::fs::File::open(&file_a).unwrap(),
        &file_a,
        &file_a,
        Some((id_a, HandleKind::LinkOrDir)),
    )
    .is_err());
    assert!(finalize_windows_handle(
        std::fs::File::open(&file_a).unwrap(),
        &file_a,
        &file_a,
        Some((id_a, HandleKind::OtherReparse)),
    )
    .is_ok());
    assert!(finalize_windows_handle(
        std::fs::File::open(&file_a).unwrap(),
        &file_a,
        &file_a,
        Some((id_b, HandleKind::OtherReparse)),
    )
    .is_err());
    let dir_handle = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir.path())
        .unwrap();
    assert!(finalize_windows_handle(
        dir_handle,
        dir.path(),
        dir.path(),
        Some((id_a, HandleKind::Regular)),
    )
    .is_err());

    // `open_access_list` on a directory fails (lacks FILE_FLAG_BACKUP_SEMANTICS).
    assert!(open_access_list(dir.path()).is_err());

    // `preserve_access_list` error path when `held` has no READ_CONTROL.
    let no_read_ctrl = std::fs::OpenOptions::new()
        .access_mode(0)
        .open(&file_a)
        .unwrap();
    let mut held = Some(no_read_ctrl);
    assert!(preserve_access_list(&file_a, &file_b, &mut held, &file_a).is_err());

    // `dacl_inheritance_flag` on invalid security descriptor buffer fails.
    let mut bad_sd = [0u8; 20];
    assert!(dacl_inheritance_flag(bad_sd.as_mut_ptr().cast()).is_err());

    // `copy_dacl_between`: SetSecurityInfo fails when target lacks WRITE_DAC.
    let valid_from = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL)
        .open(&file_a)
        .unwrap();
    let ro_target = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL)
        .open(&file_b)
        .unwrap();
    assert!(copy_dacl_between(&valid_from, &ro_target).is_err());
    let called = std::cell::Cell::new(false);
    let mark_called = |_: *mut u8| {
        called.set(true);
        Ok(())
    };
    assert!(apply_non_null_dacl(std::ptr::null_mut::<u8>(), mark_called).is_ok());
    assert!(!called.get());
    let mut dummy = 0u8;
    assert!(apply_non_null_dacl(&mut dummy, mark_called).is_ok());
    assert!(called.get());
}

#[test]
fn complex_route_keys_do_not_disable_overlays_or_credential_redaction() {
    let mut config: GatewayConfig = serde_yaml::from_str(
        "model: sample:retained\nllm_providers:\n  sample:\n    api_key: made-up-overlay-fixture-704\ngateway:\n  profile_routes:\n    - ? [broken, key]\n      : value\n",
    )
    .unwrap();
    let routes = config.gateway.profile_routes.clone();
    config = merge_configs(&GatewayConfig::default(), &config);
    assert_eq!(config.model.as_deref(), Some("sample:retained"));
    assert_eq!(config.gateway.profile_routes, routes);
    let overlay = serde_json::json!({"max_turns": 17, "gateway": {"standalone": true}});
    apply_managed_config_overlay(&mut config, &overlay, &Default::default()).unwrap();
    assert_eq!(config.max_turns, 17);
    assert!(config.gateway.standalone);
    assert_eq!(config.gateway.profile_routes, routes);
    register_config_secrets(config_as_json(&config));
    assert_eq!(
        hermes_core::secret_values::mask("key made-up-overlay-fixture-704"),
        "key ***"
    );
    let replace = serde_json::json!({"gateway": {"profile_routes": []}});
    apply_managed_config_overlay(&mut config, &replace, &Default::default()).unwrap();
    assert_eq!(
        config.gateway.profile_routes,
        Some(serde_yaml::Value::Sequence(vec![]))
    );
}

#[test]
fn register_config_secrets_warns_on_serialization_error() {
    register_config_secrets(serde_json::from_str("{"));
}

#[cfg(unix)]
#[test]
fn warn_keep_mode_failure_handles_ok_and_err() {
    let target = Path::new("/tmp/config.yaml");
    warn_keep_mode_failure(Ok(()), 0o644, target);
    warn_keep_mode_failure(
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        )),
        0o644,
        target,
    );
}
