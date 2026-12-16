use super::*;

fn cfg(skip: bool) -> Config {
    Config {
        root: PathBuf::from("/repo"),
        remote: "upstream".into(),
        url: "https://example.invalid/up.git".into(),
        revision: "abc123".into(),
        skip_fetch: skip,
    }
}

fn drive(
    config: &Config,
    fail_on: Option<&str>,
    no_remote: bool,
    nextest: bool,
) -> (i32, Vec<String>, String) {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    let code = execute(config, &mut out, &mut |command, _quiet| {
        let line = command.join(" ");
        seen.push(line.clone());
        if line.contains("remote get-url") && no_remote {
            return 2;
        }
        if line == "cargo nextest --version" && !nextest {
            return 101;
        }
        match fail_on {
            Some(needle) if line.contains(needle) => 7,
            _ => 0,
        }
    });
    (code, seen, String::from_utf8(out).unwrap())
}

/// Every call, in order, of a passing run with the remote present and nextest
/// installed. Copied from the `run` lines of `scripts/run-repo-ci.sh` as it was
/// before this command replaced it, not from this crate's source; the quiet
/// remote and nextest probes sit where the script ran them.
const SCRIPT_CALLS: [&str; 27] = [
    "git -C /repo remote get-url upstream",
    "git -C /repo fetch --no-tags --depth=1 upstream +abc123:refs/remotes/upstream/parity-reference",
    "bash scripts/run-python-parity-governance-tests.sh",
    "cargo run --locked -q -p hermes-parity-tools -- generate-parity-matrix --local-ref HEAD --upstream-branch parity-reference --no-fetch",
    "cargo run --locked -q -p hermes-parity-tools -- generate-workstream-status --upstream-ref upstream/parity-reference --no-fetch",
    "cargo run --locked -q -p hermes-parity-tools -- generate-test-intent-mapping",
    "cargo run --locked -q -p hermes-parity-tools -- validate-intentional-divergence --check --allow-warnings --upstream-ref upstream/parity-reference --no-fetch",
    "cargo run --locked -q -p hermes-parity-tools -- generate-test-coverage-audit",
    "cargo run --locked -q -p hermes-parity-tools -- generate-test-coverage-audit --check",
    "cargo run --locked -q -p hermes-parity-tools -- generate-adapter-matrix",
    "cargo run --locked -q -p hermes-parity-tools -- generate-shared-diff-backlog --local-ref HEAD --no-fetch --upstream-branch parity-reference",
    "cargo run --locked -q -p hermes-parity-tools -- generate-upstream-patch-queue --local-ref HEAD --max-commits 0 --upstream-branch parity-reference --no-fetch --cursor=",
    "cargo run --locked -q -p hermes-parity-tools -- generate-global-parity-proof",
    "cargo run --locked -q -p hermes-parity-tools -- generate-release-readiness-summary --check",
    "cargo fmt --all --check",
    "bash scripts/clippy-warning-gate.sh --check",
    "cargo test -p hermes-source-parity-tests --test rust_module_size_policy -- --nocapture",
    "bash scripts/check-runtime-placeholders.sh",
    "cargo nextest --version",
    "cargo nextest run --locked --workspace --no-fail-fast",
    "cargo test --workspace --locked --doc",
    "cargo run --locked -q -p hermes-parity-tools -- check-fork-carry",
    "cargo run --locked -q -p hermes-parity-tools -- run-upstream-slash-parity-gate --upstream-ref upstream/parity-reference",
    "cargo run --locked -q -p hermes-parity-tools -- run-upstream-surface-coverage-gate --repo-root . --upstream-ref upstream/parity-reference --local-ref HEAD",
    "cargo test -p hermes-source-parity-tests --test global_parity_governance",
    "python3 -m py_compile scripts/upstream_webhook_sync.py",
    "python3 -m py_compile scripts/publish_automation_summary.py",
];

