//! MCP behaviour hints for the built-in tools, which `reformed mcp serve`
//! lists with each tool. They tell a host which tools only read, which change
//! or delete things and which reach outside the machine. They are hints, not
//! enforcement: approval and execution do not read them.
//!
//! A hint is stated only where the tool's code shows it. An absent hint, and a
//! tool missing from [`TOOL_HINTS`], means the MCP default, which is the
//! cautious value: may write, may destroy, not idempotent, open world.

use serde::{Deserialize, Serialize};

/// The MCP `ToolAnnotations` hints (protocol 2025-03-26 onwards).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

const fn hints(
    read_only: Option<bool>,
    destructive: Option<bool>,
    idempotent: Option<bool>,
    open_world: Option<bool>,
) -> ToolAnnotations {
    ToolAnnotations {
        read_only_hint: read_only,
        destructive_hint: destructive,
        idempotent_hint: idempotent,
        open_world_hint: open_world,
    }
}

const T: Option<bool> = Some(true);
const F: Option<bool> = Some(false);
const UNSURE: Option<bool> = None;

/// Reads this machine only.
const READS_HERE: ToolAnnotations = hints(T, F, T, F);
/// Reads only, but may reach the terminal backend, which may be a remote
/// sandbox: `read_file` reads through it, and `ops_snapshot` and
/// `tool_policy_simulate` check it is up, which for Docker runs
/// `docker version` against a daemon that may be remote.
const READS: ToolAnnotations = hints(T, F, T, UNSURE);
/// Reads only, over the network.
const READS_ONLINE: ToolAnnotations = hints(T, F, T, T);
/// Only creates its own state folders on this machine.
const ADDS_HERE: ToolAnnotations = hints(F, F, T, F);
/// Changes or deletes files or state on this machine.
const CHANGES_HERE: ToolAnnotations = hints(F, T, UNSURE, F);
/// Changes or deletes files or state, possibly beyond this machine.
const CHANGES: ToolAnnotations = hints(F, T, UNSURE, UNSURE);
/// Writes something; how far it reaches is not shown.
const WRITES: ToolAnnotations = hints(F, UNSURE, UNSURE, UNSURE);
/// Runs commands or code, which can do anything.
const RUNS_ANYTHING: ToolAnnotations = hints(F, T, UNSURE, T);
/// Changes or deletes things in another system.
const CHANGES_ONLINE: ToolAnnotations = hints(F, T, UNSURE, T);
/// Acts on another system, such as a browser page or a player.
const ACTS_ONLINE: ToolAnnotations = hints(F, UNSURE, UNSURE, T);
/// Only adds to another system: a message sent, an item queued.
const ADDS_ONLINE: ToolAnnotations = hints(F, F, UNSURE, T);
/// Reaches the network; what else it touches is not shown.
const ONLINE: ToolAnnotations = hints(UNSURE, UNSURE, UNSURE, T);

/// The hints for each built-in tool, by name. `ultra-feature-11` is left out
/// because its effects are not clear from its code.
pub const TOOL_HINTS: &[(&str, ToolAnnotations)] = &[
    ("auth_snapshot", READS_HERE),
    ("clarify", READS_HERE),
    ("credential_files", READS_HERE),
    ("harness_cockpit", READS_HERE),
    ("mission_snapshot", READS_HERE),
    ("objective_snapshot", READS_HERE),
    ("osv_check", READS_HERE),
    ("project_facts", READS_HERE),
    ("project_tree", READS_HERE),
    ("runbook_control", READS_HERE),
    ("search_files", READS_HERE),
    ("skill_view", READS_HERE),
    ("skills_list", READS_HERE),
    ("telemetry_snapshot", READS_HERE),
    ("ops_snapshot", READS),
    ("read_file", READS),
    ("tool_policy_simulate", READS),
    ("ha_get_state", READS_ONLINE),
    ("ha_list_entities", READS_ONLINE),
    ("ha_list_services", READS_ONLINE),
    ("integrations_snapshot", READS_ONLINE),
    ("session_search", READS_ONLINE),
    ("spotify_albums", READS_ONLINE),
    ("spotify_search", READS_ONLINE),
    ("url_safety", READS_ONLINE),
    ("web_crawl", READS_ONLINE),
    ("web_extract", READS_ONLINE),
    ("web_search", READS_ONLINE),
    ("ultra-feature-1", ADDS_HERE),
    ("ultra-feature-14", ADDS_HERE),
    ("disk_cleanup", CHANGES_HERE),
    ("patch", CHANGES_HERE),
    ("process_registry", CHANGES_HERE),
    ("raw_trace_control", CHANGES_HERE),
    ("replay_trace_control", CHANGES_HERE),
    ("todo", CHANGES_HERE),
    ("tool_result_storage", CHANGES_HERE),
    ("ultra-feature-2", CHANGES_HERE),
    ("ultra-feature-5", CHANGES_HERE),
    ("ultra-feature-8", CHANGES_HERE),
    ("ultra-feature-9", CHANGES_HERE),
    ("cronjob", CHANGES),
    ("dashboard_control", CHANGES),
    ("memory", CHANGES),
    ("process", CHANGES),
    ("skill_manage", CHANGES),
    // `git worktree add` checks files out, which can run the repository's
    // hooks and filters and fetch missing objects.
    ("ultra-feature-12", CHANGES),
    ("write_file", CHANGES),
    ("text_to_speech", WRITES),
    ("ultra-feature-6", WRITES),
    ("ultra-feature-7", WRITES),
    ("ultra-feature-10", WRITES),
    ("ultra-feature-15", WRITES),
    ("ultra-feature-16", WRITES),
    ("ultra_autonomy", WRITES),
    ("voice_mode", WRITES),
    ("delegate_task", RUNS_ANYTHING),
    ("execute_code", RUNS_ANYTHING),
    ("terminal", RUNS_ANYTHING),
    ("ultra-feature-13", RUNS_ANYTHING),
    ("browser_vision", CHANGES_ONLINE),
    ("ha_call_service", CHANGES_ONLINE),
    ("spotify_library", CHANGES_ONLINE),
    ("spotify_playlists", CHANGES_ONLINE),
    ("browser_back", ACTS_ONLINE),
    ("browser_click", ACTS_ONLINE),
    ("browser_console", ACTS_ONLINE),
    ("browser_navigate", ACTS_ONLINE),
    ("browser_press", ACTS_ONLINE),
    ("browser_scroll", ACTS_ONLINE),
    ("browser_type", ACTS_ONLINE),
    ("spotify_devices", ACTS_ONLINE),
    ("spotify_playback", ACTS_ONLINE),
    ("tts_premium", ACTS_ONLINE),
    ("send_message", ADDS_ONLINE),
    ("spotify_queue", ADDS_ONLINE),
    ("browser_get_images", ONLINE),
    ("browser_snapshot", ONLINE),
    ("image_generate", ONLINE),
    ("mixture_of_agents", ONLINE),
    ("transcription", ONLINE),
    ("ultra-feature-3", ONLINE),
    ("ultra-feature-4", ONLINE),
    ("video_analyze", ONLINE),
    ("video_generate", ONLINE),
    ("vision_analyze", ONLINE),
];

