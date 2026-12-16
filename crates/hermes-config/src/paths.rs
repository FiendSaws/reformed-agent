//! Path management for the hermes home directory and its files.

use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// hermes_home
// ---------------------------------------------------------------------------

const DEFAULT_HOME_DIR: &str = ".reformed-agent";
/// Upstream Hermes Agent's home. Never chosen implicitly: its config, sessions
/// and keys belong to upstream, and `uninstall` removes whatever home is in use.
const UPSTREAM_HOME_DIR: &str = ".hermes";

/// Protect the canonical profile even when a different one is active, plus earlier installations.
pub fn protected_agent_homes(user_home: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut homes = vec![user_home.join(DEFAULT_HOME_DIR)];
    let mut budget = crate::file_safety::ReadChainBudget::default();
    let entries = match std::fs::read_dir(budget.local_profile_path(user_home)?) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(homes),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.starts_with(".hermes-") && !name.starts_with(".reformed-agent-") {
            continue;
        }
        // Charged only for candidates, so a crowded home folder is still listed.
        budget.visit_profile_entry()?;
        let path = entry.path();
        if crate::file_safety::contains_profile_data(&path, &mut budget)? {
            homes.push(user_home.join(entry.file_name()));
        }
    }
    Ok(homes)
}

/// Return the hermes home directory.
///
/// - If `HERMES_HOME` is set, use that.
/// - Else `REFORMED_AGENT_HOME`, else the earlier `HERMES_AGENT_ULTRA_HOME`.
/// - Otherwise `~/.reformed-agent`, even when upstream's `~/.hermes`
///   exists; set `HERMES_HOME` to use that one. [`select_home_at_start`]
///   puts an adopted earlier home in `HERMES_HOME` first.
pub fn hermes_home() -> PathBuf {
    explicit_home().unwrap_or_else(|| user_home_dir().join(DEFAULT_HOME_DIR))
}

/// First explicitly selected profile, using the same expansion as the main CLI.
pub fn explicit_home() -> Option<PathBuf> {
    HOME_VARS.into_iter().find_map(env_var_path)
}

/// Upstream's `PROFILE_ID_RE`, `^[a-z0-9][a-z0-9_-]{0,63}$`: a named profile's
/// folder under `<root>/profiles/`, so one path component with no separator,
/// dot or capital letter.
pub fn is_profile_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// The variables that select a home, in precedence order. The last one named
/// this fork's home before the rename and is still honoured.
const HOME_VARS: [&str; 3] = [
    "HERMES_HOME",
    "REFORMED_AGENT_HOME",
    "HERMES_AGENT_ULTRA_HOME",
];

/// What a binary prints when [`needs_profile_choice`] stops it; it names the
/// earlier home when that folder exists.
pub fn profile_choice_message() -> String {
    format!(
        "Choose a profile before starting Reformed Agent. Set HERMES_HOME to your existing profile directory or run reformed setup to create the default profile.{}",
        earlier_home_hint()
    )
}

/// An unselected, unconfigured home needs a choice before opening a session or starting a service.
pub fn needs_profile_choice() -> bool {
    if explicit_home().is_some() {
        return false;
    }
    let home = user_home_dir().join(DEFAULT_HOME_DIR);
    ![
        "config.yaml",
        "cli-config.yaml",
        "gateway.json",
        "state.db",
        "auth.json",
    ]
    .iter()
    .any(|file| home.join(file).is_file())
}

/// A one-line notice for stderr when this fork's own home does not exist yet
/// and upstream Hermes's `~/.hermes` does: it names the home in use and how to
/// point at the old one. `None` otherwise.
fn upstream_home_notice(own: &Path) -> Option<String> {
    let upstream = user_home_dir().join(UPSTREAM_HOME_DIR);
    (!own.exists() && upstream.is_dir()).then(|| {
        format!(
            "Using {} as this agent's home and leaving Hermes's {} untouched; set HERMES_HOME={} to use that one instead.",
            own.display(),
            upstream.display(),
            upstream.display()
        )
    })
}

/// This fork's default home before it was renamed, read only to keep an
/// existing install on its data.
const EARLIER_HOME_DIR: &str = ".hermes-agent-ultra";

/// `~/.hermes-agent-ultra`, this fork's default home before the rename.
pub fn earlier_home() -> PathBuf {
    user_home_dir().join(EARLIER_HOME_DIR)
}

/// What makes a home hold a user's data: configuration, credentials, the state
/// database or profiles. A folder that only a lock file or one launch created
/// holds none of these.
const HOME_DATA_MARKERS: [&str; 7] = [
    "config.yaml",
    "cli-config.yaml",
    "gateway.json",
    "state.db",
    "auth.json",
    ".env",
    "profiles",
];

