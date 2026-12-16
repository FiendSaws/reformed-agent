use std::collections::BTreeMap;

use serde_json::json;
use sha2::Digest;

use super::*;
use crate::multiplex::{PlanStatus, NOT_READ, PARKED_MARKER};

fn assert_no_piece_of(token: &str, out: &str) {
    for start in 0..=token.len() - 6 {
        let piece = &token[start..start + 6];
        assert!(!out.contains(piece), "{piece:?} leaked into:\n{out}");
    }
}

/// Every path under `root`, with a SHA-256 of each file's bytes.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut out = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path.clone());
                out.insert(path, None);
            } else {
                let digest = sha2::Sha256::digest(fs::read(&path).unwrap()).to_vec();
                out.insert(path, Some(digest));
            }
        }
    }
    out
}

#[test]
fn a_clean_plan_lists_each_profile_and_exits_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join(".env"), "TELEGRAM_BOT_TOKEN=default-bot\n").unwrap();
    profile(root, "work", "", "TELEGRAM_BOT_TOKEN=work-bot\n");
    profile(root, "research", "gateway: {standalone: true}\n", "");
    let old = profile(root, "old", "model: {}\n", "");
    fs::write(old.join(PARKED_MARKER), "").unwrap();

    let plan = plan(root);
    assert_eq!(plan.status(), PlanStatus::Clean);
    assert_eq!(plan.status().exit_code(), 0);
    assert_eq!(
        plan.render(),
        format!(
            "Multi-profile gateway plan (dry run: nothing was changed)\n\
             gateway.multiplex_profiles: off\n\
             Served by the default profile's gateway: default, work\n\
             Standalone (keep their own gateway): research\n\
             Parked: old\n\
             \n\
             Result: clean (exit 0)\n\
             {NOT_READ}\n"
        )
    );
    assert_eq!(
        plan.to_json(),
        json!({
            "dry_run": true,
            "status": "clean",
            "multiplex_profiles": false,
            "served": ["default", "work"],
            "standalone": ["research"],
            "parked": ["old"],
            "blockers": [],
            "unresolved": [],
            "notices": [],
            "not_read": NOT_READ,
        })
    );
}

#[test]
fn a_root_without_profiles_or_credentials_is_clean_and_lists_none() {
    let tmp = tempfile::tempdir().unwrap();
    let plan = plan(tmp.path());
    assert_eq!(plan.served, ["default"]);
    let text = plan.render();
    assert!(
        text.contains("Standalone (keep their own gateway): none\nParked: none\n"),
        "{text}"
    );
}

fn duplicate_token_fixture(root: &Path) {
    fs::write(
        root.join(".env"),
        format!("export TELEGRAM_BOT_TOKEN=\"{TOKEN}\"\n"),
    )
    .unwrap();
    // The same token from config.yaml, through a ${VAR} reference, and in a standalone profile.
    profile(
        root,
        "work",
        "platforms:\n  telegram:\n    enabled: true\n    token: '${WORK_TG}'\n",
        &format!("WORK_TG={TOKEN}\n"),
    );
    profile(
        root,
        "solo",
        &format!("gateway: {{standalone: true}}\nplatforms:\n  telegram: {{enabled: true, token: ' {TOKEN} '}}\n"),
        "",
    );
    // One token on another platform is a different bot.
    profile(root, "chat", "", &format!("DISCORD_BOT_TOKEN={TOKEN}\n"));
    // A disabled platform with no credential in .env claims nothing.
    profile(
        root,
        "quiet",
        &format!("platforms:\n  telegram: {{enabled: false, token: '{TOKEN}'}}\n"),
        "",
    );
}

#[test]
fn duplicate_tokens_are_blockers_that_name_profiles_and_keys_but_never_values() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    duplicate_token_fixture(root);

    let plan = plan(root);
    let blocker = |other: &str| {
        format!(
            "profiles 'default' and '{other}' hold the same telegram credential \
             (TELEGRAM_BOT_TOKEN). One bot answers one gateway: give '{other}' its own bot, or \
             remove TELEGRAM_BOT_TOKEN from the profile that should not answer"
        )
    };
    assert_eq!(plan.blockers, [blocker("solo"), blocker("work")]);
    assert!(plan.unresolved.is_empty(), "{:?}", plan.unresolved);
    assert_eq!(plan.status(), PlanStatus::Blocked);
    assert_eq!(plan.status().exit_code(), 4);
    let text = plan.render();
    assert!(
        text.contains("\nBlockers:\n  - profiles 'default' and 'solo'"),
        "{text}"
    );
    assert!(text.contains("Result: blocked (exit 4)"), "{text}");
    assert_no_piece_of(TOKEN, &text);
    assert_no_piece_of(TOKEN, &plan.to_json().to_string());
}

