//! Home selection and path helpers.

use super::*;

#[test]
fn hermes_home_respects_env() {
    // Ensure helper always yields a concrete path.
    let home = hermes_home();
    assert!(!home.as_os_str().is_empty());
}

/// Combined test for all path helpers.
///
/// Environment-variable mutations are not thread-safe, so we test
/// both "derived paths" and "explicit home" in a single test to
/// avoid races with parallel test threads.
#[test]
fn derived_paths_and_explicit_home() {
    let _guard = crate::managed_gateway::test_lock::lock();
    let original = std::env::var_os("HERMES_HOME");
    let original_ultra = std::env::var_os("REFORMED_AGENT_HOME");

    // -- Part 1: derived paths are consistent --
    std::env::set_var("HERMES_HOME", "/tmp/hermes-path-test");
    let home = hermes_home();
    assert_eq!(home, PathBuf::from("/tmp/hermes-path-test"));
    assert_eq!(state_dir(None), home);
    assert_eq!(config_path(), home.join("config.yaml"));
    assert_eq!(cli_config_path(), home.join("cli-config.yaml"));
    assert_eq!(gateway_json_path(), home.join("gateway.json"));
    assert_eq!(gateway_pid_path(), home.join("gateway.pid"));
    assert_eq!(memory_path(), home.join("MEMORY.md"));
    assert_eq!(user_path(), home.join("USER.md"));
    assert_eq!(skills_dir(), home.join("skills"));
    assert_eq!(sessions_dir(), home.join("sessions"));
    assert_eq!(cron_dir(), home.join("cron"));
    assert_eq!(env_path(), home.join(".env"));

    // -- Part 2: explicit home override --
    std::env::set_var("HERMES_HOME", "/tmp/test-hermes");
    assert_eq!(hermes_home(), PathBuf::from("/tmp/test-hermes"));
    assert_eq!(config_path(), PathBuf::from("/tmp/test-hermes/config.yaml"));

    // -- Part 3: ultra env alias works when HERMES_HOME is absent --
    std::env::remove_var("HERMES_HOME");
    std::env::set_var("REFORMED_AGENT_HOME", "/tmp/test-reformed-agent");
    assert_eq!(hermes_home(), PathBuf::from("/tmp/test-reformed-agent"));
    assert_eq!(
        config_path(),
        PathBuf::from("/tmp/test-reformed-agent/config.yaml")
    );
    std::env::remove_var("REFORMED_AGENT_HOME");

    restore_var("HERMES_HOME", original);
    restore_var("REFORMED_AGENT_HOME", original_ultra);
}

fn restore_var(key: &str, value: Option<std::ffi::OsString>) {
    match value {
        Some(value) => std::env::set_var(key, value),
        None => std::env::remove_var(key),
    }
}

/// Runs `body` with `HOME` set to a fresh folder and neither home variable set.
fn with_clean_home(body: impl FnOnce(&Path)) {
    let _guard = crate::managed_gateway::test_lock::lock();
    let saved: Vec<(&str, Option<std::ffi::OsString>)> = [
        "HOME",
        "USERPROFILE",
        "HERMES_HOME",
        "REFORMED_AGENT_HOME",
        "HERMES_AGENT_ULTRA_HOME",
    ]
    .into_iter()
    .map(|key| (key, std::env::var_os(key)))
    .collect();
    let tmp = tempfile::tempdir().expect("tempdir");
    std::env::set_var("HOME", tmp.path());
    std::env::remove_var("HERMES_HOME");
    std::env::remove_var("REFORMED_AGENT_HOME");
    std::env::remove_var("HERMES_AGENT_ULTRA_HOME");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(tmp.path())));
    for (key, value) in saved {
        restore_var(key, value);
    }
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn the_profile_uses_userprofile_when_home_is_absent() {
    with_clean_home(|user_home| {
        std::env::remove_var("HOME");
        std::env::set_var("USERPROFILE", user_home);
        assert_eq!(hermes_home(), user_home.join(".reformed-agent"));
    });
}

#[test]
fn an_unconfigured_default_needs_a_choice_until_a_profile_is_selected() {
    with_clean_home(|user_home| {
        assert!(needs_profile_choice());
        let own = user_home.join(".reformed-agent");
        std::fs::create_dir(&own).unwrap();
        std::fs::write(own.join("SOUL.md"), "starter").unwrap();
        assert!(needs_profile_choice());
        std::fs::write(own.join("state.db"), []).unwrap();
        assert!(!needs_profile_choice());
        std::fs::remove_file(own.join("state.db")).unwrap();
        std::env::set_var("REFORMED_AGENT_HOME", user_home.join("selected"));
        assert!(!needs_profile_choice());
    });
}