/// The argument vectors a run passes to the runner, in order.
fn calls(config: &Config, no_remote: bool, nextest: bool) -> Vec<Vec<String>> {
    let mut seen = Vec::new();
    let code = execute(config, &mut Vec::new(), &mut |command, _quiet| {
        seen.push(command.to_vec());
        let line = command.join(" ");
        i32::from(
            (no_remote && line.contains("remote get-url"))
                || (!nextest && line == "cargo nextest --version"),
        )
    });
    assert_eq!(code, 0);
    seen
}

fn split(lines: &[&str]) -> Vec<Vec<String>> {
    lines
        .iter()
        .map(|line| line.split_whitespace().map(str::to_string).collect())
        .collect()
}

#[test]
fn runs_exactly_the_old_scripts_calls_in_order() {
    assert_eq!(calls(&cfg(false), false, true), split(&SCRIPT_CALLS));

    // Remote missing and nextest absent: the script added the remote before the
    // fetch and ran plain `cargo test --workspace` in place of the 2 nextest steps.
    let mut expected = SCRIPT_CALLS.to_vec();
    expected.insert(
        1,
        "git -C /repo remote add upstream https://example.invalid/up.git",
    );
    expected.splice(20..22, ["cargo test --workspace"]);
    assert_eq!(calls(&cfg(false), true, false), split(&expected));

    // Skipping the fetch drops only the 2 git calls.
    assert_eq!(calls(&cfg(true), false, true), split(&SCRIPT_CALLS[2..]));
}

#[test]
fn a_non_default_remote_and_url_reach_every_call_that_names_them() {
    let fork = Config {
        remote: "fork".into(),
        url: "https://example.invalid/fork.git".into(),
        ..cfg(false)
    };
    let mut expected = split(&SCRIPT_CALLS);
    for token in expected.iter_mut().flatten() {
        if *token == "upstream" {
            *token = "fork".into();
        } else {
            *token = token.replace("upstream/parity-reference", "fork/parity-reference");
        }
    }
    expected.insert(
        1,
        split(&["git -C /repo remote add fork https://example.invalid/fork.git"]).remove(0),
    );
    assert_eq!(calls(&fork, true, true), expected);
}

#[test]
fn supported_platforms_include_linux_macos_and_windows() {
    assert_eq!(check_platform("linux"), Ok(()));
    assert_eq!(check_platform("macos"), Ok(()));
    assert_eq!(check_platform("windows"), Ok(()));
    assert!(check_platform("plan9").unwrap_err().contains("unsupported"));
}

#[test]
fn resolve_program_honours_parity_python_python3_probe_and_windows_bash() {
    let custom = |name: &str| (name == "PARITY_PYTHON").then(|| "/custom/python3.12".to_string());
    let none = |_: &str| None;
    assert_eq!(
        resolve_python3_with(&custom, &|c| c == "/custom/python3.12").unwrap(),
        "/custom/python3.12"
    );
    assert!(resolve_python3_with(&custom, &|_| false)
        .unwrap_err()
        .contains("is not a working Python 3 executable"));
    assert!(!is_python3_executable(
        "hermes-nonexistent-python-binary-xyz"
    ));
    assert_eq!(
        resolve_python3_with(&none, &|c| c == "python3").unwrap(),
        "python3"
    );
    assert!(resolve_python3_with(&none, &|_| false)
        .unwrap_err()
        .contains("PARITY_PYTHON"));
    assert_eq!(
        resolve_program("python3", &custom, None),
        "/custom/python3.12"
    );
    assert_eq!(resolve_program("python3", &none, Some("python")), "python");
    assert_eq!(resolve_program("cargo", &none, None), "cargo");
    assert_eq!(
        spawn_with_python(
            Path::new("."),
            &argv(&["hermes-nonexistent-tool-xyz"]),
            true,
            Some("python")
        ),
        127
    );
    #[cfg(windows)]
    {
        assert_eq!(
            resolve_python3_with(&none, &|c| c == "python").unwrap(),
            "python"
        );
        assert_eq!(
            resolve_program("bash", &none, None),
            crate::script_helpers::bash()
        );
    }
    #[cfg(not(windows))]
    {
        assert_eq!(resolve_program("bash", &none, None), "bash");
    }
}

