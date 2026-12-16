//! The local CI runner (`run-repo-ci` in hermes-parity-tools) mirrors the hosted
//! workflow's gates, and both compare against the pinned upstream revision.
//! That the runner runs every hosted `test`-job gate, whole and in the old
//! script's order, is tested beside it in hermes-parity-tools (`repo_ci_tests.rs`).

use std::fs;
use std::path::PathBuf;

const RUNNER: &str = "crates/hermes-parity-tools/src/repo_ci.rs";

fn read(path: &str) -> String {
    let full = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path);
    fs::read_to_string(&full)
        .unwrap_or_else(|err| panic!("read {}: {err}", full.display()))
        .replace("\r\n", "\n")
}

#[test]
fn repo_ci_runner_exists_and_declares_authority() {
    let text = read(RUNNER);
    assert!(text.contains("repository-local CI contract"));
    assert!(text.contains("hosted GitHub Actions are a convenience mirror"));
    assert!(text.contains(r#""+{}:refs/remotes/{upstream_ref}""#));
    assert!(text.contains("[repo-ci] PASS"));
}

#[test]
fn parity_gates_use_the_pinned_upstream_revision() {
    let revision = read("docs/parity/upstream-reference.txt");
    let revision = revision.trim();
    assert_eq!(revision.len(), 40, "{revision}");
    assert!(revision
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

    let script = read(RUNNER);
    let workflow = read(".github/workflows/ci.yml");
    assert!(script.contains("docs/parity/upstream-reference.txt"));
    assert!(workflow.contains("docs/parity/upstream-reference.txt"));
    // A gate that fetched or named upstream's live main would move with it.
    assert!(!script.contains("refs/heads/main"));
    assert!(!workflow.contains("upstream/main"));
    assert!(!workflow.contains("upstream main"));
}

#[test]
fn scheduled_audit_builds_proof_from_single_revision_pair_before_readiness() {
    let audit = read(".github/workflows/parity-audit.yml");
    assert_eq!(audit.matches("git fetch ").count(), 1);
    assert!(!audit.contains("origin/main"));
    assert!(audit.contains("git worktree add --detach ../hermes-agent \"$upstream_sha\""));
    let commands = [
        "generate-upstream-patch-queue",
        "generate-test-coverage-audit",
        "generate-global-parity-proof",
        "generate-release-readiness-summary",
        "Report fork carry contracts",
        "Bind report artifacts to the audit revisions",
        "Upload parity artifacts",
    ];
    let mut remaining = audit.as_str();
    for command in commands {
        let (_, after) = remaining
            .split_once(command)
            .unwrap_or_else(|| panic!("scheduled audit omitted or reordered {command}"));
        remaining = after;
    }
    assert!(remaining.contains(".sync-reports/parity-audit-snapshot.json"));
    assert!(remaining.contains(".sync-reports/fork-carry-contracts.md"));
}

#[test]
fn readme_names_repo_ci_as_gold_standard() {
    let text = read("README.md");
    assert!(text.contains("Repo-local CI is the authoritative gate"));
    assert!(text.contains("GitHub Actions are a hosted mirror"));
    assert!(text.contains("-p hermes-parity-tools -- run-repo-ci"));
}

#[cfg(unix)]
#[test]
fn rust_ci_classifies_test_inputs_before_documentation() {
    for file in ["ci.yml", "ci-ready.yml", "ci-arm64.yml"] {
        let workflow = read(&format!(".github/workflows/{file}"));
        // A missing classifier output must run the tests, too.
        let output = "needs.changes.outputs.rust_changed";
        assert!(workflow.contains(output), "{file}");
        assert!(
            workflow
                .split(output)
                .skip(1)
                .all(|s| s.starts_with(" != 'false'")),
            "{file}"
        );
        let start = workflow.find("while IFS=").expect("changed paths loop");
        let end = workflow
            .find("done < \"$tmp\"")
            .expect("changed paths input");
        let script = format!(
            "set -e\nrust_changed=false\n{}done < <(printf '%s\\0' \"$@\")\necho \"$rust_changed\"",
            &workflow[start..end]
        );
        for (path, expected) in [
            ("docs/parity/fork-carry-contracts.v1.json", "true"),
            ("docs/parity/test-intent-domains.json", "true"),
            ("docs/parity/upstream-reference.txt", "true"),
            ("docs/architecture/rust-module-size-allowlist.txt", "true"),
            (
                "crates/hermes-parity-tools/src/skill_docs/bundled-head.md",
                "true",
            ),
            ("README.md", "true"),
            ("docs/desktop-chats.md", "false"),
            ("website/sidebars.ts", "false"),
            ("ui-tui/src/index.ts", "false"),
        ] {
            let result = std::process::Command::new("bash")
                .args(["-c", &script, file, path, "docs/guide.md"])
                .output()
                .expect("run workflow path classifier");
            assert!(result.status.success(), "{file} {path}: {result:?}");
            let value = String::from_utf8(result.stdout).unwrap();
            assert_eq!(value.trim(), expected, "{file} {path}");
        }
    }
}

#[test]
fn cross_images_are_pinned_by_digest_for_every_built_target() {
    let workflow = read(".github/workflows/ci-ready.yml");
    let cross = read("Cross.toml");
    let job = &workflow[workflow.find("  cross-build:").expect("cross-build job")..];
    let job = &job[..job.find("\n  macos-build:").unwrap_or(job.len())];
    let targets: Vec<&str> = job
        .lines()
        .filter_map(|line| line.trim().strip_prefix("- "))
        .filter(|item| !item.contains(':') && !item.contains(' '))
        .collect();
    assert!(targets.len() >= 4, "{targets:?}");
    let pinned =
        regex::Regex::new(r#"(?m)^image = "ghcr\.io/cross-rs/([a-z0-9_-]+)@sha256:[0-9a-f]{64}"$"#)
            .unwrap();
    for target in targets {
        let section = format!("[target.{target}]");
        let start = cross
            .find(&section)
            .unwrap_or_else(|| panic!("Cross.toml lacks {section}"));
        let body = &cross[start + section.len()..];
        let body = &body[..body.find("\n[").unwrap_or(body.len())];
        let image = pinned
            .captures(body)
            .unwrap_or_else(|| panic!("{section} has no image pinned by digest"));
        assert_eq!(&image[1], target, "{section} pulls another target's image");
    }
}
