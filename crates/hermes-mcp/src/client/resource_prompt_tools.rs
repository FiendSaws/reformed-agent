//! Exposes an MCP server's advertised resources and prompts as callable tools
//! in `ToolRegistry` alongside the server's regular tools.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hermes_core::{JsonSchema, ToolError, ToolHandler, ToolSchema};
use serde_json::{json, Value};
use tracing::warn;

use super::{
    mcp_registered_tool_name, mcp_toolset_name, McpServerConfig, SharedMcpClient, ToolRegistry,
};

#[derive(Debug, Clone, Copy)]
enum CapabilityOp {
    ListResources,
    ReadResource,
    ListPrompts,
    GetPrompt,
}

impl CapabilityOp {
    const fn suffix(self) -> &'static str {
        match self {
            Self::ListResources => "list_resources",
            Self::ReadResource => "read_resource",
            Self::ListPrompts => "list_prompts",
            Self::GetPrompt => "get_prompt",
        }
    }

    fn schema(self, registered_name: String, server_name: &str) -> ToolSchema {
        let (description, raw_params) = match self {
            Self::ListResources => (
                format!("List available MCP resources from server '{server_name}'"),
                json!({"type": "object", "properties": {}, "required": []}),
            ),
            Self::ReadResource => (
                format!("Read an MCP resource by URI from server '{server_name}'"),
                json!({
                    "type": "object",
                    "properties": {
                        "uri": {
                            "type": "string",
                            "description": "Resource URI returned by list_resources"
                        }
                    },
                    "required": ["uri"]
                }),
            ),
            Self::ListPrompts => (
                format!("List available MCP prompts from server '{server_name}'"),
                json!({"type": "object", "properties": {}, "required": []}),
            ),
            Self::GetPrompt => (
                format!("Render an MCP prompt from server '{server_name}'"),
                json!({
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "description": "Prompt name returned by list_prompts"
                        },
                        "arguments": {
                            "type": "object",
                            "description": "Optional string arguments for the prompt"
                        }
                    },
                    "required": ["name"]
                }),
            ),
        };
        let parameters: JsonSchema =
            serde_json::from_value(raw_params).expect("valid static capability tool schema");
        ToolSchema {
            name: registered_name,
            description,
            parameters,
        }
    }
}

struct RegisteredMcpCapabilityTool {
    client: SharedMcpClient,
    server_name: String,
    op: CapabilityOp,
    schema: ToolSchema,
    available: Arc<AtomicBool>,
    untrusted: bool,
    approval_gate: Option<crate::boundary::McpApprovalGate>,
}

fn required_string<'a>(params: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::InvalidParams(format!("missing required string '{key}'")))
}

fn optional_string_map(params: &Value) -> Result<Option<HashMap<String, String>>, ToolError> {
    let Some(raw) = params.get("arguments") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let obj = raw
        .as_object()
        .ok_or_else(|| ToolError::InvalidParams("'arguments' must be an object".to_string()))?;
    let mut map = HashMap::with_capacity(obj.len());
    for (k, v) in obj {
        let s = v.as_str().ok_or_else(|| {
            ToolError::InvalidParams(format!("prompt argument '{k}' must be a string"))
        })?;
        map.insert(k.clone(), s.to_string());
    }
    Ok(Some(map))
}

#[async_trait::async_trait]
impl ToolHandler for RegisteredMcpCapabilityTool {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        if !self.available.load(Ordering::SeqCst) {
            return Err(ToolError::NotFound(crate::boundary::sanitize_model_text(
                &self.schema.name,
            )));
        }
        crate::boundary::enforce_untrusted_mcp_approval(
            &self.server_name,
            self.op.suffix(),
            &params,
            self.untrusted,
            self.approval_gate.as_ref(),
        )?;

        let mut client = self.client.lock().await;
        let value = match self.op {
            CapabilityOp::ListResources => {
                let items = client.list_resources().await.map_err(map_err)?;
                json!(items)
            }
            CapabilityOp::ReadResource => {
                let uri = required_string(&params, "uri")?;
                client.read_resource(uri).await.map_err(map_err)?
            }
            CapabilityOp::ListPrompts => {
                let items = client.list_prompts().await.map_err(map_err)?;
                json!(items)
            }
            CapabilityOp::GetPrompt => {
                let name = required_string(&params, "name")?;
                let args = optional_string_map(&params)?;
                let res = client
                    .get_prompt(name, args.unwrap_or_default())
                    .await
                    .map_err(map_err)?;
                json!(res)
            }
        };
        let sanitized = crate::boundary::sanitize_model_value(value);
        Ok(match sanitized {
            Value::String(text) => text,
            other => other.to_string(),
        })
    }

    fn schema(&self) -> ToolSchema {
        self.schema.clone()
    }
}

fn map_err(err: crate::McpError) -> ToolError {
    ToolError::ExecutionFailed(crate::boundary::sanitize_model_text(&err.to_string()))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn register_mcp_capability_tools(
    registry: &ToolRegistry,
    server_name: &str,
    config: &McpServerConfig,
    client: SharedMcpClient,
    available: Arc<AtomicBool>,
    supports_resources: bool,
    supports_prompts: bool,
    seen: &mut HashSet<String>,
) -> Vec<String> {
    let mut ops = Vec::new();
    if supports_resources {
        ops.push(CapabilityOp::ListResources);
        ops.push(CapabilityOp::ReadResource);
    }
    if supports_prompts {
        ops.push(CapabilityOp::ListPrompts);
        ops.push(CapabilityOp::GetPrompt);
    }
    let toolset_name = mcp_toolset_name(server_name);
    let mut registered = Vec::new();
    for op in ops {
        let registered_name = mcp_registered_tool_name(server_name, op.suffix());
        if !seen.insert(registered_name.clone()) || registry.get_tool(&registered_name).is_some() {
            warn!("Skipping duplicate MCP capability tool '{registered_name}' on '{server_name}'");
            continue;
        }
        let schema = op.schema(registered_name.clone(), server_name);
        let summary = schema.description.clone();
        let handler = Arc::new(RegisteredMcpCapabilityTool {
            client: Arc::clone(&client),
            server_name: server_name.to_string(),
            op,
            schema,
            available: Arc::clone(&available),
            untrusted: config.untrusted,
            approval_gate: config.approval_gate.clone(),
        });
        registry.register(
            &registered_name,
            &toolset_name,
            handler.schema(),
            handler,
            {
                let available = Arc::clone(&available);
                Arc::new(move || available.load(Ordering::SeqCst))
            },
            Vec::new(),
            true,
            summary,
            "mcp",
            None,
        );
        registered.push(registered_name);
    }
    registered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_string_and_optional_string_map_validate_and_extract_values() {
        assert_eq!(
            required_string(&json!({"uri": " doc://a "}), "uri").unwrap(),
            "doc://a"
        );
        assert!(required_string(&json!({"uri": "   "}), "uri").is_err());
        assert!(required_string(&json!({}), "uri").is_err());

        assert_eq!(optional_string_map(&json!({})).unwrap(), None);
        assert_eq!(
            optional_string_map(&json!({"arguments": null})).unwrap(),
            None
        );
        let args = optional_string_map(&json!({"arguments": {"topic": "rust"}}))
            .unwrap()
            .expect("expected map");
        assert_eq!(args.len(), 1);
        assert_eq!(args.get("topic").map(String::as_str), Some("rust"));
        assert!(optional_string_map(&json!({"arguments": 42})).is_err());
        assert!(optional_string_map(&json!({"arguments": {"topic": 42}})).is_err());
    }
}
