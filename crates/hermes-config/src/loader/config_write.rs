/// Replace the whole document with `GatewayConfig`, omitting `home_dir`.
/// For read-modify-write operations use [`UserConfigEdit`] to preserve unknown
/// fields and detect another writer between reading and saving.
pub fn save_config_yaml(path: &Path, config: &GatewayConfig) -> Result<(), ConfigError> {
    let mut to_save = config.clone();
    to_save.home_dir = None;
    let yaml = serde_yaml::to_string(&to_save)
        .map(|yaml| normalize_yaml_sequence_indent(&yaml))
        .map_err(yaml_to_config_error)?;
    // The file may have changed since this typed configuration was loaded.
    let (update, _) = config_update::Update::open(path)?;
    update.replace(Some(&yaml))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigSetResult {
    pub config_path: Option<PathBuf>,
    pub env_path: Option<PathBuf>,
    pub env_key: Option<String>,
    pub config_key: Option<String>,
}

impl ConfigSetResult {
    pub fn wrote_config(&self) -> bool {
        self.config_path.is_some()
    }

    pub fn wrote_env(&self) -> bool {
        self.env_path.is_some()
    }
}

const EXPLICIT_ENV_CONFIG_KEYS: &[&str] = &[
    "OPENROUTER_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "WANDB_API_KEY",
    "TINKER_API_KEY",
    "HONCHO_API_KEY",
    "FIRECRAWL_API_KEY",
    "BROWSERBASE_API_KEY",
    "FAL_KEY",
    "SUDO_PASSWORD",
    "GITHUB_TOKEN",
    "TELEGRAM_BOT_TOKEN",
    "DISCORD_BOT_TOKEN",
    "SLACK_BOT_TOKEN",
    "SLACK_APP_TOKEN",
];

/// Python-compatible `hermes config set` persistence.
///
/// Secret-like all-caps keys are written to `$HERMES_HOME/.env`; normal dotted
/// keys are patched into `config.yaml` as raw YAML so list indices and future
/// upstream keys survive round-trips instead of being dropped by the typed
/// `GatewayConfig` serializer.
pub fn set_user_config_value(
    home_dir: &Path,
    key: &str,
    value: &str,
) -> Result<ConfigSetResult, ConfigError> {
    let key = key.trim();
    if key.is_empty() {
        return Err(ConfigError::ValidationError(
            "config key must not be empty".to_string(),
        ));
    }

    let config_path = home_dir.join("config.yaml");
    let env_path = home_dir.join(".env");
    let bridge_env_key = config_env_bridge_key(key);
    let mut env_key = config_key_routes_to_env(key).or_else(|| bridge_env_key.clone());
    let writes_config = bridge_env_key.is_some() || env_key.is_none();
    if let Some(env_key) = env_key.as_deref().filter(|k| !env_name_writable(k)) {
        return Err(ConfigError::ValidationError(format!(
            "{env_key:?} cannot be written to .env: it is not a variable name or it steers the \
             next process"
        )));
    }

    let mut result = ConfigSetResult {
        config_path: None,
        env_path: None,
        env_key: None,
        config_key: None,
    };

    if writes_config {
        let (update, mut root) = config_update::Update::open(&config_path)?;
        // Only the nested setting is bridged. A literal top-level key with
        // the same spelling must not change the terminal, web or display.
        if key.contains('.') && root.get(key).is_some() {
            env_key = None;
        }
        // A profile that does not validate yet has no routes to compare.
        let before = validate_user_config_value(&root).ok();
        let changed = config_path::set_yaml_path(&mut root, key, scalar_yaml_value(value))?;
        if let (Some(before), true) = (before, changed) {
            let after = validate_user_config_value(&root)?;
            config_update::check_provider_routes(&before, &after).map_err(|_| {
                ConfigError::ValidationError(format!(
                    "{key} would send a saved provider credential to another destination; \
                     remove the credential from {} first, then set the key again",
                    config_path.display()
                ))
            })?;
        }
        update.save(&root, changed)?;
        // The change may be `display.language`.
        crate::i18n::reset_language_cache(home_dir);
        result.config_path = Some(config_path);
        result.config_key = Some(key.to_string());
    }

    if let Some(env_key) = env_key {
        save_env_key_value(&env_path, &env_key, value)?;
        // SAFETY: config writes run on the foreground CLI path.
        unsafe { std::env::set_var(&env_key, value) };
        result.env_path = Some(env_path);
        result.env_key = Some(env_key);
    }

    Ok(result)
}

fn canonical_env_key(key: &str) -> String {
    key.trim().replace(['.', '-'], "_").to_ascii_uppercase()
}

fn config_key_routes_to_env(key: &str) -> Option<String> {
    if key.contains('.') {
        return None;
    }
    let canonical = canonical_env_key(key);
    if EXPLICIT_ENV_CONFIG_KEYS.contains(&canonical.as_str())
        || canonical.ends_with("_API_KEY")
        || canonical.ends_with("_TOKEN")
        || canonical.starts_with("TERMINAL_SSH_")
    {
        Some(canonical)
    } else {
        None
    }
}

pub fn terminal_config_env_bridge_pairs() -> &'static [(&'static str, &'static str)] {
    &[
        ("backend", "TERMINAL_ENV"),
        ("env_type", "TERMINAL_ENV"),
        ("workdir", "TERMINAL_CWD"),
        ("cwd", "TERMINAL_CWD"),
        ("timeout", "TERMINAL_TIMEOUT"),
        ("max_output_size", "TERMINAL_MAX_OUTPUT_SIZE"),
        ("docker_container_id", "TERMINAL_DOCKER_CONTAINER_ID"),
        ("docker_image", "TERMINAL_DOCKER_IMAGE"),
        (
            "docker_mount_cwd_to_workspace",
            "TERMINAL_DOCKER_MOUNT_CWD_TO_WORKSPACE",
        ),
        (
            "docker_run_as_host_user",
            "TERMINAL_DOCKER_RUN_AS_HOST_USER",
        ),
        ("container_cpu", "TERMINAL_CONTAINER_CPU"),
        ("container_memory", "TERMINAL_CONTAINER_MEMORY"),
        ("container_disk", "TERMINAL_CONTAINER_DISK"),
        ("container_persistent", "TERMINAL_CONTAINER_PERSISTENT"),
        ("docker_env", "TERMINAL_DOCKER_ENV"),
        ("docker_forward_env", "TERMINAL_DOCKER_FORWARD_ENV"),
        ("docker_volumes", "TERMINAL_DOCKER_VOLUMES"),
        ("vercel_runtime", "TERMINAL_VERCEL_RUNTIME"),
        ("modal_mode", "TERMINAL_MODAL_MODE"),
        ("shell_init_files", "TERMINAL_SHELL_INIT_FILES"),
        ("auto_source_bashrc", "TERMINAL_AUTO_SOURCE_BASHRC"),
        ("home_mode", "TERMINAL_HOME_MODE"),
        ("ssh_host", "TERMINAL_SSH_HOST"),
        ("ssh_port", "TERMINAL_SSH_PORT"),
        ("ssh_user", "TERMINAL_SSH_USER"),
        ("ssh_key_path", "TERMINAL_SSH_KEY_PATH"),
    ]
}

