//! Environment overrides, cache invalidation and workspace call-site parity tests for i18n.

use super::*;

#[test]
fn reset_forgets_only_that_home() {
    let _guard = crate::managed_gateway::test_lock::lock();
    let (a, b) = (home(), home());
    for home in [&a, &b] {
        write_overlay(
            home.path(),
            "de.yaml",
            b"gateway: {retry: {no_previous: one}}\n",
        );
        assert_eq!(translate(home.path(), "de", RETRY, &[]), "one");
        assert_eq!(resolve_language_id("pl", home.path()), None);
        write_overlay(
            home.path(),
            "de.yaml",
            b"gateway: {retry: {no_previous: two}}\n",
        );
        write_overlay(home.path(), "pl.yaml", b"a: b\n");
    }
    reset_language_cache(a.path());
    assert_eq!(translate(a.path(), "de", RETRY, &[]), "two");
    assert_eq!(resolve_language_id("pl", a.path()).as_deref(), Some("pl"));
    assert_eq!(translate(b.path(), "de", RETRY, &[]), "one");
    assert_eq!(resolve_language_id("pl", b.path()), None);
}

#[test]
fn hermes_language_overrides_display_language() {
    let _guard = crate::managed_gateway::test_lock::lock();
    let saved = [
        "HERMES_HOME",
        "HERMES_LANGUAGE",
        "HERMES_IGNORE_USER_CONFIG",
    ]
    .map(|k| (k, std::env::var_os(k)));
    let home = home();
    let h = home.path();
    // SAFETY: tests that change the environment hold the crate's test lock.
    unsafe {
        std::env::set_var("HERMES_HOME", h);
        std::env::remove_var("HERMES_LANGUAGE");
    }
    assert_eq!(t(RETRY, &[]), RETRY_EN);

    crate::set_user_config_value(h, "display.language", "de").unwrap();
    assert_eq!(t(RETRY, &[]), RETRY_DE);

    for (env, want) in [
        ("fr", RETRY_FR),
        ("FR_ca", RETRY_FR),
        ("", RETRY_DE),
        ("klingon", RETRY_EN),
        ("../de", RETRY_EN),
    ] {
        // SAFETY: as above.
        unsafe { std::env::set_var("HERMES_LANGUAGE", env) };
        assert_eq!(t(RETRY, &[]), want, "HERMES_LANGUAGE={env:?}");
    }

    // SAFETY: as above.
    unsafe { std::env::remove_var("HERMES_LANGUAGE") };
    crate::set_user_config_value(h, "display.language", "klingon").unwrap();
    assert_eq!(t(RETRY, &[]), RETRY_EN);
    crate::set_user_config_value(h, "display.language", "true").unwrap();
    assert_eq!(t(RETRY, &[]), RETRY_EN);

    write_overlay(h, "en.yaml", b"gateway.retry.no_previous: Custom\n");
    write_overlay(h, "pl.yaml", b"gateway.retry.no_previous: Inne\n");
    reset_language_cache(h);
    assert_eq!(t(RETRY, &[]), "Custom");
    assert_eq!(resolve_language_id("pl", h).as_deref(), Some("pl"));
    // SAFETY: as above.
    unsafe { std::env::set_var("HERMES_IGNORE_USER_CONFIG", "1") };
    let ignored = t(RETRY, &[]);
    let custom = resolve_language_id("pl", h);
    // SAFETY: as above.
    unsafe { std::env::remove_var("HERMES_IGNORE_USER_CONFIG") };
    assert_eq!(ignored, RETRY_EN);
    assert_eq!(custom, None);
    assert_eq!(t(RETRY, &[]), "Custom");

    for (key, value) in saved {
        // SAFETY: as above.
        unsafe {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// Every converted call site: its key, sample values and the English text the code printed
/// before it read the catalogue. A new call site needs a row here.
#[allow(clippy::type_complexity)]
const CALL_SITES: &[(&str, &[(&str, &str)], &str)] = &[
    ("gateway.retry.no_previous", &[], "No previous message to retry."),
    ("gateway.undo.nothing", &[], "Nothing to undo."),
    ("gateway.model.provider_label", &[("provider", "openrouter")], "Provider: openrouter"),
    (
        "gateway.background.started",
        &[("preview", "sum up"), ("task_id", "bg_1")],
        "🔄 Background task started: \"sum up\"\nTask ID: bg_1\nYou can keep chatting — results will appear when done.",
    ),
    ("gateway.queue.usage", &[], "Usage: /queue <prompt>"),
    ("gateway.steer.usage", &[], "Usage: /steer <prompt>"),
    ("platform.discord.picker.switching", &[("model", "gpt-5.4")], "Switching to `gpt-5.4`..."),
    ("platform.discord.command.thread.failed", &[("error", "nope")], "Failed to create thread: nope"),
    (
        "gateway.model.err_switch_failed",
        &[("model", "a:b"), ("error", "boom"), ("current", "c:d")],
        "Model switch to a:b failed (boom); staying on c:d.",
    ),
    ("cli.model.switch_cancelled", &[], "Model switch cancelled."),
    ("cli.commands.snapshot.nothing_to_snapshot", &[], "No state files found to snapshot."),
    ("cli.billing.not_logged_in", &[], "Not logged into Nous Portal."),
    ("cli.billing.monthly_spend_limit", &[], "Monthly spend limit"),
    ("cli.billing.default_ceiling_suffix", &[], " (default ceiling)"),
    ("gateway.diff.no_changes", &[], "No changes."),
    ("platform.teams.summary.title", &[("meeting_id", "m-42")], "Meeting m-42"),
    ("platform.teams.summary.heading", &[], "Summary"),
    ("platform.teams.summary.empty", &[], "No summary available."),
    ("platform.teams.summary.none_item", &[], "None"),
    ("platform.teams.summary.risks", &[], "Risks"),
    ("cli.tui.secret_prompt", &[("var_name", "API_KEY")], "Enter value for API_KEY"),
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// The literal key of every `i18n::t(` call in the workspace's crates.
fn keys_used_in_rust() -> BTreeSet<String> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    rust_files(crates, &mut files);
    let mut keys = BTreeSet::new();
    let call = "i18n::t(";
    for file in files {
        if file.ends_with("hermes-config/src/i18n_tests.rs")
            || file.ends_with("hermes-config/src/i18n_call_sites_tests.rs")
        {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for (at, _) in text.match_indices(call) {
            let rest = text[at + call.len()..].trim_start();
            let literal = rest.strip_prefix('"').unwrap_or_else(|| {
                panic!("{}: catalogue keys must be string literals", file.display())
            });
            keys.insert(literal[..literal.find('"').unwrap()].to_string());
        }
    }
    keys
}

#[test]
fn every_key_used_in_rust_is_in_english_and_renders_the_old_text() {
    let english = bundled("en");
    let used = keys_used_in_rust();
    let missing: Vec<_> = used
        .iter()
        .filter(|key| !english.contains_key(*key))
        .collect();
    assert!(missing.is_empty(), "not in en.yaml: {missing:?}");
    let listed: BTreeSet<String> = CALL_SITES.iter().map(|(key, ..)| key.to_string()).collect();
    assert_eq!(
        used, listed,
        "CALL_SITES must list exactly the keys Rust uses"
    );

    let home = home();
    for (key, values, old) in CALL_SITES {
        let args: Vec<Arg> = values
            .iter()
            .map(|(name, value)| (*name, value as &dyn Display))
            .collect();
        assert_eq!(translate(home.path(), "en", key, &args), *old, "{key}");
    }
}