#[test]
fn is_python3_executable_accepts_zero_exit_and_rejects_missing() {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(windows)]
    let script = {
        let path = dir.path().join("fake_py.cmd");
        std::fs::write(&path, "@exit /b 0\r\n").unwrap();
        path
    };
    #[cfg(not(windows))]
    let script = {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.path().join("fake_py");
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    assert!(is_python3_executable(script.to_str().unwrap()));
    assert!(!is_python3_executable(
        "hermes-nonexistent-python-binary-xyz"
    ));
    assert_eq!(
        resolve_platform_program("bash", Some("/win/bash.exe")),
        "/win/bash.exe"
    );
    assert_eq!(
        resolve_platform_program("cargo", Some("/win/bash.exe")),
        "cargo"
    );
    assert_eq!(resolve_platform_program("bash", None), "bash");
    let script_str = script.to_str().unwrap().to_string();
    let with_script = move |name: &str| (name == "PARITY_PYTHON").then(|| script_str.clone());
    assert_eq!(
        resolve_host_python3("windows", &with_script, &is_python3_executable),
        Ok(Some(script.to_str().unwrap().to_string()))
    );
    assert_eq!(
        resolve_host_python3("linux", &with_script, &is_python3_executable),
        Ok(None)
    );
}

/// Commands that the hosted job and local runner execute in the same form.
const SHARED_GATES: [&str; 19] = [
    "bash scripts/run-python-parity-governance-tests.sh",
    "cargo run --locked -q -p hermes-parity-tools -- generate-parity-matrix --local-ref HEAD",
    "cargo run --locked -q -p hermes-parity-tools -- generate-workstream-status",
    "cargo run --locked -q -p hermes-parity-tools -- generate-test-intent-mapping",
    "cargo run --locked -q -p hermes-parity-tools -- generate-test-coverage-audit --check",
    "cargo run --locked -q -p hermes-parity-tools -- generate-adapter-matrix",
    "cargo run --locked -q -p hermes-parity-tools -- validate-intentional-divergence --check --allow-warnings",
    "cargo run --locked -q -p hermes-parity-tools -- generate-shared-diff-backlog --local-ref HEAD --no-fetch",
    "cargo run --locked -q -p hermes-parity-tools -- generate-upstream-patch-queue --local-ref HEAD --max-commits 0",
    "cargo run --locked -q -p hermes-parity-tools -- generate-global-parity-proof",
    "cargo fmt --all --check",
    "bash scripts/clippy-warning-gate.sh --check",
    "cargo test -p hermes-source-parity-tests --test rust_module_size_policy -- --nocapture",
    "bash scripts/check-runtime-placeholders.sh",
    "cargo test --workspace --locked --doc",
    "cargo run --locked -q -p hermes-parity-tools -- check-fork-carry",
    "cargo test -p hermes-source-parity-tests --test global_parity_governance",
    "cargo run --locked -q -p hermes-parity-tools -- run-upstream-slash-parity-gate --upstream-ref",
    "cargo run --locked -q -p hermes-parity-tools -- run-upstream-surface-coverage-gate --repo-root . --upstream-ref",
];

