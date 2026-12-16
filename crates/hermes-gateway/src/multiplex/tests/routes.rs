use serde_json::{json, Value};

use crate::multiplex::{match_profile_route, parse_profile_routes, ProfileRoute};
use crate::session_control::SessionSource;

fn route(fields: Value) -> ProfileRoute {
    let (mut routes, problems) = parse_profile_routes(&[fields]);
    assert!(problems.is_empty(), "{problems:?}");
    routes.remove(0)
}

fn discord(chat: &str, user: &str) -> SessionSource {
    SessionSource::new("discord", chat, "group").with_user(user)
}

#[test]
fn routes_sort_by_specificity_and_match_conjunctively() {
    let raw = [
        json!({"name": "chan", "platform": "discord", "profile": "work", "chat_id": 42}),
        json!({"name": "me", "platform": "Discord", "profile": " Personal ", "chat_id": "42", "user_id": 7}),
        json!({"name": "guild", "platform": "discord", "profile": "work", "guild_id": "g1"}),
        json!({"name": "off", "platform": "discord", "profile": "work", "enabled": false}),
    ];
    let (routes, problems) = parse_profile_routes(&raw);
    assert!(problems.is_empty(), "{problems:?}");
    let order: Vec<&str> = routes.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(order, ["me", "chan", "guild", "off"]);
    assert_eq!(routes[0].platform, "discord");
    assert_eq!(routes[0].profile, "personal");
    assert_eq!(routes[0].user_id.as_deref(), Some("7"));
    assert_eq!(routes[1].chat_id.as_deref(), Some("42"));

    let pick =
        |source: &SessionSource| match_profile_route(&routes, source, None).map(|r| r.name.clone());
    assert_eq!(pick(&discord("42", "7")).as_deref(), Some("me"));
    assert_eq!(pick(&discord("42", "8")).as_deref(), Some("chan"));
    assert_eq!(
        pick(&discord("9", "8").with_guild_id("g1")).as_deref(),
        Some("guild")
    );
    assert_eq!(pick(&discord("9", "8")), None);
    let slack = SessionSource::new("slack", "42", "group").with_user("7");
    assert_eq!(pick(&slack), None);
}

#[test]
fn specificity_weights_each_field_above_all_lesser_ones() {
    let base = route(json!({"platform": "telegram", "profile": "work"}));
    assert_eq!(base.specificity(), 0);
    let with = |field: &str| {
        route(json!({"platform": "telegram", "profile": "work", field: "1"})).specificity()
    };
    assert_eq!(
        [
            with("guild_id"),
            with("chat_id"),
            with("thread_id"),
            with("user_id")
        ],
        [2, 4, 8, 16]
    );
    let all = route(json!({
        "platform": "telegram", "profile": "work",
        "guild_id": "1", "chat_id": "1", "thread_id": "1", "user_id": "1"
    }));
    assert_eq!(all.specificity(), 30);
}

#[test]
fn every_discriminator_a_route_sets_must_hold() {
    let rule = route(json!({
        "platform": "discord", "profile": "work",
        "guild_id": "g", "chat_id": "c", "thread_id": "t", "user_id": "u"
    }));
    let hit = SessionSource::new("discord", "c", "thread")
        .with_user("u")
        .with_thread("t")
        .with_guild_id("g");
    assert!(rule.matches(&hit, None));
    let mut miss = hit.clone();
    miss.user_id = Some("x".into());
    assert!(!rule.matches(&miss, None));
    let mut miss = hit.clone();
    miss.user_id = None;
    assert!(!rule.matches(&miss, None));
    let mut miss = hit.clone();
    miss.thread_id = Some("x".into());
    assert!(!rule.matches(&miss, None));
    let mut miss = hit.clone();
    miss.chat_id = "x".into();
    assert!(!rule.matches(&miss, None));
    let mut miss = hit.clone();
    miss.guild_id = Some("x".into());
    assert!(!rule.matches(&miss, None));
    let mut miss = hit.clone();
    miss.platform = "slack".into();
    assert!(!rule.matches(&miss, None));
    let disabled = ProfileRoute {
        enabled: false,
        ..rule
    };
    assert!(!disabled.matches(&hit, None));
}

