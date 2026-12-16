use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

use hermes_config::config::GatewayConfig;
use hermes_config::loader::{env_name_key, sanitize_env_lines, strip_quotes};
use hermes_config::{dotenv_assignment, load_user_config_file};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Keyed, one-way credential fingerprints: HMAC-SHA256 under a random key, cut to 64 bits.
/// Equal credentials for one platform match under one key; nothing of a credential can be read
/// back from its fingerprint, and a fingerprint means nothing under another key.
pub struct Fingerprints {
    pub(super) key: [u8; 32],
}

impl Fingerprints {
    /// A fresh key from the operating system's random source.
    pub fn random() -> Self {
        let mut key = [0; 32];
        key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        Self { key }
    }

    /// The fingerprint of `platform`'s credential `secret`.
    pub fn of(&self, platform: &str, secret: &str) -> u64 {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC takes any key");
        mac.update(platform.as_bytes());
        mac.update(&[0]);
        mac.update(secret.as_bytes());
        let digest = mac.finalize().into_bytes();
        u64::from_be_bytes(digest[..8].try_into().expect("SHA-256 gives 32 bytes"))
    }
}

/// A platform whose bot is one credential, which one gateway alone can use.
pub struct BotCredential {
    pub platform: &'static str,
    /// The `.env` key that sets the credential.
    pub env_key: &'static str,
    /// A key under `platforms.<platform>` that holds the credential besides `token`.
    pub config_key: Option<&'static str>,
}

/// The platforms whose credentials the plan compares between profiles.
pub const BOT_CREDENTIALS: &[BotCredential] = &[
    BotCredential {
        platform: "telegram",
        env_key: "TELEGRAM_BOT_TOKEN",
        config_key: None,
    },
    BotCredential {
        platform: "discord",
        env_key: "DISCORD_BOT_TOKEN",
        config_key: None,
    },
    BotCredential {
        platform: "slack",
        env_key: "SLACK_BOT_TOKEN",
        config_key: None,
    },
    BotCredential {
        platform: "mattermost",
        env_key: "MATTERMOST_TOKEN",
        config_key: None,
    },
    BotCredential {
        platform: "matrix",
        env_key: "MATRIX_ACCESS_TOKEN",
        config_key: Some("access_token"),
    },
    BotCredential {
        platform: "weixin",
        env_key: "WEIXIN_TOKEN",
        config_key: None,
    },
];

/// Platforms that listen on a port and hold no bot credential to share.
const LISTENERS: &[&str] = &["api-server", "api_server", "webhook"];

/// A profile's files as its gateway would read them.
pub(super) struct ProfileFiles {
    pub(super) config: GatewayConfig,
    pub(super) env: BTreeMap<String, String>,
}