/// Every path under `root`, without following links.
fn tree(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            }
            found.push(entry.path());
        }
    }
    found.sort();
    found
}

fn with_data(home: &Path) {
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(home.join("config.yaml"), "kept").unwrap();
}

/// The home each starting state selects. Selecting never creates, moves or
/// deletes anything, and an empty new home (as a lock file or one launch
/// leaves) does not end the earlier home's adoption.
#[test]
fn the_home_is_selected_once_at_start_for_every_state() {
    type Row = (&'static str, fn(&Path), &'static str);
    let rows: [Row; 11] = [
        (
            "only the earlier home",
            |h| with_data(&h.join(EARLIER_HOME_DIR)),
            ".hermes-agent-ultra (HERMES_HOME set) with notice",
        ),
        (
            "earlier home and an empty new one",
            |h| {
                with_data(&h.join(EARLIER_HOME_DIR));
                std::fs::create_dir(h.join(DEFAULT_HOME_DIR)).unwrap();
                std::fs::write(h.join(DEFAULT_HOME_DIR).join("desktop.lock"), "").unwrap();
                std::fs::create_dir(h.join(DEFAULT_HOME_DIR).join("logs")).unwrap();
            },
            ".hermes-agent-ultra (HERMES_HOME set) with notice to move the new one aside",
        ),
        (
            "earlier home and a new one with data",
            |h| {
                with_data(&h.join(EARLIER_HOME_DIR));
                with_data(&h.join(DEFAULT_HOME_DIR));
            },
            ".reformed-agent",
        ),
        (
            "earlier home and a new one with profiles only",
            |h| {
                with_data(&h.join(EARLIER_HOME_DIR));
                std::fs::create_dir_all(h.join(DEFAULT_HOME_DIR).join("profiles/work")).unwrap();
            },
            ".reformed-agent",
        ),
        (
            "only the new home",
            |h| with_data(&h.join(DEFAULT_HOME_DIR)),
            ".reformed-agent",
        ),
        ("neither", |_| {}, ".reformed-agent"),
        (
            "an empty earlier home",
            |h| std::fs::create_dir(h.join(EARLIER_HOME_DIR)).unwrap(),
            ".reformed-agent",
        ),
        (
            "the earlier name as a file",
            |h| std::fs::write(h.join(EARLIER_HOME_DIR), "").unwrap(),
            ".reformed-agent",
        ),
        (
            "the earlier variable set",
            |h| {
                with_data(&h.join(EARLIER_HOME_DIR));
                std::env::set_var("HERMES_AGENT_ULTRA_HOME", h.join("chosen"));
            },
            "chosen (HERMES_HOME set)",
        ),
        (
            "the earlier variable under the new one",
            |h| {
                std::env::set_var("REFORMED_AGENT_HOME", h.join("chosen"));
                std::env::set_var("HERMES_AGENT_ULTRA_HOME", h.join("other"));
            },
            "chosen",
        ),
        (
            "adoption declined by naming the new home",
            |h| {
                with_data(&h.join(EARLIER_HOME_DIR));
                std::env::set_var("REFORMED_AGENT_HOME", h.join(DEFAULT_HOME_DIR));
            },
            ".reformed-agent",
        ),
    ];
    #[cfg(unix)]
    let linked: [Row; 2] = [
        (
            "the earlier home linked into upstream's",
            |h| {
                with_data(&h.join(".hermes"));
                std::os::unix::fs::symlink(h.join(".hermes"), h.join(EARLIER_HOME_DIR)).unwrap();
            },
            "refused naming the earlier home",
        ),
        (
            "the new home linked into upstream's beside the earlier one",
            |h| {
                with_data(&h.join(".hermes"));
                std::os::unix::fs::symlink(h.join(".hermes"), h.join(DEFAULT_HOME_DIR)).unwrap();
                with_data(&h.join(EARLIER_HOME_DIR));
            },
            "refused naming the earlier home",
        ),
    ];
    #[cfg(not(unix))]
    let linked: [Row; 0] = [];
    let mut wrong = Vec::new();
    for (state, setup, want) in rows.into_iter().chain(linked) {
        with_clean_home(|h| {
            setup(h);
            let before = tree(h);
            let earlier = h.join(EARLIER_HOME_DIR).display().to_string();
            let got = match select_home_at_start() {
                Ok(notice) => format!(
                    "{}{}{}",
                    hermes_home().strip_prefix(h).unwrap().display(),
                    if std::env::var_os("HERMES_HOME").is_some() {
                        " (HERMES_HOME set)"
                    } else {
                        ""
                    },
                    match notice {
                        Some(n)
                            if n.contains(&earlier)
                                && n.contains(&format!(
                                    "set REFORMED_AGENT_HOME={} for one run of reformed setup",
                                    h.join(DEFAULT_HOME_DIR).display()
                                ))
                                && !n.contains('\n') =>
                        {
                            if n.contains("aside") {
                                " with notice to move the new one aside"
                            } else {
                                " with notice"
                            }
                        }
                        _ => "",
                    },
                ),
                Err(refusal) if refusal.contains(&earlier) => {
                    "refused naming the earlier home".into()
                }
                Err(refusal) => format!("refused: {refusal}"),
            };
            if got != want {
                wrong.push(format!("{state}: got '{got}', want '{want}'"));
            }
            if tree(h) != before {
                wrong.push(format!("{state}: the user's home changed"));
            }
        });
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn a_profile_choice_names_the_earlier_home_when_it_exists() {
    with_clean_home(|h| {
        assert!(!profile_choice_message().contains(EARLIER_HOME_DIR));
        // Keys but no configuration: the new home is in use and unconfigured.
        std::fs::create_dir(h.join(DEFAULT_HOME_DIR)).unwrap();
        std::fs::write(h.join(DEFAULT_HOME_DIR).join(".env"), "KEY=1").unwrap();
        with_data(&h.join(EARLIER_HOME_DIR));
        assert_eq!(select_home_at_start(), Ok(None));
        assert!(needs_profile_choice());
        let message = profile_choice_message();
        assert!(
            message.contains(&format!(
                "HERMES_HOME={}",
                h.join(EARLIER_HOME_DIR).display()
            )),
            "{message}"
        );
    });
}

#[test]
fn an_adopted_earlier_home_is_named_with_how_to_move_it() {
    with_clean_home(|user_home| {
        let own = user_home.join(DEFAULT_HOME_DIR);
        let earlier = user_home.join(EARLIER_HOME_DIR);
        with_data(&earlier);
        let notice = select_home_at_start().unwrap().unwrap();
        assert!(notice.contains(&own.display().to_string()));
        assert_eq!(hermes_home(), earlier);
        assert!(!needs_profile_choice());
        assert_eq!(
            std::fs::read_to_string(earlier.join("config.yaml")).unwrap(),
            "kept"
        );
    });
}

#[test]
fn hermes_home_never_adopts_upstream_hermes_home() {
    with_clean_home(|user_home| {
        std::fs::create_dir_all(user_home.join(".hermes")).unwrap();
        assert!(select_home_at_start().is_ok());
        assert_eq!(hermes_home(), user_home.join(".reformed-agent"));
    });
}

#[test]
fn hermes_home_variable_still_wins_over_both_defaults() {
    with_clean_home(|user_home| {
        std::fs::create_dir_all(user_home.join(".hermes")).unwrap();
        std::fs::create_dir_all(user_home.join(".reformed-agent")).unwrap();
        let chosen = user_home.join("chosen");
        std::env::set_var("HERMES_HOME", &chosen);
        assert_eq!(hermes_home(), chosen);
        std::env::set_var("HERMES_HOME", user_home.join(".hermes"));
        assert_eq!(hermes_home(), user_home.join(".hermes"));
    });
}

#[cfg(unix)]
#[test]
fn an_own_home_linked_into_upstreams_is_refused() {
    with_clean_home(|user_home| {
        assert!(select_home_at_start().is_ok(), "no homes");
        let upstream = user_home.join(".hermes");
        std::fs::create_dir_all(upstream.join("profiles")).unwrap();
        assert!(select_home_at_start().is_ok(), "upstream only");
        let own = user_home.join(".reformed-agent");
        for target in [upstream.clone(), upstream.join("profiles")] {
            std::os::unix::fs::symlink(&target, &own).unwrap();
            let err = select_home_at_start().expect_err("linked into upstream");
            assert!(err.contains(&own.display().to_string()), "{err}");
            assert!(
                err.contains(&format!("HERMES_HOME={}", upstream.display())),
                "{err}"
            );
            std::fs::remove_file(&own).unwrap();
        }
        std::os::unix::fs::symlink(&upstream, &own).unwrap();
        std::env::set_var("HERMES_HOME", &upstream);
        assert_eq!(select_home_at_start(), Ok(None), "explicit HERMES_HOME");
        std::env::remove_var("HERMES_HOME");
    });
}

#[test]
fn upstream_home_notice_only_before_the_own_home_exists() {
    with_clean_home(|user_home| {
        assert_eq!(select_home_at_start(), Ok(None), "no upstream home");

        std::fs::create_dir_all(user_home.join(".hermes")).unwrap();
        let notice = select_home_at_start().unwrap().expect("notice");
        assert!(!notice.contains('\n'));
        assert!(notice.contains(&user_home.join(".reformed-agent").display().to_string()));
        assert!(notice.contains(&format!(
            "HERMES_HOME={}",
            user_home.join(".hermes").display()
        )));

        std::env::set_var("HERMES_HOME", user_home.join("chosen"));
        assert_eq!(select_home_at_start(), Ok(None), "HERMES_HOME set");
        std::env::remove_var("HERMES_HOME");

        std::fs::create_dir_all(user_home.join(".reformed-agent")).unwrap();
        assert_eq!(select_home_at_start(), Ok(None), "own home exists");
    });
}

#[test]
fn hermes_home_expands_tilde_and_variables() {
    const ROOT_VAR: &str = "HERMES_PATHS_TEST_ROOT";
    let _guard = crate::managed_gateway::test_lock::lock();
    let original = std::env::var_os("HERMES_HOME");
    let original_ultra = std::env::var_os("REFORMED_AGENT_HOME");
    std::env::set_var(ROOT_VAR, "/tmp/hermes-paths-root");
    std::env::remove_var("HERMES_PATHS_TEST_UNSET");
    let user_home = user_home_dir();
    let root = PathBuf::from("/tmp/hermes-paths-root");

    let cases = [
        ("~", user_home.clone()),
        ("~/profiles/work", user_home.join("profiles/work")),
        ("$HERMES_PATHS_TEST_ROOT/home", root.join("home")),
        ("${HERMES_PATHS_TEST_ROOT}/home", root.join("home")),
        (" $HERMES_PATHS_TEST_ROOT ", root.clone()),
        // Left as written: unset variables, `~user`, a bare `$` and plain paths.
        (
            "$HERMES_PATHS_TEST_UNSET/home",
            PathBuf::from("$HERMES_PATHS_TEST_UNSET/home"),
        ),
        (
            "${HERMES_PATHS_TEST_UNSET}/home",
            PathBuf::from("${HERMES_PATHS_TEST_UNSET}/home"),
        ),
        ("~other/home", PathBuf::from("~other/home")),
        ("/tmp/cost$/${open", PathBuf::from("/tmp/cost$/${open")),
        ("relative/home", PathBuf::from("relative/home")),
    ];
    for (raw, expected) in &cases {
        std::env::set_var("HERMES_HOME", raw);
        assert_eq!(&hermes_home(), expected, "HERMES_HOME={raw:?}");
    }

    // The entry-point rewrite gives direct readers of either variable the same path.
    std::env::set_var("HERMES_HOME", "~/profiles/work");
    std::env::set_var("REFORMED_AGENT_HOME", "~/profiles/ultra");
    normalize_hermes_home_env();
    assert_eq!(
        std::env::var_os("HERMES_HOME").map(PathBuf::from),
        Some(user_home.join("profiles/work"))
    );
    assert_eq!(
        std::env::var_os("REFORMED_AGENT_HOME").map(PathBuf::from),
        Some(user_home.join("profiles/ultra"))
    );
    std::env::set_var("HERMES_HOME", "relative/home");
    normalize_hermes_home_env();
    assert_eq!(std::env::var("HERMES_HOME").unwrap(), "relative/home");
    std::env::set_var("HERMES_HOME", "   ");
    normalize_hermes_home_env();
    assert_eq!(std::env::var("HERMES_HOME").unwrap(), "   ");

    std::env::remove_var(ROOT_VAR);
    restore_var("HERMES_HOME", original);
    restore_var("REFORMED_AGENT_HOME", original_ultra);
}

#[test]
fn profile_names_are_one_lowercase_path_component() {
    let longest = "a".repeat(64);
    for name in ["work", "0", "a_b-c", "9lives", longest.as_str()] {
        assert!(is_profile_name(name), "{name:?}");
    }
    let too_long = "a".repeat(65);
    for name in [
        "",
        "Work",
        "-work",
        "_work",
        "..",
        ".hidden",
        "a/b",
        "a\\b",
        "a.yaml",
        "w o",
        too_long.as_str(),
    ] {
        assert!(!is_profile_name(name), "{name:?}");
    }
}