#[test]
fn a_route_for_the_default_bot_never_takes_a_message_sent_to_another_bot() {
    // In a Telegram DM the chat ID is the user's ID for every bot, so a DM route written for the
    // default profile's bot must not re-home what the user sends to another profile's bot.
    let dm = route(json!({"platform": "telegram", "profile": "work", "chat_id": "42"}));
    let source = SessionSource::new("telegram", "42", "dm").with_user("42");
    for default_bot in [None, Some(""), Some("default"), Some(" Default ")] {
        assert!(dm.matches(&source, default_bot), "{default_bot:?}");
    }
    assert!(!dm.matches(&source, Some("personal")));

    let bound = route(json!({
        "platform": "telegram", "profile": "work", "chat_id": "42", "bot_profile": "Personal"
    }));
    assert_eq!(bound.bot_profile.as_deref(), Some("personal"));
    assert!(bound.matches(&source, Some("personal")));
    assert!(!bound.matches(&source, None));
    let default_bound = route(json!({
        "platform": "telegram", "profile": "work", "bot_profile": "default"
    }));
    assert_eq!(default_bound.bot_profile, None);
}

#[test]
fn explicit_null_or_blank_discriminators_never_broaden_a_route() {
    for key in ["guild_id", "chat_id", "thread_id", "user_id", "bot_profile"] {
        for value in [Value::Null, json!(" \t")] {
            let mut raw = json!({"platform":"telegram", "profile":"work"});
            raw[key] = value;
            let (routes, problems) = parse_profile_routes(&[raw]);
            assert!(routes.is_empty());
            assert_eq!(
                problems,
                [format!(
                    "gateway.profile_routes entry 1: {key} is empty, so it is skipped"
                )]
            );
        }
    }
}

#[test]
fn invalid_route_entries_are_reported_and_skipped() {
    let raw = [
        json!("telegram -> work"),
        json!({"platform": "telegram"}),
        json!({"profile": "work"}),
        json!({"platform": "telegram", "profile": "../default"}),
        json!({"platform": "telegram", "profile": "my work"}),
        json!({"platform": "telegram", "profile": "work", "user_id": null}),
        json!({"platform": "telegram", "profile": "work", "user_id": "  "}),
        json!({"platform": "telegram", "profile": "work", "enabled": "no"}),
        json!({"platform": "telegram", "profile": "work", "chat_id": 1.5}),
        json!({"platform": "telegram", "profile": "work", "chat_id": [1]}),
        json!({"platform": ["telegram"], "profile": "work"}),
        json!({"platform": "telegram", "profile": "default", "name": "home", "thread_id": -3}),
    ];
    let (routes, problems) = parse_profile_routes(&raw);
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].profile, "default");
    assert_eq!(routes[0].name, "home");
    assert_eq!(routes[0].thread_id.as_deref(), Some("-3"));
    let skipped =
        |n: usize, why: &str| format!("gateway.profile_routes entry {n}: {why}, so it is skipped");
    assert_eq!(
        problems,
        [
            skipped(1, "it is not a mapping"),
            skipped(2, "it needs both platform and profile"),
            skipped(3, "it needs both platform and profile"),
            skipped(4, "profile is not a valid profile name"),
            skipped(5, "profile is not a valid profile name"),
            skipped(6, "user_id is empty"),
            skipped(7, "user_id is empty"),
            skipped(8, "enabled is not true or false"),
            skipped(9, "chat_id is not text or a whole number"),
            skipped(10, "chat_id is not text or a whole number"),
            skipped(11, "platform is not text or a whole number"),
        ]
    );
}
