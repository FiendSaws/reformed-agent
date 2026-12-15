//! `reformed mcp serve` lists each built-in tool with the MCP behaviour hints
//! its code supports. The server runs over stdio with an empty, isolated home
//! and no inherited environment; no tool is called.

#[path = "support/isolated_hermes.rs"]
mod support;

use std::collections::BTreeSet;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const HINTS: [&str; 4] = [
    "readOnlyHint",
    "destructiveHint",
    "idempotentHint",
    "openWorldHint",
];

async fn list_tools(sandbox: &std::path::Path) -> Vec<Value> {
    let mut child = support::isolated_hermes(sandbox)
        .args(["mcp", "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start reformed mcp serve");
    let mut stdin = child.stdin.take().unwrap();
    for message in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "hint-check", "version": "0"}
        }}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
    ] {
        stdin
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }
    stdin.flush().await.unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let reply = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let line = lines.next_line().await.unwrap().expect("server ended");
            if let Ok(reply) = serde_json::from_str::<Value>(&line) {
                if reply["id"] == 2 {
                    return reply;
                }
            }
        }
    })
    .await
    .expect("tools/list timed out");
    drop(stdin);
    let _ = child.kill().await;
    reply["result"]["tools"]
        .as_array()
        .expect("tools/list result")
        .clone()
}

#[tokio::test]
async fn mcp_serve_tells_a_host_which_tools_read_change_or_reach_outside() {
    let sandbox = tempfile::tempdir().unwrap();
    let tools = list_tools(sandbox.path()).await;
    let annotations = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("{name} is not listed"))
            .get("annotations")
            .cloned()
    };

    assert_eq!(
        annotations("project_facts"),
        Some(json!({"readOnlyHint": true, "destructiveHint": false,
                    "idempotentHint": true, "openWorldHint": false}))
    );
    assert_eq!(
        annotations("terminal"),
        Some(json!({"readOnlyHint": false, "destructiveHint": true, "openWorldHint": true}))
    );
    assert_eq!(
        annotations("write_file"),
        Some(json!({"readOnlyHint": false, "destructiveHint": true}))
    );
    assert_eq!(
        annotations("web_search"),
        Some(json!({"readOnlyHint": true, "destructiveHint": false,
                    "idempotentHint": true, "openWorldHint": true}))
    );

    // Written out here, not read from `TOOL_HINTS`, so a hint made more
    // permissive there fails until this list is changed too.
    let hinted_as = |hint: &str, value: bool| -> BTreeSet<&str> {
        tools
            .iter()
            .filter(|tool| tool["annotations"][hint] == value)
            .map(|tool| tool["name"].as_str().unwrap())
            .collect()
    };
    let read_only = [
        "auth_snapshot",
        "clarify",
        "credential_files",
        "ha_get_state",
        "ha_list_entities",
        "ha_list_services",
        "harness_cockpit",
        "integrations_snapshot",
        "mission_snapshot",
        "objective_snapshot",
        "ops_snapshot",
        "osv_check",
        "project_facts",
        "project_tree",
        "read_file",
        "runbook_control",
        "search_files",
        "session_search",
        "skill_view",
        "skills_list",
        "spotify_albums",
        "spotify_search",
        "telemetry_snapshot",
        "tool_policy_simulate",
        "url_safety",
        "web_crawl",
        "web_extract",
        "web_search",
    ];
    assert_eq!(hinted_as("readOnlyHint", true), BTreeSet::from(read_only));
    let mut never_destroys = BTreeSet::from(read_only);
    never_destroys.extend([
        "send_message",
        "spotify_queue",
        "ultra-feature-1",
        "ultra-feature-14",
    ]);
    assert_eq!(hinted_as("destructiveHint", false), never_destroys);
    assert_eq!(
        hinted_as("openWorldHint", false),
        BTreeSet::from([
            "auth_snapshot",
            "clarify",
            "credential_files",
            "disk_cleanup",
            "harness_cockpit",
            "mission_snapshot",
            "objective_snapshot",
            "osv_check",
            "patch",
            "process_registry",
            "project_facts",
            "project_tree",
            "raw_trace_control",
            "replay_trace_control",
            "runbook_control",
            "search_files",
            "skill_view",
            "skills_list",
            "telemetry_snapshot",
            "todo",
            "tool_result_storage",
            "ultra-feature-1",
            "ultra-feature-14",
            "ultra-feature-2",
            "ultra-feature-5",
            "ultra-feature-8",
            "ultra-feature-9",
        ])
    );

    let mut hinted = 0;
    for tool in &tools {
        let name = tool["name"].as_str().unwrap();
        let expected = hermes_tools::mcp_hints::mcp_tool_annotations(name)
            .map(|hints| serde_json::to_value(hints).unwrap());
        assert_eq!(tool.get("annotations").cloned(), expected, "{name}");
        let Some(sent) = tool.get("annotations") else {
            continue;
        };
        let sent = sent.as_object().unwrap();
        assert!(!sent.is_empty(), "{name} sends an empty annotations object");
        for (key, value) in sent {
            assert!(HINTS.contains(&key.as_str()), "{name} sends {key}");
            assert!(value.is_boolean(), "{name} sends {key} = {value}");
        }
        hinted += 1;
    }
    assert!(
        hinted >= 20,
        "only {hinted} of {} tools carry hints",
        tools.len()
    );
}