/// The hints for the built-in tool `name`, or `None` for a tool not classified.
pub fn mcp_tool_annotations(name: &str) -> Option<ToolAnnotations> {
    TOOL_HINTS
        .iter()
        .find(|(tool, _)| *tool == name)
        .map(|(_, annotations)| *annotations)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn wire(name: &str) -> serde_json::Value {
        serde_json::to_value(mcp_tool_annotations(name)).unwrap()
    }

    #[test]
    fn each_kind_of_tool_carries_the_hints_its_code_supports() {
        let r = "readOnlyHint";
        let d = "destructiveHint";
        let i = "idempotentHint";
        let o = "openWorldHint";
        let cases = [
            (
                "project_facts",
                json!({r: true, d: false, i: true, o: false}),
            ),
            ("read_file", json!({r: true, d: false, i: true})),
            ("web_search", json!({r: true, d: false, i: true, o: true})),
            (
                "ultra-feature-14",
                json!({r: false, d: false, i: true, o: false}),
            ),
            ("patch", json!({r: false, d: true, o: false})),
            ("memory", json!({r: false, d: true})),
            ("voice_mode", json!({r: false})),
            ("terminal", json!({r: false, d: true, o: true})),
            ("ha_call_service", json!({r: false, d: true, o: true})),
            ("browser_click", json!({r: false, o: true})),
            ("send_message", json!({r: false, d: false, o: true})),
            ("vision_analyze", json!({o: true})),
        ];
        for (name, expected) in cases {
            assert_eq!(wire(name), expected, "{name}");
        }
    }

    #[test]
    fn a_tool_without_a_classification_has_no_hints() {
        assert_eq!(mcp_tool_annotations("ultra-feature-11"), None);
        assert_eq!(mcp_tool_annotations("a_tool_added_later"), None);
        assert_eq!(wire("a_tool_added_later"), serde_json::Value::Null);
        assert_eq!(
            hints(UNSURE, UNSURE, UNSURE, UNSURE),
            ToolAnnotations::default()
        );
        assert_eq!(hints(T, F, T, F), READS_HERE);
    }

    #[test]
    fn tools_that_run_commands_or_change_files_are_never_marked_read_only() {
        for name in [
            "terminal",
            "process",
            "execute_code",
            "delegate_task",
            "write_file",
            "patch",
            "memory",
            "skill_manage",
            "cronjob",
            "send_message",
            "dashboard_control",
            "disk_cleanup",
        ] {
            assert_eq!(
                mcp_tool_annotations(name).unwrap().read_only_hint,
                Some(false),
                "{name}"
            );
        }
    }

    #[test]
    fn every_classified_name_is_a_registered_built_in_tool_listed_once() {
        use crate::register_builtins::tests::{MockSkillProvider, MockTerminalBackend};
        use std::sync::Arc;

        let home = tempfile::tempdir().unwrap();
        let hermes_home = home.path().join("hermes");
        let names = crate::test_env::with_env(
            &[
                ("HOME", Some(home.path())),
                ("USERPROFILE", Some(home.path())),
                ("HERMES_HOME", Some(&hermes_home)),
                ("TERMINAL_ENV", Some(std::path::Path::new("local"))),
            ],
            || {
                let registry = crate::ToolRegistry::new();
                crate::register_builtin_tools(
                    &registry,
                    Arc::new(MockTerminalBackend),
                    Arc::new(MockSkillProvider),
                );
                registry
                    .list_tools()
                    .into_iter()
                    .map(|tool| tool.name)
                    .collect::<std::collections::BTreeSet<_>>()
            },
        );
        let mut seen = std::collections::BTreeSet::new();
        for (name, _) in TOOL_HINTS {
            assert!(seen.insert(*name), "{name} is listed twice");
            assert!(names.contains(*name), "{name} is not a built-in tool");
        }
    }

    #[test]
    fn hints_read_back_from_the_wire_unchanged() {
        let sent = mcp_tool_annotations("send_message").unwrap();
        let text = serde_json::to_string(&sent).unwrap();
        assert_eq!(
            serde_json::from_str::<ToolAnnotations>(&text).unwrap(),
            sent
        );
        assert_eq!(
            serde_json::from_str::<ToolAnnotations>("{}").unwrap(),
            ToolAnnotations::default()
        );
    }
}