fn unresolved_fixture(root: &Path) {
    fs::write(
        root.join(".env"),
        "DISCORD_BOT_TOKEN=in-default-env\nSLACK_BOT_TOKEN=\n",
    )
    .unwrap();
    profile(
        root,
        "work",
        "platforms:\n  telegram: {enabled: true}\n  slack: {enabled: true, token: '${SLACK_FOR_WORK}'}\n  signal: {enabled: true}\n  api-server: {enabled: true}\n  webhook: {enabled: true}\n  matrix: {enabled: true, access_token: m-token}\n  zulip: {enabled: false}\n",
        "",
    );
    let legacy = profile(root, "legacy", "model: {}\n", "");
    fs::write(legacy.join("cli-config.yaml"), "model: {}\n").unwrap();
    fs::write(legacy.join("gateway.json"), "{}").unwrap();
}

fn expected_unresolved(managed: &Path) -> Vec<String> {
    vec![
        "TELEGRAM_BOT_TOKEN is set in the environment this command runs in but not in the \
             default profile's .env; a gateway started from that environment uses it, and the dry \
             run does not read it"
            .to_string(),
        "legacy: cli-config.yaml can set credentials, and the dry run does not read it".into(),
        "legacy: gateway.json can set credentials, and the dry run does not read it".into(),
        "work: telegram is enabled but TELEGRAM_BOT_TOKEN is in neither its .env nor its \
             config.yaml"
            .into(),
        "work: the slack credential in config.yaml cannot be resolved from this profile's .env"
            .into(),
        "work: the dry run cannot compare credentials for all enabled platforms".into(),
        format!(
            "administrator-managed settings in {} can set credentials for every profile, and \
                 the dry run does not read them",
            managed.display()
        ),
    ]
}

#[test]
fn credentials_the_files_do_not_settle_are_unresolved_never_clean() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    unresolved_fixture(root);
    let managed = tmp.path().join("managed");

    let plan = plan_migration(
        root,
        &["TELEGRAM_BOT_TOKEN", "DISCORD_BOT_TOKEN"],
        Some(managed.as_path()),
    )
    .unwrap();
    assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    assert_eq!(plan.unresolved, expected_unresolved(&managed));
    assert_eq!(plan.status(), PlanStatus::Unresolved);
    assert_eq!(plan.status().exit_code(), 3);
    let text = plan.render();
    assert!(
        text.contains("\nUnresolved:\n  - TELEGRAM_BOT_TOKEN is set"),
        "{text}"
    );
    assert!(text.contains("Result: unresolved (exit 3)"), "{text}");
    assert_eq!(plan.to_json()["status"], "unresolved");

    // A blocker outranks anything unresolved.
    profile(root, "twin", "", "DISCORD_BOT_TOKEN=in-default-env\n");
    assert_eq!(
        plan_migration(root, &[], None).unwrap().status(),
        PlanStatus::Blocked
    );
}

#[test]
fn missing_or_empty_template_values_are_unresolved_and_never_printed() {
    let tmp = tempfile::tempdir().unwrap();
    profile(tmp.path(), "work", &format!(
        "platforms:\n  slack: {{enabled: true, token: '${{{TOKEN}}}'}}\n  telegram: {{enabled: true, token: '${{EMPTY}}'}}\n"
    ), "EMPTY='   '\n");
    let p = plan(tmp.path());
    assert_eq!(p.status(), PlanStatus::Unresolved);
    assert_eq!(p.unresolved.len(), 2);
    assert_no_piece_of(TOKEN, &p.render());
    assert_no_piece_of(TOKEN, &p.to_json().to_string());
}

#[test]
fn only_active_bots_claim_tokens_and_matrix_uses_its_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let switches = "platforms:\n  slack: {enabled: false}\n  weixin: {enabled: false}\n";
    fs::write(root.join("config.yaml"), switches).unwrap();
    let p = plan_migration(root, &["SLACK_BOT_TOKEN", "WEIXIN_TOKEN"], None).unwrap();
    assert_eq!(p.status(), PlanStatus::Clean);
    let env = "SLACK_BOT_TOKEN=test\nWEIXIN_TOKEN=test\nMATRIX_ACCESS_TOKEN=test\n";
    fs::write(root.join(".env"), env).unwrap();
    profile(
        root,
        "work",
        "platforms:\n  matrix: {enabled: true, token: ' ', access_token: test}\n",
        "SLACK_BOT_TOKEN=test\nWEIXIN_TOKEN=test\n",
    );
    let p = plan(root);
    assert!(p.unresolved.is_empty());
    assert_eq!(p.blockers.len(), 1);
    assert!(p.blockers[0].contains("same matrix credential"));
    let active = "platforms:\n  weixin: {enabled: true}\n";
    profile(root, "first", active, env);
    profile(root, "second", active, env);
    assert_eq!(
        plan(root)
            .blockers
            .iter()
            .filter(|s| s.contains("same weixin credential"))
            .count(),
        1
    );
}