fn holds_data(home: &Path) -> bool {
    HOME_DATA_MARKERS
        .iter()
        .any(|marker| home.join(marker).exists())
}

/// ` Your earlier home ...` when `~/.hermes-agent-ultra` exists, else empty.
fn earlier_home_hint() -> String {
    let earlier = earlier_home();
    if earlier.is_dir() {
        format!(
            " Your earlier home {} is still there; set HERMES_HOME={} to keep using it.",
            earlier.display(),
            earlier.display()
        )
    } else {
        String::new()
    }
}

/// Selects this process's home. Every binary calls it once at start, before
/// anything reads or creates the default home (the CLI before `--profile`,
/// which names a folder under it; `--config-dir` skips it).
///
/// An explicit `HERMES_HOME`, `REFORMED_AGENT_HOME` or `HERMES_AGENT_ULTRA_HOME`
/// wins. Else `~/.reformed-agent` when it holds data; else the earlier
/// `~/.hermes-agent-ultra` when it holds data (adopted); else `~/.reformed-agent`.
/// A home chosen any way but `HERMES_HOME` or `REFORMED_AGENT_HOME` is put in
/// `HERMES_HOME` for this process and its children, which read that variable.
/// Nothing is moved, copied or deleted.
///
/// Returns a one-line notice for stderr, or a refusal when the implicit home
/// resolves into upstream Hermes's `~/.hermes`: every default writer would then
/// write upstream's files.
///
/// shortcut: [`hermes_home`] has no error path and 211 call sites, so library
/// callers that bypass the binaries' entry points are not covered.
pub fn select_home_at_start() -> Result<Option<String>, String> {
    normalize_hermes_home_env();
    if let Some(home) = explicit_home() {
        if HOME_VARS[..2].iter().all(|var| env_var_path(var).is_none()) {
            std::env::set_var("HERMES_HOME", home);
        }
        return Ok(None);
    }
    let home_dir = user_home_dir();
    let own = home_dir.join(DEFAULT_HOME_DIR);
    let earlier = earlier_home();
    if holds_data(&own) || !holds_data(&earlier) {
        refuse_upstream_link(&own, &earlier_home_hint())?;
        return Ok(upstream_home_notice(&own));
    }
    refuse_upstream_link(&earlier, "")?;
    std::env::set_var("HERMES_HOME", &earlier);
    let move_aside = if own.exists() {
        format!(", after moving the existing {} aside", own.display())
    } else {
        String::new()
    };
    Ok(Some(format!(
        "Using your existing home {} because {} holds no profile. To move it, stop Reformed Agent and rename the folder to {}{move_aside} (see 'Upgrading an existing install' in the README first if your keys are in Keychain or Credential Manager), or set HERMES_HOME to keep this one. To start a separate profile instead, set REFORMED_AGENT_HOME={} for one run of reformed setup.",
        earlier.display(),
        own.display(),
        own.display(),
        own.display()
    )))
}

/// Refuses `home` when it resolves to, or inside, upstream Hermes's `~/.hermes`.
fn refuse_upstream_link(home: &Path, hint: &str) -> Result<(), String> {
    // The same resolution as `uninstall`'s refusals.
    let resolve = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let upstream = user_home_dir().join(UPSTREAM_HOME_DIR);
    if !resolve(home).starts_with(resolve(&upstream)) {
        return Ok(());
    }
    Err(format!(
        "Refusing to start: {} resolves into upstream Hermes's home {}, so this agent would \
         write upstream's files. Remove the link, or set HERMES_HOME={} to share that home on purpose.{hint}",
        home.display(),
        upstream.display(),
        upstream.display()
    ))
}

fn env_var_path(var: &str) -> Option<PathBuf> {
    std::env::var(var)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| expand_home_spelling(&s))
        .filter(|path| !path.as_os_str().is_empty())
}

/// Expand `$VAR`, `${VAR}` and a leading `~` in a home path taken from the
/// environment.
///
/// fish does not expand `~` in `VAR=~/...`, and every shell passes a quoted
/// value through as written, so the literal spelling can reach the process and
/// would name a directory under the working directory. Unset variables and
/// `~user` are left as written.
fn expand_home_spelling(raw: &str) -> PathBuf {
    let expanded = expand_env_vars(raw);
    match expanded.strip_prefix('~') {
        Some("") => user_home_dir(),
        Some(rest) if rest.starts_with(std::path::is_separator) => {
            user_home_dir().join(rest.trim_start_matches(std::path::is_separator))
        }
        _ => PathBuf::from(expanded),
    }
}