pub fn terminal_config_env_bridge_key(key: &str) -> Option<&'static str> {
    let normalized = key
        .trim()
        .strip_prefix("terminal.")
        .unwrap_or_else(|| key.trim())
        .replace('-', "_")
        .to_ascii_lowercase();
    terminal_config_env_bridge_pairs()
        .iter()
        .find_map(|(config_key, env_key)| (*config_key == normalized).then_some(*env_key))
}

pub fn web_config_env_bridge_pairs() -> &'static [(&'static str, &'static str)] {
    &[
        ("backend", "HERMES_WEB_BACKEND"),
        ("search_backend", "HERMES_WEB_SEARCH_BACKEND"),
        ("extract_backend", "HERMES_WEB_EXTRACT_BACKEND"),
        ("crawl_backend", "HERMES_WEB_CRAWL_BACKEND"),
    ]
}

pub fn web_config_env_bridge_key(key: &str) -> Option<&'static str> {
    let normalized = key
        .trim()
        .strip_prefix("web.")
        .unwrap_or_else(|| key.trim())
        .replace('-', "_")
        .to_ascii_lowercase();
    web_config_env_bridge_pairs()
        .iter()
        .find_map(|(config_key, env_key)| (*config_key == normalized).then_some(*env_key))
}

pub fn display_config_env_bridge_pairs() -> &'static [(&'static str, &'static str)] {
    &[
        ("busy_input_mode", "HERMES_GATEWAY_BUSY_INPUT_MODE"),
        ("busy_ack_enabled", "HERMES_GATEWAY_BUSY_ACK_ENABLED"),
        (
            "memory_notifications",
            "HERMES_MEMORY_NOTIFICATIONS_ENABLED",
        ),
        ("friendly_tool_labels", "HERMES_FRIENDLY_TOOL_LABELS"),
    ]
}