#[test]
fn files_that_do_not_load_are_blockers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("config.yaml"),
        "gateway: {multiplex_profiles: true}\nmax_turns: 0\n",
    )
    .unwrap();
    profile(root, "broken", "platforms: [\n", "");
    let unreadable = profile(root, "unreadable", "model: {}\n", "");
    fs::create_dir(unreadable.join(".env")).unwrap();
    let both = profile(root, "both", "max_turns: 0\n", "");
    fs::create_dir(both.join(".env")).unwrap();

    let plan = plan(root);
    let unloadable = |name: &str| {
        format!("{name}: config.yaml does not load, so its settings cannot be checked")
    };
    assert_eq!(
        plan.blockers,
        [
            unloadable("default"),
            unloadable("both"),
            "both: .env cannot be read".to_string(),
            unloadable("broken"),
            "unreadable: .env cannot be read".to_string(),
        ]
    );
    // Without a loadable config the default profile's flag reads as off.
    assert!(!plan.multiplex_profiles);
}

#[test]
fn the_default_profile_reports_its_flag_routes_and_ignored_markers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("config.yaml"),
        "gateway:\n  multiplex_profiles: true\n  standalone: true\n  profile_routes:\n    - {platform: telegram, profile: work, chat_id: 1}\n    - {platform: telegram, profile: default, chat_id: 2}\n    - {platform: slack, profile: research}\n    - {platform: discord, profile: ghost}\n    - {platform: telegram}\n",
    )
    .unwrap();
    fs::write(root.join(PARKED_MARKER), "").unwrap();
    profile(
        root,
        "work",
        "gateway:\n  profile_routes: [{platform: telegram, profile: default}]\n",
        "",
    );
    profile(root, "research", "gateway: {standalone: true}\n", "");

    let plan = plan(root);
    assert!(plan.multiplex_profiles);
    assert_eq!(
        plan.blockers,
        [
            "gateway.profile_routes entry 3: profile would not be served",
            "gateway.profile_routes entry 4: profile would not be served",
            "gateway.profile_routes entry 5: it needs both platform and profile, so it is skipped",
        ]
    );
    assert_eq!(
        plan.notices,
        [
            "default: gateway.parked is ignored on the default profile; stop its gateway instead",
            "default: gateway.standalone is ignored on the default profile, whose gateway is the \
             host",
            "work: gateway.profile_routes is read only from the default profile's config.yaml, \
             so these routes are ignored",
        ]
    );
    assert_eq!(plan.status(), PlanStatus::Blocked);
    let text = plan.render();
    assert!(text.contains("gateway.multiplex_profiles: on\n"), "{text}");
    assert!(
        text.contains("\nNotices:\n  - default: gateway.parked"),
        "{text}"
    );
}

#[test]
fn invalid_profile_folders_are_noticed() {
    let tmp = tempfile::tempdir().unwrap();
    profile(tmp.path(), "Work", "model: {}\n", "");
    assert_eq!(
        plan(tmp.path()).notices,
        ["profiles/Work is not a name --profile can select, so it is not served"]
    );
}

#[test]
fn a_non_list_and_an_unserved_receiving_bot_block_the_plan() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let config = root.join("config.yaml");
    fs::write(
        &config,
        "gateway:\n  profile_routes:\n    - ? [broken, key]\n      : value\n",
    )
    .unwrap();
    assert_eq!(plan(root).blockers, ["gateway.profile_routes entry 1: it contains an unsupported mapping key, so it is skipped"]);
    fs::write(&config, "gateway: {profile_routes: {platform: slack}}\n").unwrap();
    assert_eq!(
        plan(root).blockers,
        ["gateway.profile_routes must be a list of rules"]
    );
    profile(root, "work", "model: {}\n", "");
    profile(root, "solo", "gateway: {standalone: true}\n", "");
    fs::write(&config, "gateway:\n  profile_routes:\n    - {platform: slack, profile: work, bot_profile: solo}\n    - {platform: slack, profile: default, bot_profile: work}\n    - {platform: discord, profile: work, bot_profile: absent, enabled: false}\n").unwrap();
    assert_eq!(
        plan(root).blockers,
        ["gateway.profile_routes entry 1: bot_profile would not be served"]
    );
}

