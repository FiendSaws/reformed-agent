//! # hermes-core
//!
//! Foundation crate defining all shared types, traits, and error types
//! used across the hermes-agent-rust workspace.

pub mod audit_ledger;
pub mod auth_gate;
pub mod authority;
pub mod credits;
pub mod errors;
pub mod file_edit;
pub mod git;
pub mod mcp;
pub mod model_capabilities;
pub mod nous_urls;
pub mod providers;
pub mod reasoning_recovery;
pub mod recovery_receipt;
pub mod runtime_lifecycle;
pub mod schema_sanitizer;
pub mod secret_values;
pub mod subprocess;
pub mod subprocess_env;
pub mod sync;
pub mod time;
pub mod tool_call_parser;
pub mod tool_schema;
pub mod traits;
pub mod types;
pub mod version;

// Re-export all error types
pub use errors::{
    classify_send_error_text, is_fts5_unavailable_message, AgentError, ConfigError, GatewayError,
    SendErrorKind, ToolError, SEND_ERROR_KINDS,
};

// Re-export all core types
pub use types::{
    AgentResult, BudgetConfig, CacheControl, CacheType, CommandOutput, FunctionCall,
    FunctionCallDelta, LlmResponse, Message, MessageRole, ReasoningContent, ReasoningFormat, Skill,
    SkillMeta, StreamChunk, StreamDelta, ToolCall, ToolCallDelta, ToolErrorRecord, ToolResult,
    UsageStats,
};

// Re-export tool schema types
pub use tool_schema::{tool_schema, JsonSchema, ToolSchema};

// Re-export schema sanitizer helpers
pub use schema_sanitizer::{
    normalize_schema_definitions_refs, sanitize_tool_parameters, sanitize_tool_schemas,
    strip_pattern_and_format, strip_slash_enum,
};

// Re-export trait definitions
pub use traits::{
    LlmProvider, MemoryProvider, PlatformAdapter, SendMessageOptions, SkillProvider,
    TerminalBackend, ToolHandler,
};

// Re-export tool call parser public API
pub use tool_call_parser::{
    format_tool_calls, get_parser, parse_tool_calls, register_parser, separate_text_and_calls,
    HermesToolCallParser, ToolCallParser,
};

// Re-export ParseMode from traits
pub use traits::ParseMode;