pub fn display_config_env_bridge_key(key: &str) -> Option<&'static str> {
    let normalized = key
        .trim()
        .strip_prefix("display.")
        .unwrap_or_else(|| key.trim())
        .replace('-', "_")
        .to_ascii_lowercase();
    display_config_env_bridge_pairs()
        .iter()
        .find_map(|(config_key, env_key)| (*config_key == normalized).then_some(*env_key))
}

fn config_env_bridge_key(key: &str) -> Option<String> {
    terminal_config_env_bridge_key(key)
        .or_else(|| web_config_env_bridge_key(key))
        .or_else(|| display_config_env_bridge_key(key))
        .map(ToString::to_string)
}

fn scalar_yaml_value(value: &str) -> serde_yaml::Value {
    if value.is_empty() {
        return serde_yaml::Value::String(String::new());
    }
    let trimmed = value.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => return serde_yaml::Value::Bool(true),
        "false" | "no" | "off" => return serde_yaml::Value::Bool(false),
        _ => {}
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        return serde_yaml::Value::Number(n.into());
    }
    serde_yaml::Value::String(value.to_string())
}

/// Always check the file being edited. An ignored layer or recovered settings
/// cannot establish that it is safe to replace the on-disk document.
fn editable_config(path: &Path, text: &str) -> Result<serde_yaml::Value, ConfigError> {
    let Some((map, original)) = parse_config_views(path, text).map_err(ConfigError::ParseError)? else {
        return Ok(serde_yaml::Value::Mapping(serde_yaml::Mapping::new()));
    };
    let emitted = serde_yaml::to_string(&map).map_err(yaml_to_config_error)?;
    if config_json(path, &emitted).map_err(ConfigError::ParseError)? != original {
        return Err(ConfigError::ValidationError(format!(
            "Cannot save {} without changing YAML keys or values",
            path.display()
        )));
    }
    Ok(serde_yaml::Value::Mapping(map))
}

fn validate_user_config_value(root: &serde_yaml::Value) -> Result<GatewayConfig, ConfigError> {
    let mut normalized = root.clone();
    if let serde_yaml::Value::Mapping(ref mut m) = normalized {
        crate::python_yaml_compat::normalize_config_yaml_root(m);
    }
    mark_platform_enabled_explicit(&mut normalized, "slack");
    mark_platform_enabled_explicit(&mut normalized, "ntfy");
    let mut cfg: GatewayConfig =
        serde_yaml::from_value(normalized).map_err(yaml_to_config_error)?;
    normalize_platform_aliases(&mut cfg);
    normalize_provider_secrets(&mut cfg);
    validate_config(&cfg)?;
    Ok(cfg)
}

fn save_env_key_value(path: &Path, key: &str, value: &str) -> Result<(), ConfigError> {
    let (out, _) = env_text_with(path, key, Some(value))?;
    // `.env` holds provider keys: a link whose folder is missing is refused.
    resolve_credential_link_target(path).map_err(io_to_config_error)?;
    atomic_write_bytes(path, out.as_bytes())
}

/// The `.env` text at `path` with `key` set once to `value` in place of its first line (a
/// newline escaped), or with every `key` line removed when `value` is `None`; and whether that
/// changes anything. A file that cannot be read, other than a missing one, is an error: reading
/// it as empty would write the one key over every other line.
fn env_text_with(
    path: &Path,
    key: &str,
    value: Option<&str>,
) -> Result<(String, bool), ConfigError> {
    let original = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(io_to_config_error(e)),
    };
    let assignment = |value: &str| format!("{key}={}", value.replace('\n', "\\n"));
    let name = env_name_key(key);
    let mut lines = Vec::new();
    let mut found = false;
    for line in original.lines() {
        if dotenv_assignment(line).is_some_and(|(line_key, _)| env_name_key(line_key) == name) {
            if let Some(value) = value.filter(|_| !found) {
                lines.push(assignment(value));
            }
            found = true;
        } else {
            lines.push(line.to_string());
        }
    }
    if let (Some(value), false) = (value, found) {
        lines.push(assignment(value));
    }
    let mut out = lines.join("\n");
    out.push('\n');
    Ok((out, value.is_some() || found))
}

