use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::Value;

mod support;
use support::rust_test_exists;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_json(path: &str) -> Value {
    let full = repo_root().join(path);
    let raw = std::fs::read_to_string(&full)
        .unwrap_or_else(|e| panic!("failed reading {}: {}", full.display(), e));
    serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("failed parsing {}: {}", full.display(), e))
}

#[test]
fn hermes_cli_manifest_covers_all_backlog_rows_and_references_real_tests() {
    let manifest = read_json("docs/parity/hermes-cli-test-coverage.json");
    let backlog = read_json("docs/parity/shared-diff-backlog.json");

    let manifest_entries = manifest["entries"]
        .as_array()
        .expect("entries should be array");
    let not_covered = manifest_entries
        .iter()
        .filter(|entry| {
            matches!(
                entry["status"].as_str(),
                Some("deferred_not_covered" | "not_rechecked_since_upstream_changed")
            )
        })
        .count();
    assert_eq!(
        manifest["summary"]["covered_paths"].as_u64(),
        Some((manifest_entries.len() - not_covered) as u64),
        "manifest summary covered_paths must count the rows that cite Rust tests"
    );

    let manifest_paths: BTreeSet<String> = manifest_entries
        .iter()
        .map(|entry| entry["path"].as_str().expect("manifest path").to_string())
        .collect();
    assert_eq!(
        manifest_paths.len(),
        manifest_entries.len(),
        "manifest paths must be unique"
    );

    let backlog_paths: BTreeSet<String> = backlog["entries"]
        .as_array()
        .expect("backlog entries should be array")
        .iter()
        .filter(|entry| entry["classification_path"].as_str() == Some("tests/hermes_cli"))
        .map(|entry| entry["path"].as_str().expect("backlog path").to_string())
        .collect();

    assert!(
        backlog_paths.is_subset(&manifest_paths),
        "Hermes CLI coverage manifest must cover all remaining tests/hermes_cli backlog rows; missing: {:?}",
        backlog_paths
            .difference(&manifest_paths)
            .collect::<Vec<_>>()
    );

    for entry in manifest_entries {
        let path = entry["path"].as_str().expect("manifest path");
        // A deferred row cites no test; global_parity_governance checks its reason and count.
        if entry["status"].as_str() == Some("deferred_not_covered") {
            assert_eq!(entry["rust_tests"], Value::Array(Vec::new()), "{path}");
            continue;
        }
        // A row whose upstream file changed after its tests were cited still names real
        // tests, but does not count as covered; global_parity_governance counts it.
        let status = entry["status"].as_str();
        let not_rechecked = status == Some("not_rechecked_since_upstream_changed");
        assert_eq!(
            not_rechecked,
            !entry["not_rechecked_at_pin"].is_null(),
            "{path}: status and not_rechecked_at_pin must agree"
        );
        assert!(
            not_rechecked || status == Some("covered_by_rust_contracts"),
            "{path} should be marked covered_by_rust_contracts, not_rechecked_since_upstream_changed or deferred_not_covered"
        );
        let tests = entry["rust_tests"]
            .as_array()
            .expect("rust_tests should be array");
        assert!(!tests.is_empty(), "{path} must cite at least one Rust test");
        for test in tests {
            let file = test["file"].as_str().expect("rust test file");
            let name = test["name"].as_str().expect("rust test name");
            assert!(
                rust_test_exists(file, name),
                "{path} references missing or non-test Rust function {file}::{name}"
            );
        }
    }
}
