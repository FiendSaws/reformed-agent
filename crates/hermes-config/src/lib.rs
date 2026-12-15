//! # hermes-config
//!
//! Configuration management for the hermes-agent system.
//!
//! Handles loading, merging, validating, and providing access to all
//! configuration sources including YAML, JSON, environment variables,
//! and sensible defaults.

pub mod config;
pub mod context_policy;

/// Project selected for agent and Kanban checkpoints, independent of plugin memory.
pub fn contextlattice_checkpoint_project() -> String {
    std::env::var("HERMES_CONTEXTLATTICE_CHECKPOINT_PROJECT")
        .unwrap_or_else(|_| "reformed-agent".to_string())
}
pub mod file_identity;
pub mod file_safety;
pub mod i18n;
pub mod loader;
pub mod managed_config;
pub mod managed_gateway;
pub mod managed_node;
pub mod managed_policy;
pub mod merge;
pub mod owner_only;
pub mod paths;
pub mod pinned_dir;
pub mod platform;
mod python_platform_env;
mod python_yaml_compat;
pub mod roundtrip_tests;
pub mod session;
pub mod streaming;
pub mod tool_guard;

// Re-export key types for convenience
pub use config::{
    default_auxiliary_task_configs, normalize_service_tier, AgentLoopBehaviorConfig,
    ApprovalConfig, AuxiliaryTaskConfig, CheapModelRouteConfig, DelegationConfig, DisplayConfig,
    GatewayConfig, HarnessConfig, HarnessPresentationProfile, LlmProviderConfig, McpServerEntry,
    McpToolMode, ModelSwitchConfig, PlatformDisplayConfig, ProfileConfig,
    PromptCacheKeepAliveConfig, PromptCacheTtl, PromptCachingConfig, PromptConfig, PromptProfile,
    ProxyConfig, QuickCommandConfig, SecurityConfig, SessionsMaintenanceConfig, SkillsSettings,
    SmartModelRoutingConfig, StaleAuxiliaryAssignment, TerminalBackendType, TerminalConfig,
    TerminalHomeMode, ToolGuardConfig, ToolOutputConfig, ToolsSettings, VertexConfig, WebConfig,
    WebsiteBlocklistConfig, DEFAULT_TOOL_OUTPUT_MAX_BYTES, DEFAULT_TOOL_OUTPUT_MAX_LINES,
    DEFAULT_TOOL_OUTPUT_MAX_LINE_LENGTH,
};
pub use context_policy::{CompactionPolicy, ContextPolicyConfig, StateMode};
pub use file_identity::{file_identity, file_identity_from_file, FileIdentity};
pub use loader::{
    apply_user_config_patch, atomic_json_write, atomic_json_write_pretty, atomic_write_bytes,
    atomic_write_bytes_no_follow, atomic_write_owner_only, atomic_yaml_write,
    check_owner_only_hard_links, dotenv_assignment, load_config, load_config_keeping_env,
    load_effective_config_yaml_value, load_prefill_messages, load_prefill_messages_file,
    load_user_config_file, managed_scope_dir, persist_model_selection, read_regular_file_no_follow,
    remove_file_no_follow, resolve_credential_link_target, resolve_prefill_messages_file,
    resolve_prefill_messages_path, resolve_symlink_target, save_config_yaml, set_user_config_value,
    try_load_effective_config_yaml_value, user_config_field_display, user_config_ignored,
    validate_config, ConfigError, ConfigSetResult, NoFollowRead, UserConfigEdit,
};
pub use managed_gateway::{
    build_vendor_gateway_url, coerce_modal_mode, env_var_enabled, get_tool_gateway_scheme,
    has_direct_modal_credentials, is_managed_tool_gateway_ready, managed_nous_tools_enabled,
    read_nous_access_token, resolve_managed_tool_gateway, resolve_modal_backend_state,
    resolve_openai_audio_api_key, GatewayBuilder, GatewaySchemeError, ManagedToolGatewayConfig,
    ModalBackendState, ModalMode, NousProviderState, ResolveOptions, SelectedBackend, TokenReader,
    DEFAULT_TOOL_GATEWAY_DOMAIN,
};
pub use managed_node::{
    find_hermes_node_executable, find_hermes_node_executable_in, find_node_executable,
    iter_hermes_node_dirs, iter_hermes_node_dirs_in, with_hermes_node_path_var,
    with_hermes_node_path_var_for_home,
};
pub use merge::{deep_merge, merge_configs};
pub use owner_only::create_dir_owner_only;
pub use paths::{
    cli_config_path, config_path, cron_dir, env_path, gateway_json_path, gateway_pid_path,
    gateway_pid_path_in, hermes_home, memory_path, normalize_hermes_home_env, select_home_at_start,
    sessions_dir, skills_dir, state_dir, user_home_dir, user_path,
};
pub use platform::{PlatformConfig, UnauthorizedDmBehavior};
pub use session::{DailyReset, IdleReset, SessionConfig, SessionResetPolicy, SessionType};
pub use streaming::StreamingConfig;

pub mod confined_path;
pub use confined_path::join_confined;