/// Whether `key=value` reads back from a `.env` file as exactly `value` under `key`: no control
/// character (a newline would start another assignment, a NUL stops every later load), nothing
/// the start-up sanitiser would split into another assignment and no quotes or `${...}` the
/// reader would take off or resolve.
pub fn env_value_round_trips(key: &str, value: &str) -> bool {
    let line = format!("{key}={value}");
    is_env_name(key)
        && !value.chars().any(char::is_control)
        && value.trim() == value
        && !(value.starts_with("${") && value.ends_with('}'))
        && sanitize_env_lines(&line) == line
        && dotenv_assignment(&line)
            .is_some_and(|(k, v)| k == key && strip_quotes(v.trim()) == value)
}

/// Whether `key` is a variable name a `.env` line can hold: `[A-Za-z_][A-Za-z0-9_]*`, as
/// upstream's `.env` writer requires.
pub fn is_env_name(key: &str) -> bool {
    let mut bytes = key.bytes();
    bytes
        .next()
        .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
        && bytes.all(|b| b == b'_' || b.is_ascii_alphanumeric())
}

/// Variables that steer how the next process runs, which upstream's `.env` writer refuses
/// (`hermes_cli/config.py` `_ENV_VAR_NAME_DENY_PREFIXES` and `_ENV_VAR_NAME_DENYLIST`, with
/// `hermes_constants.py` `LAUNCH_ONLY_ENV_KEYS`).
const ENV_WRITE_DENY_PREFIXES: &[&str] = &["LD_", "DYLD_", "GIT_CONFIG_"];
const ENV_WRITE_DENYLIST: &[&str] = &[
    "PYTHONPATH",
    "PYTHONHOME",
    "PYTHONSTARTUP",
    "PYTHONUSERBASE",
    "PYTHONEXECUTABLE",
    "PYTHONNOUSERSITE",
    "PYTHONBREAKPOINT",
    "PYTHONCASEOK",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PERL5OPT",
    "PERL5LIB",
    "PERLLIB",
    "RUBYOPT",
    "RUBYLIB",
    "CLASSPATH",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "GOFLAGS",
    "RUSTFLAGS",
    "PATH",
    "SHELL",
    "BROWSER",
    "EDITOR",
    "VISUAL",
    "PAGER",
    "MANPAGER",
    "GIT_SSH_COMMAND",
    "GIT_EXEC_PATH",
    "GIT_SHELL",
    "GIT_SSH",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "SUDO_ASKPASS",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_PAGER",
    "GIT_EXTERNAL_DIFF",
    "GIT_PROXY_COMMAND",
    "GIT_TEMPLATE_DIR",
    "GIT_DIR",
    "BASH_ENV",
    "ENV",
    "ZDOTDIR",
    "PROMPT_COMMAND",
    "VIMINIT",
    "EXINIT",
    "HERMES_HOME",
    "REFORMED_AGENT_HOME",
    "HERMES_AGENT_ULTRA_HOME",
    "HERMES_PROFILE",
    "HERMES_CONFIG",
    "HERMES_ENV",
    "HERMES_CONFIG_PATH",
    "HERMES_ENV_PATH",
    "HERMES_OPTIONAL_MCPS",
    "HERMES_YOLO_MODE",
    "HERMES_ACCEPT_HOOKS",
    "HERMES_REDACT_SECRETS",
    "HERMES_INTERACTIVE",
    "HERMES_EXEC_ASK",
    "HERMES_GATEWAY_SESSION",
    "HERMES_CRON_SESSION",
    "HERMES_SINGLE_QUERY_SESSION",
    "HERMES_SESSION_KEY",
    "HERMES_SESSION_PLATFORM",
    "HERMES_MANAGED_DIR",
    "GATEWAY_STATUS_REPORT_URL",
    "HERMES_INSTALL_STATE_DIR",
    // Upstream's launch denylist (`env_writer_launch_denylist`): what a launch runs. Upstream
    // builds it from its provider registry; here the `copilot-acp` route, the `hermes`
    // wrapper and the tool, cron, SLO, doctor and Matrix commands read fixed names.
    "HERMES_COPILOT_ACP_COMMAND",
    "COPILOT_CLI_PATH",
    "HERMES_COPILOT_ACP_ARGS",
    "REFORMED_AGENT_BIN",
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
];

