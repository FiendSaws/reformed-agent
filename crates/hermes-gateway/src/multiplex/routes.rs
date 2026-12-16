use hermes_config::paths::is_profile_name;
use serde_json::Value;

use crate::session_control::SessionSource;

/// One `gateway.profile_routes` rule: a chat reaching the named bot that matches every
/// discriminator the rule sets goes to `profile`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileRoute {
    pub name: String,
    pub platform: String,
    pub profile: String,
    pub guild_id: Option<String>,
    pub chat_id: Option<String>,
    pub thread_id: Option<String>,
    pub user_id: Option<String>,
    pub enabled: bool,
    /// The profile whose bot received the message; `None` is the default profile's bot, so a
    /// route written for it never takes a message sent to another profile's bot.
    pub bot_profile: Option<String>,
}

impl ProfileRoute {
    /// `user_id` 16, `thread_id` 8, `chat_id` 4, `guild_id` 2: each field outranks every
    /// combination of the less specific ones.
    pub fn specificity(&self) -> u32 {
        2 * u32::from(self.guild_id.is_some())
            + 4 * u32::from(self.chat_id.is_some())
            + 8 * u32::from(self.thread_id.is_some())
            + 16 * u32::from(self.user_id.is_some())
    }

    /// The rule is enabled, names the source's platform and bot, and every discriminator it sets
    /// holds. `chat_id` compares the source's own chat only: sources carry no parent chat, so
    /// where a platform gives a thread its own chat ID, the thread does not match its channel's
    /// rule and stays with the default profile.
    pub fn matches(&self, source: &SessionSource, bot_profile: Option<&str>) -> bool {
        fn holds(want: Option<&str>, have: Option<&str>) -> bool {
            want.is_none_or(|want| have == Some(want))
        }
        self.enabled
            && self.platform == source.platform
            && self.bot_profile == bot_profile_key(bot_profile)
            && holds(self.user_id.as_deref(), source.user_id.as_deref())
            && holds(self.thread_id.as_deref(), source.thread_id.as_deref())
            && holds(self.chat_id.as_deref(), Some(source.chat_id.as_str()))
            && holds(self.guild_id.as_deref(), source.guild_id.as_deref())
    }
}

/// `None` for the default profile's bot, however it is written.
fn bot_profile_key(name: Option<&str>) -> Option<String> {
    let name = name.unwrap_or_default().trim().to_ascii_lowercase();
    (!name.is_empty() && name != "default").then_some(name)
}

/// The valid rules of `gateway.profile_routes`, most specific first (ties keep their order in
/// the file), and one problem line for each entry skipped.
pub fn parse_profile_routes(raw: &[Value]) -> (Vec<ProfileRoute>, Vec<String>) {
    let mut routes = Vec::new();
    let mut problems = Vec::new();
    for (index, entry) in raw.iter().enumerate() {
        match parse_route(entry) {
            Ok(route) => routes.push(route),
            Err(why) => problems.push(format!(
                "gateway.profile_routes entry {}: {why}, so it is skipped",
                index + 1
            )),
        }
    }
    routes.sort_by_key(|route| std::cmp::Reverse(route.specificity()));
    (routes, problems)
}

pub(super) fn parse_route(entry: &Value) -> Result<ProfileRoute, String> {
    let entry = entry.as_object().ok_or("it is not a mapping")?;
    if entry.keys().any(|key| {
        !matches!(
            key.as_str(),
            "platform"
                | "profile"
                | "name"
                | "guild_id"
                | "chat_id"
                | "thread_id"
                | "user_id"
                | "enabled"
                | "bot_profile"
        )
    }) {
        return Err("it contains an unknown field".into());
    }
    let text = |key: &str| {
        route_text(entry.get(key)).ok_or_else(|| format!("{key} is not text or a whole number"))
    };
    let lower = |key: &str| -> Result<String, String> {
        Ok(text(key)?.unwrap_or_default().trim().to_ascii_lowercase())
    };
    let (platform, profile) = (lower("platform")?, lower("profile")?);
    if platform.is_empty() || profile.is_empty() {
        return Err("it needs both platform and profile".into());
    }
    if profile != "default" && !is_profile_name(&profile) {
        return Err("profile is not a valid profile name".into());
    }
    let discriminator = |key: &str| -> Result<Option<String>, String> {
        let id = text(key)?;
        if entry.contains_key(key) && id.as_deref().is_none_or(|id| id.trim().is_empty()) {
            return Err(format!("{key} is empty"));
        }
        Ok(id)
    };
    let enabled = match entry.get("enabled") {
        None => true,
        Some(Value::Bool(enabled)) => *enabled,
        Some(_) => return Err("enabled is not true or false".into()),
    };
    Ok(ProfileRoute {
        name: text("name")?.unwrap_or_default(),
        platform,
        profile,
        guild_id: discriminator("guild_id")?,
        chat_id: discriminator("chat_id")?,
        thread_id: discriminator("thread_id")?,
        user_id: discriminator("user_id")?,
        enabled,
        bot_profile: bot_profile_key(discriminator("bot_profile")?.as_deref()),
    })
}

/// A discriminator as text: YAML writes numeric IDs unquoted. `None` (the outer one) for any
/// other type, which no inbound ID could equal.
fn route_text(value: Option<&Value>) -> Option<Option<String>> {
    match value {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        Some(Value::Number(number)) if number.is_i64() || number.is_u64() => {
            Some(Some(number.to_string()))
        }
        Some(_) => None,
    }
}

/// The first rule of `routes` (as [`parse_profile_routes`] sorts them) that matches.
pub fn match_profile_route<'a>(
    routes: &'a [ProfileRoute],
    source: &SessionSource,
    bot_profile: Option<&str>,
) -> Option<&'a ProfileRoute> {
    routes
        .iter()
        .find(|route| route.matches(source, bot_profile))
}