#[test]
fn every_hosted_test_job_gate_runs_as_a_whole_command() {
    let workflow = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/ci.yml"),
    )
    .unwrap()
    .replace("\r\n", "\n");
    let run: Vec<String> = calls(&cfg(false), false, true)
        .iter()
        .map(|call| call.join(" "))
        .collect();
    // CI builds the same locked workspace separately to reuse it for fork carry.
    assert!(run
        .iter()
        .any(|line| line == "cargo nextest run --locked --workspace --no-fail-fast"));
    const PARITY_RUN_PREFIX: &str = "cargo run --locked -q -p hermes-parity-tools -- ";
    // CI builds hermes-parity-tools once with --locked and invokes the built binary directly.
    for command in [
        "cargo build --locked -p hermes-parity-tools",
        r#"cargo metadata --locked --format-version 1 > "$metadata/cargo.json""#,
        r#"cargo nextest list --locked --workspace --list-type binaries-only --message-format json > "$metadata/binaries.json""#,
        r#"cargo nextest run --binaries-metadata "$RUNNER_TEMP/fork-carry/binaries.json" --cargo-metadata "$RUNNER_TEMP/fork-carry/cargo.json" --no-fail-fast"#,
        r#"./target/debug/hermes-parity-tools check-fork-carry --nextest-metadata "$RUNNER_TEMP/fork-carry""#,
    ] {
        assert!(
            workflow
                .lines()
                .any(|line| line.trim().trim_start_matches("run: ") == command),
            "ci.yml lacks: {command}"
        );
    }
    for gate in SHARED_GATES {
        let in_workflow = if let Some(subcmd) = gate.strip_prefix(PARITY_RUN_PREFIX) {
            workflow.contains(&format!("./target/debug/hermes-parity-tools {subcmd}"))
                || workflow.contains(&format!("\"$pt\" {subcmd}"))
        } else {
            workflow.contains(gate)
        };
        assert!(in_workflow, "ci.yml lacks: {gate}");
        assert!(
            run.iter()
                .any(|line| line == gate || line.starts_with(&format!("{gate} "))),
            "run-repo-ci does not run: {gate}"
        );
    }
}

#[test]
fn passes_in_order_with_fetch_and_nextest() {
    let (code, seen, out) = drive(&cfg(false), None, false, true);
    assert_eq!(code, 0);
    assert_eq!(seen[0], "git -C /repo remote get-url upstream");
    assert_eq!(
        seen[1],
        "git -C /repo fetch --no-tags --depth=1 upstream +abc123:refs/remotes/upstream/parity-reference"
    );
    assert_eq!(
        seen[2],
        "bash scripts/run-python-parity-governance-tests.sh"
    );
    let probe = seen
        .iter()
        .position(|line| line == "cargo nextest --version")
        .unwrap();
    assert_eq!(
        seen[probe - 1],
        "bash scripts/check-runtime-placeholders.sh"
    );
    assert_eq!(
        seen[probe + 1],
        "cargo nextest run --locked --workspace --no-fail-fast"
    );
    assert!(seen.contains(&"cargo test --workspace --locked --doc".to_string()));
    assert!(!seen.contains(&"cargo test --workspace".to_string()));
    assert_eq!(
        seen.last().unwrap(),
        "python3 -m py_compile scripts/publish_automation_summary.py"
    );
    assert!(out.starts_with("\n[repo-ci] git -C /repo fetch"));
    assert!(out.ends_with("\n[repo-ci] PASS\n"));
}

#[test]
fn adds_a_missing_remote_before_fetching() {
    let (code, seen, _) = drive(&cfg(false), None, true, true);
    assert_eq!(code, 0);
    assert_eq!(
        seen[1],
        "git -C /repo remote add upstream https://example.invalid/up.git"
    );
    assert!(seen[2].starts_with("git -C /repo fetch"));
}

#[test]
fn a_failed_remote_add_or_fetch_ends_the_run_with_its_code() {
    let (code, seen, out) = drive(&cfg(false), Some("remote add"), true, true);
    assert_eq!((code, seen.len()), (7, 2));
    assert!(!out.contains("PASS"));
    let (code, seen, _) = drive(&cfg(false), Some("fetch"), false, true);
    assert_eq!((code, seen.len()), (7, 2));
}

#[test]
fn skip_fetch_uses_the_existing_ref_and_plain_tests_without_nextest() {
    let (code, seen, out) = drive(&cfg(true), None, false, false);
    assert_eq!(code, 0);
    assert!(out
        .starts_with("[repo-ci] skipping upstream fetch; using upstream/parity-reference as-is\n"));
    assert!(seen.iter().all(|line| !line.starts_with("git ")));
    assert!(seen.contains(&"cargo test --workspace".to_string()));
    assert!(!seen.iter().any(|line| line.contains("nextest run")));
}