/// The profile's `config.yaml` and `.env`, or `None` with a blocker for each that does not load.
pub(super) fn read_profile(
    name: &str,
    home: &Path,
    blockers: &mut Vec<String>,
) -> Option<ProfileFiles> {
    let config = load_user_config_file(&home.join("config.yaml"));
    let env = match std::fs::read_to_string(home.join(".env")) {
        Ok(text) => {
            let sanitized = sanitize_env_lines(&text);
            if sanitized.lines().count() > text.lines().count() {
                // Startup can only use the split assignments if it can rewrite this file.
                blockers.push(format!("{name}: split concatenated .env assignments onto separate lines before migrating"));
            }
            Some(
                sanitized
                    .lines()
                    .filter_map(dotenv_assignment)
                    .map(|(key, value)| (env_name_key(key), strip_quotes(value.trim()).to_string()))
                    .collect(),
            )
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Some(BTreeMap::new()),
        Err(_) => None,
    };
    if config.is_err() {
        blockers.push(format!(
            "{name}: config.yaml does not load, so its settings cannot be checked"
        ));
    }
    if env.is_none() {
        blockers.push(format!("{name}: .env cannot be read"));
    }
    Some(ProfileFiles {
        config: config.ok()?,
        env: env?,
    })
}

/// The bot credentials `name` would use, with a line in `unresolved` for each enabled platform
/// whose credential the files do not settle.
pub(super) fn credentials(
    name: &str,
    files: &ProfileFiles,
    unresolved: &mut Vec<String>,
) -> Vec<(&'static BotCredential, String)> {
    let mut found = Vec::new();
    for bot in BOT_CREDENTIALS {
        if let Some(secret) = bot_secret(bot, name, files, unresolved) {
            found.push((bot, secret));
        }
    }
    note_unlisted_platforms(name, files, unresolved);
    found
}

/// Match the runtime's platform switches before treating an environment token as active.
pub(super) fn accepts_env_token(name: &str, files: &ProfileFiles) -> bool {
    let platform = files.config.platforms.get(name);
    platform.is_some_and(|p| p.enabled)
        || (name != "weixin"
            && !platform.is_some_and(|p| {
                p.extra.get("_enabled_explicit").and_then(|v| v.as_bool()) == Some(true)
            }))
}

/// `bot`'s credential for `name`, or `None` when the platform is off or the files do not settle
/// it (the second case adds a line to `unresolved`).
fn bot_secret(
    bot: &BotCredential,
    name: &str,
    files: &ProfileFiles,
    unresolved: &mut Vec<String>,
) -> Option<String> {
    let platform = files.config.platforms.get(bot.platform);
    let from_env = files.env.get(bot.env_key).map(|value| value.trim());
    let from_env = from_env.filter(|value| !value.is_empty());
    if let Some(value) = from_env {
        return accepts_env_token(bot.platform, files).then(|| value.to_string());
    }
    let platform = platform.filter(|p| p.enabled)?;
    let extra = bot
        .config_key
        .and_then(|key| platform.extra.get(key)?.as_str());
    for raw in [platform.token.as_deref(), extra].into_iter().flatten() {
        match expand_env_refs(raw, &files.env) {
            Some(value) if !value.trim().is_empty() => return Some(value.trim().to_string()),
            Some(_) => continue,
            None => {
                unresolved.push(format!(
                    "{name}: the {} credential in config.yaml cannot be resolved from this profile's .env",
                    bot.platform
                ));
                return None;
            }
        }
    }
    unresolved.push(format!(
        "{name}: {} is enabled but {} is in neither its .env nor its config.yaml",
        bot.platform, bot.env_key
    ));
    None
}

/// YAML aliases can make a credential a platform key. Report only fixed labels.
fn note_unlisted_platforms(name: &str, files: &ProfileFiles, unresolved: &mut Vec<String>) {
    let other = files.config.platforms.iter().any(|(platform, config)| {
        config.enabled
            && platform != "ntfy"
            && !LISTENERS.contains(&platform.as_str())
            && !BOT_CREDENTIALS.iter().any(|bot| bot.platform == *platform)
    });
    if other {
        unresolved.push(format!(
            "{name}: the dry run cannot compare credentials for all enabled platforms"
        ));
    }
    if files
        .config
        .platforms
        .get("ntfy")
        .is_some_and(|p| p.enabled)
        || (files
            .env
            .get("NTFY_TOPIC")
            .is_some_and(|topic| !topic.trim().is_empty())
            && accepts_env_token("ntfy", files))
    {
        unresolved.push(format!("{name}: ntfy is enabled, and the dry run cannot compare ntfy credentials between profiles"));
    }
}

/// Expand profile-local references without returning any credential text as an error.
pub(super) fn expand_env_refs(raw: &str, env: &BTreeMap<String, String>) -> Option<String> {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        let Some(len) = rest[start + 2..].find('}') else {
            break;
        };
        let var = &rest[start + 2..start + 2 + len];
        let value = env.get(&env_name_key(var))?;
        out.push_str(&rest[..start]);
        out.push_str(value);
        rest = &rest[start + 3 + len..];
    }
    out.push_str(rest);
    Some(out)
}