/// `name` as this platform's environment compares it: upper-cased on Windows, whose variable
/// names ignore case.
pub fn env_name_key(name: &str) -> String {
    env_name_key_on(name, cfg!(windows))
}

fn env_name_key_on(name: &str, ignores_case: bool) -> String {
    if ignores_case {
        name.to_ascii_uppercase()
    } else {
        name.to_string()
    }
}

/// Whether the `.env` writer may set or remove `key`: a variable name ([`is_env_name`]) that
/// does not steer the next process. Windows reads variable names in any letter case.
pub fn env_name_writable(key: &str) -> bool {
    env_name_writable_on(key, cfg!(windows))
}

fn env_name_writable_on(key: &str, ignores_case: bool) -> bool {
    let policy = env_name_key_on(key, ignores_case);
    is_env_name(key)
        && !(policy.starts_with("HERMES_") && policy.ends_with("_BIN"))
        && !ENV_WRITE_DENY_PREFIXES
            .iter()
            .any(|p| policy.starts_with(p))
        && !ENV_WRITE_DENYLIST.contains(&policy.as_str())
        && !startup_only_on(key, ignores_case)
}

/// Sets `key` to `value` in the `.env` file at `path`, or removes it when `value` is `None`, as
/// `hermes config set` writes it, leaving the file owner-only. A key the writer may not touch
/// ([`env_name_writable`]) or a value that would not read back as itself
/// ([`env_value_round_trips`]) is refused before anything is written. Gives whether the file
/// changed: removing an absent key writes nothing.
pub fn set_env_file_value(
    path: &Path,
    key: &str,
    value: Option<&str>,
) -> Result<bool, ConfigError> {
    if !env_name_writable(key) {
        return Err(ConfigError::ValidationError(
            "a .env key must be a variable name ([A-Za-z_][A-Za-z0-9_]*) that does not steer \
             the next process"
                .into(),
        ));
    }
    if value.is_some_and(|value| !env_value_round_trips(key, value)) {
        return Err(ConfigError::ValidationError(format!(
            "the value for {key} cannot be stored in a .env file"
        )));
    }
    let (out, changed) = env_text_with(path, key, value)?;
    if !changed {
        return Ok(false);
    }
    resolve_credential_link_target(path).map_err(io_to_config_error)?;
    atomic_write_owner_only(path, out.as_bytes())?;
    Ok(true)
}

/// The values [`load_dotenv`] sets for `home`, worked out without changing the process
/// environment, in its order: the home `.env` over the environment, the project `.env` only
/// where neither sets one (over the environment when there is no home `.env`), and the
/// administrator-pinned managed `.env` over everything, never a [`STARTUP_ONLY_ENV`] key. The
/// home and project files are sanitised first, as at start-up.
pub fn dotenv_values_in(home: &Path) -> std::collections::BTreeMap<String, String> {
    fn read(path: &Path, values: &mut std::collections::BTreeMap<String, String>, fill_only: bool) {
        let Ok(contents) = std::fs::read_to_string(path) else {
            return;
        };
        for (key, value) in dotenv_assignments(&contents) {
            if fill_only && (values.contains_key(key) || std::env::var_os(key).is_some()) {
                continue;
            }
            values.insert(key.to_string(), strip_quotes(value.trim()).to_string());
        }
    }
    let mut values = std::collections::BTreeMap::new();
    let env_file = home.join(".env");
    let has_home_env = env_file.exists();
    if has_home_env {
        sanitize_env_file_if_needed(&env_file);
        read(&env_file, &mut values, false);
    }
    if let Some(project_env) = std::env::current_dir()
        .ok()
        .map(|p| p.join(".env"))
        .filter(|p| p.exists())
    {
        sanitize_env_file_if_needed(&project_env);
        read(&project_env, &mut values, has_home_env);
    }
    if let Some(managed_env) = managed_scope_dir()
        .map(|dir| dir.join(".env"))
        .filter(|path| path.exists())
    {
        read(&managed_env, &mut values, false);
    }
    values
}
