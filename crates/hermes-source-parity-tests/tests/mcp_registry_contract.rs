use std::path::Path;

use serde_json::Value;

fn read_repo_file(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

const EXPECTED_SCHEMA: &str =
    "https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json";
const EXPECTED_NAME: &str = "io.github.yungSNAT/reformed-agent";
const EXPECTED_REPO: &str = "https://github.com/yungSNAT/reformed-agent";
const EXPECTED_TOOLS: [&str; 7] = [
    "session_list",
    "session_read",
    "session_send",
    "events_poll",
    "events_wait",
    "approve",
    "deny",
];

fn workspace_version() -> String {
    let cargo_toml = read_repo_file("Cargo.toml");
    cargo_toml
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("version = \"")
                .and_then(|rest| rest.strip_suffix('"'))
        })
        .expect("Cargo.toml must declare workspace version")
        .to_string()
}

fn is_lower_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[test]
fn server_json_matches_mcp_registry_schema_and_workspace_version() {
    let version = workspace_version();
    let doc: Value = serde_json::from_str(&read_repo_file("server.json"))
        .expect("server.json must be valid JSON");

    assert_eq!(doc["$schema"].as_str(), Some(EXPECTED_SCHEMA));
    assert_eq!(doc["name"].as_str(), Some(EXPECTED_NAME));
    assert_eq!(doc["title"].as_str(), Some("Reformed Agent"));
    let description = doc["description"]
        .as_str()
        .expect("server.json must include description");
    assert!(!description.trim().is_empty());
    assert!(
        description.chars().count() <= 100,
        "MCP Registry description must be <= 100 chars, got {}",
        description.chars().count()
    );
    assert_eq!(doc["repository"]["url"].as_str(), Some(EXPECTED_REPO));
    assert_eq!(doc["repository"]["source"].as_str(), Some("github"));
    assert_eq!(doc["version"].as_str(), Some(version.as_str()));

    let packages = doc["packages"]
        .as_array()
        .expect("server.json must declare packages");
    assert_eq!(packages.len(), 1);
    let pkg = &packages[0];
    assert_eq!(pkg["registryType"].as_str(), Some("mcpb"));
    assert_eq!(
        pkg["identifier"].as_str(),
        Some(format!("{EXPECTED_REPO}/releases/download/v{version}/reformed-agent.mcpb").as_str())
    );
    let sha = pkg["fileSha256"]
        .as_str()
        .expect("mcpb package must declare fileSha256");
    assert!(
        is_lower_sha256(sha),
        "fileSha256 must be 64 lower-hex chars"
    );
    assert_eq!(pkg["transport"]["type"].as_str(), Some("stdio"));
}

#[test]
fn mcpb_manifest_and_launcher_match_reformed_mcp_serve_surface() {
    let manifest: Value = serde_json::from_str(&read_repo_file("packaging/mcpb/manifest.json"))
        .expect("packaging/mcpb/manifest.json must be valid JSON");

    assert_eq!(manifest["manifest_version"].as_str(), Some("0.3"));
    assert_eq!(manifest["name"].as_str(), Some("reformed-agent"));
    assert_eq!(manifest["display_name"].as_str(), Some("Reformed Agent"));
    assert_eq!(manifest["version"].as_str(), Some("@VERSION@"));
    assert_eq!(manifest["license"].as_str(), Some("MIT"));
    assert_eq!(manifest["server"]["type"].as_str(), Some("binary"));
    assert_eq!(
        manifest["server"]["entry_point"].as_str(),
        Some("server/reformed-mcp")
    );
    assert_eq!(
        manifest["server"]["mcp_config"]["command"].as_str(),
        Some("${__dirname}/server/reformed-mcp")
    );
    assert_eq!(
        manifest["server"]["mcp_config"]["platform_overrides"]["win32"]["command"].as_str(),
        Some("${__dirname}/server/win32-x64/reformed.exe")
    );
    let win_args: Vec<&str> = manifest["server"]["mcp_config"]["platform_overrides"]["win32"]
        ["args"]
        .as_array()
        .expect("win32 override must declare args")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(win_args, vec!["mcp", "serve"]);

    let tool_names: Vec<&str> = manifest["tools"]
        .as_array()
        .expect("manifest must declare tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(tool_names, EXPECTED_TOOLS);

    let launcher = read_repo_file("scripts/mcpb-launcher.sh");
    assert_eq!(launcher.lines().next(), Some("#!/bin/sh"));
    for required in [
        "linux-x64",
        "linux-arm64",
        "darwin-arm64",
        "darwin-x64",
        "exec \"$server\" mcp serve \"$@\"",
    ] {
        assert!(launcher.contains(required), "launcher missing `{required}`");
    }
}

#[test]
fn release_workflow_validates_and_publishes_mcp_registry_bundle() {
    let workflow = read_repo_file(".github/workflows/release.yml");
    for required in [
        "server.json",
        "packaging/mcpb/**",
        "scripts/mcpb-launcher.sh",
        "reformed-agent.mcpb",
        "PUBLISHER_VERSION",
        "PUBLISHER_SHA256",
        "\"${RUNNER_TEMP}/mcp-publisher\" validate",
        "\"${RUNNER_TEMP}/mcp-publisher\" login github-oidc",
        "\"${RUNNER_TEMP}/mcp-publisher\" publish",
    ] {
        assert!(
            workflow.contains(required),
            "release.yml missing `{required}`"
        );
    }
}