#[test]
fn the_first_failing_step_ends_the_run_with_its_code() {
    let (code, seen, out) = drive(&cfg(true), Some("generate-adapter-matrix"), false, true);
    assert_eq!(code, 7);
    assert!(seen.last().unwrap().ends_with("generate-adapter-matrix"));
    assert!(!out.contains("PASS"));
}

#[test]
fn gates_receive_the_upstream_ref_and_branch() {
    let plan = steps("fork/parity-reference");
    let lines: Vec<String> = plan.iter().map(|step| step.join(" ")).collect();
    assert!(lines.contains(&"cargo run --locked -q -p hermes-parity-tools -- generate-workstream-status --upstream-ref fork/parity-reference --no-fetch".to_string()));
    assert!(lines.contains(&"cargo run --locked -q -p hermes-parity-tools -- generate-parity-matrix --local-ref HEAD --upstream-branch parity-reference --no-fetch".to_string()));
    assert!(lines.contains(&"cargo run --locked -q -p hermes-parity-tools -- run-upstream-surface-coverage-gate --repo-root . --upstream-ref fork/parity-reference --local-ref HEAD".to_string()));
    assert_eq!(plan.len(), 23);
}

#[test]
fn environment_overrides_defaults_and_empty_counts_as_unset() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("docs/parity")).unwrap();
    std::fs::write(dir.path().join(PIN), " ab\ncd \n").unwrap();
    let mut err = Vec::new();
    let none = |_: &str| None;
    let base = config(dir.path(), false, &none, &mut err).unwrap();
    assert_eq!(
        (base.revision.as_str(), base.remote.as_str()),
        ("abcd", "upstream")
    );
    assert_eq!(base.url, "https://github.com/NousResearch/hermes-agent.git");
    assert!(!base.skip_fetch && err.is_empty());

    let table = [
        ("UPSTREAM_REVISION", "main"),
        ("UPSTREAM_REMOTE", ""),
        ("UPSTREAM_URL", "u"),
        ("SKIP_UPSTREAM_FETCH", "true"),
        ("UPSTREAM_REF", "x"),
    ];
    let env = |name: &str| {
        table
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_string())
    };
    let custom = config(dir.path(), false, &env, &mut err).unwrap();
    assert_eq!(
        (
            custom.revision.as_str(),
            custom.remote.as_str(),
            custom.url.as_str()
        ),
        ("main", "upstream", "u")
    );
    assert!(custom.skip_fetch);
    assert!(String::from_utf8(err)
        .unwrap()
        .contains("UPSTREAM_REF is ignored"));

    let flag = config(dir.path(), true, &none, &mut Vec::new()).unwrap();
    assert!(flag.skip_fetch);
}

#[test]
fn a_missing_pin_file_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let none = |_: &str| None;
    assert!(config(dir.path(), false, &none, &mut Vec::new()).is_err());
}

#[test]
fn spawn_reports_exit_codes_and_launch_failures() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    assert_eq!(spawn(here, &argv(&[&cargo, "--version"]), true), 0);
    assert_eq!(spawn(here, &argv(&[&cargo, "--no-such-flag-xyz"]), true), 1);
    assert_eq!(
        spawn(here, &argv(&["definitely-not-a-command-xyz"]), true),
        127
    );
    assert_eq!(
        spawn(here, &argv(&["definitely-not-a-command-xyz"]), false),
        127
    );
}

#[cfg(unix)]
#[test]
fn a_command_that_cannot_run_exits_126() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-executable");
    std::fs::write(&file, "#!/bin/sh\n").unwrap();
    let path = file.display().to_string();
    assert_eq!(spawn(dir.path(), &argv(&[&path]), true), 126);
}

#[cfg(unix)]
#[test]
fn a_signalled_step_reports_128_plus_the_signal() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(
        spawn(here, &argv(&["sh", "-c", "kill -TERM $$"]), true),
        143
    );
}