#[test]
fn route_errors_identify_bad_fields_without_echoing_aliases_or_keys() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("config.yaml"),format!(
        "platforms:\n  slack: {{enabled: true, token: &private '{TOKEN}'}}\ngateway:\n  profile_routes:\n    - {{platform: slack, profile: default, bot_profile: *private}}\n    - {{platform: slack, profile: *private}}\n    - {{platform: slack, profile: default, chatid: 1}}\n"
    )).unwrap();
    let p = plan(tmp.path());
    assert_eq!(
        p.blockers,
        [
            "gateway.profile_routes entry 1: bot_profile would not be served",
            "gateway.profile_routes entry 2: profile is not a valid profile name, so it is skipped",
            "gateway.profile_routes entry 3: it contains an unknown field, so it is skipped",
        ]
    );
    assert_no_piece_of(TOKEN, &p.render());
    assert_no_piece_of(TOKEN, &p.to_json().to_string());
}

#[test]
fn startup_repairs_are_used_in_memory_and_platform_aliases_are_private() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let raw = format!("OTHER=abcTELEGRAM_BOT_TOKEN={TOKEN}\n");
    fs::write(root.join(".env"), &raw).unwrap();
    profile(root, "work", &format!(
        "platforms:\n  telegram: {{enabled: true, token: &private '{TOKEN}'}}\n  *private : {{enabled: true}}\n"
    ), "");
    let p = plan(root);
    assert_eq!(p.blockers.len(), 2);
    assert!(p.blockers[0].contains("split concatenated .env assignments"));
    assert!(p.blockers[1].contains("same telegram credential"));
    assert_eq!(p.unresolved.len(), 1);
    assert_no_piece_of(TOKEN, &p.render());
    assert_no_piece_of(TOKEN, &p.to_json().to_string());
    assert_eq!(fs::read_to_string(root.join(".env")).unwrap(), raw);
}

#[test]
fn profiles_with_only_auxiliary_settings_are_not_omitted() {
    let tmp = tempfile::tempdir().unwrap();
    for (name, file) in [("first", "gateway.json"), ("second", "cli-config.yaml")] {
        let home = profile(tmp.path(), name, "", "");
        fs::write(home.join(file), "{}").unwrap();
    }
    let p = plan(tmp.path());
    assert_eq!(p.served, ["default", "first", "second"]);
    assert_eq!(p.unresolved.len(), 2);
    assert_eq!(p.status(), PlanStatus::Unresolved);
}

#[test]
fn ntfy_topic_activates_only_profiles_that_allow_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let env = "NTFY_TOPIC=sample\nNTFY_TOKEN=test\n";
    profile(root, "active", "", env);
    profile(root, "off", "platforms: {ntfy: {enabled: false}}\n", env);
    profile(root, "on", "platforms: {ntfy: {enabled: true}}\n", env);
    profile(root, "empty", "", "NTFY_TOPIC=' '\n");
    let p = plan_migration(root, &["NTFY_TOPIC"], None).unwrap();
    assert_eq!(p.status(), PlanStatus::Unresolved);
    assert_eq!(p.unresolved.len(), 3);
    assert!(p.unresolved[0].starts_with("NTFY_TOPIC is set"));
    assert!(p.unresolved[1].starts_with("active: ntfy is enabled"));
    assert!(p.unresolved[2].starts_with("on: ntfy is enabled"));
}

#[test]
fn disabled_route_to_unserved_profile_stays_clean() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("config.yaml"),
        "gateway:\n  multiplex_profiles: true\n  profile_routes:\n    - {platform: discord, profile: ghost, enabled: false}\n",
    )
    .unwrap();
    let p = plan(root);
    assert!(p.blockers.is_empty(), "{:?}", p.blockers);
    assert_eq!(p.status(), PlanStatus::Clean);
}

#[test]
fn planning_writes_nothing_under_the_home() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join(".env"), format!("TELEGRAM_BOT_TOKEN={TOKEN}\n")).unwrap();
    fs::write(
        root.join("config.yaml"),
        "gateway: {multiplex_profiles: false}\n",
    )
    .unwrap();
    profile(
        root,
        "work",
        "platforms: {telegram: {enabled: true}}\n",
        &format!("TELEGRAM_BOT_TOKEN={TOKEN}\nexport X=1\n"),
    );
    profile(root, "solo", "gateway: {standalone: true}\n", "");
    fs::write(root.join("profiles/aliases.json"), "{}").unwrap();
    let before = snapshot(root);

    let plan = plan(root);
    assert_eq!(plan.status(), PlanStatus::Blocked);
    let _ = (plan.render(), plan.to_json());
    assert_eq!(snapshot(root), before);
}