fn expand_env_vars(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(dollar) = rest.find('$') {
        output.push_str(&rest[..dollar]);
        let after = &rest[dollar + 1..];
        // `reference` is the text after `$` that names the variable.
        let (name, reference) = match after.strip_prefix('{') {
            Some(braced) => match braced.find('}') {
                Some(end) => (&braced[..end], &after[..end + 2]),
                None => ("", ""),
            },
            None => {
                let end = after
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(after.len());
                (&after[..end], &after[..end])
            }
        };
        match (!name.is_empty())
            .then(|| std::env::var(name).ok())
            .flatten()
        {
            Some(value) => output.push_str(&value),
            None => {
                output.push('$');
                output.push_str(reference);
            }
        }
        rest = &after[reference.len()..];
    }
    output.push_str(rest);
    output
}

/// Rewrite `HERMES_HOME`, `REFORMED_AGENT_HOME` and `HERMES_AGENT_ULTRA_HOME` with `~` and `$VAR`
/// expanded. Call once at process entry.
///
/// Many callers read these variables directly; without this each would resolve
/// a literal `~` against the working directory whilst [`hermes_home`] expands it.
pub fn normalize_hermes_home_env() {
    for var in HOME_VARS {
        let Ok(raw) = std::env::var(var) else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let expanded = expand_home_spelling(trimmed);
        if expanded.as_os_str() != raw.as_str() {
            std::env::set_var(var, expanded);
        }
    }
}

/// The user's home directory: `HOME`, else `USERPROFILE`, ignoring empty
/// values; `.` when neither is set.
pub fn user_home_dir() -> PathBuf {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|home| !home.is_empty())
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// Hermes state root directory (same rule as CLI `--config-dir` / gateway data).
///
/// If `config_dir_override` is set, that path is used; otherwise [`hermes_home`].
/// Use this for `cron/`, `webhooks.json`, and other machine-local state so CLI
/// and gateway stay aligned.
pub fn state_dir(config_dir_override: Option<&Path>) -> PathBuf {
    config_dir_override
        .map(|p| p.to_path_buf())
        .unwrap_or_else(hermes_home)
}

// ---------------------------------------------------------------------------
// Derived paths
// ---------------------------------------------------------------------------

/// `$hermes_home/config.yaml`
pub fn config_path() -> PathBuf {
    hermes_home().join("config.yaml")
}

/// `$hermes_home/cli-config.yaml`
pub fn cli_config_path() -> PathBuf {
    hermes_home().join("cli-config.yaml")
}

/// `$hermes_home/gateway.json`
pub fn gateway_json_path() -> PathBuf {
    hermes_home().join("gateway.json")
}

/// PID file written by `hermes gateway start` (same directory as `config.yaml`).
pub fn gateway_pid_path() -> PathBuf {
    hermes_home().join("gateway.pid")
}

/// Gateway PID file under an explicit Hermes home directory (e.g. `HERMES_HOME` or `-C`).
pub fn gateway_pid_path_in(home: impl AsRef<std::path::Path>) -> PathBuf {
    home.as_ref().join("gateway.pid")
}

/// `$hermes_home/MEMORY.md`
pub fn memory_path() -> PathBuf {
    hermes_home().join("MEMORY.md")
}

/// `$hermes_home/USER.md`
pub fn user_path() -> PathBuf {
    hermes_home().join("USER.md")
}

/// `$hermes_home/skills/`
pub fn skills_dir() -> PathBuf {
    hermes_home().join("skills")
}

/// `$hermes_home/sessions/`
pub fn sessions_dir() -> PathBuf {
    hermes_home().join("sessions")
}

/// `$hermes_home/cron/`
pub fn cron_dir() -> PathBuf {
    hermes_home().join("cron")
}

/// `$hermes_home/.env`
pub fn env_path() -> PathBuf {
    hermes_home().join(".env")
}

/// `$hermes_home/auth.json` — credential store written by `hermes auth login`.
///
/// Mirrors Python's `tools.managed_tool_gateway.auth_json_path()`. Used by
/// the managed-tool-gateway resolver to read provider OAuth tokens.
pub fn auth_json_path() -> PathBuf {
    hermes_home().join("auth.json")
}

/// Override for the CLI's OAuth credential store, relative to the process
/// directory when the configured path is relative.
pub fn auth_json_override() -> Option<PathBuf> {
    let configured = std::env::var("HERMES_AUTH_FILE").ok()?;
    let path = configured.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "paths_tests.rs"]
mod tests;
