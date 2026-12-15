//! Outbound relay scope metadata helpers, including cold-cache Telegram DM fallback.

use serde_json::{Map, Value};

/// Cached routing discriminators captured from earlier inbound relay traffic.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RelayCachedScope<'a> {
    pub scope_id: Option<&'a str>,
    pub user_id: Option<&'a str>,
}

/// Returns `true` when `chat_id` is a positive integer, matching Telegram's
/// private-chat ID shape (groups, supergroups, and channels are negative).
#[must_use]
pub fn looks_like_telegram_private_chat_id(chat_id: &str) -> bool {
    chat_id.trim().parse::<i64>().is_ok_and(|id| id > 0)
}

fn has_non_empty_str(map: &Map<String, Value>, key: &str) -> bool {
    map.get(key)
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
}

fn insert_if_missing(map: &mut Map<String, Value>, key: &str, candidate: Option<&str>) {
    if has_non_empty_str(map, key) {
        return;
    }
    if let Some(value) = candidate.map(str::trim).filter(|value| !value.is_empty()) {
        map.insert(key.to_string(), Value::String(value.to_string()));
    }
}

/// Attaches cached `scope_id`/`user_id` discriminators to outbound relay metadata
/// without overwriting caller-supplied values.
///
/// When `platform` is `"telegram"` and the cache is cold (for example, a scheduled
/// or home delivery after a restart), a Telegram private chat's ID is its user's
/// ID, so `user_id` is still populated for positive integer chat IDs.
#[must_use]
pub fn relay_with_cached_scope(
    chat_id: &str,
    metadata: Option<&Value>,
    cached: RelayCachedScope<'_>,
    platform: Option<&str>,
) -> Value {
    let mut map = metadata
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    insert_if_missing(&mut map, "scope_id", cached.scope_id);
    insert_if_missing(&mut map, "user_id", cached.user_id);
    if !has_non_empty_str(&map, "user_id")
        && platform == Some("telegram")
        && looks_like_telegram_private_chat_id(chat_id)
    {
        map.insert(
            "user_id".to_string(),
            Value::String(chat_id.trim().to_string()),
        );
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn telegram_private_chat_id_accepts_only_positive_integers() {
        assert!(looks_like_telegram_private_chat_id("123456789"));
        assert!(looks_like_telegram_private_chat_id(" 42 "));
        assert!(!looks_like_telegram_private_chat_id("0"));
        assert!(!looks_like_telegram_private_chat_id("-1"));
        assert!(!looks_like_telegram_private_chat_id("-100123456789"));
        assert!(!looks_like_telegram_private_chat_id(""));
        assert!(!looks_like_telegram_private_chat_id("@channel"));
        assert!(!looks_like_telegram_private_chat_id("123abc"));
    }

    #[test]
    fn cold_cache_telegram_dm_names_its_user_and_groups_do_not() {
        let dm = relay_with_cached_scope(
            "987654321",
            None,
            RelayCachedScope::default(),
            Some("telegram"),
        );
        assert_eq!(dm, json!({ "user_id": "987654321" }));

        let group = relay_with_cached_scope(
            "-100987654321",
            None,
            RelayCachedScope::default(),
            Some("telegram"),
        );
        assert_eq!(group, json!({}));

        let other_platform = relay_with_cached_scope(
            "987654321",
            None,
            RelayCachedScope::default(),
            Some("discord"),
        );
        assert_eq!(other_platform, json!({}));

        let no_platform =
            relay_with_cached_scope("987654321", None, RelayCachedScope::default(), None);
        assert_eq!(no_platform, json!({}));
    }

    #[test]
    fn existing_metadata_and_cached_scope_take_precedence_over_cold_fallback() {
        let caller = json!({
            "scope_id": "origin-scope",
            "user_id": "origin-user",
            "extra": true
        });
        let kept = relay_with_cached_scope(
            "987654321",
            Some(&caller),
            RelayCachedScope {
                scope_id: Some("cached-scope"),
                user_id: Some("cached-user"),
            },
            Some("telegram"),
        );
        assert_eq!(kept, caller);

        let blank_caller = json!({ "scope_id": "  ", "user_id": "" });
        let from_cache = relay_with_cached_scope(
            "987654321",
            Some(&blank_caller),
            RelayCachedScope {
                scope_id: Some(" cached-scope "),
                user_id: Some(" cached-user "),
            },
            Some("telegram"),
        );
        assert_eq!(
            from_cache,
            json!({ "scope_id": "cached-scope", "user_id": "cached-user" })
        );

        let non_object = json!("not-an-object");
        let cold_after_blank_cache = relay_with_cached_scope(
            " 555 ",
            Some(&non_object),
            RelayCachedScope {
                scope_id: Some("   "),
                user_id: Some(""),
            },
            Some("telegram"),
        );
        assert_eq!(cold_after_blank_cache, json!({ "user_id": "555" }));
    }
}
