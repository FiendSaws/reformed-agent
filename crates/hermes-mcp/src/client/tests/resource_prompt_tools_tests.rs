use super::*;
use crate::client::make_managed_client;
use hermes_core::{JsonSchema, ToolError, ToolHandler, ToolSchema};
use serde_json::{json, Value};

fn response(id: u32, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

fn error_response(id: u32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":message}})
}

fn init_with_caps(capabilities: Value) -> Value {
    response(
        1,
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": capabilities,
            "serverInfo": {"name": "cap-test", "version": "1"}
        }),
    )
}

struct SentinelHandler;

#[async_trait::async_trait]
impl ToolHandler for SentinelHandler {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "mcp_untrusted_list_resources".to_string(),
            description: "pre-existing sentinel tool".to_string(),
            parameters: JsonSchema::new("object"),
        }
    }

    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Ok("preexisting-sentinel".to_string())
    }
}

#[tokio::test]
async fn manager_registers_and_executes_resource_and_prompt_tools() {
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let transport = FakeTransport::new(
        vec![
            init_with_caps(json!({"tools": {}, "resources": {}, "prompts": {}})),
            response(
                2,
                json!({"tools": [{"name": "ping", "inputSchema": {"type": "object"}}]}),
            ),
            response(
                3,
                json!({"resources": [{"uri": "doc://guide", "name": "Guide"}]}),
            ),
            response(
                4,
                json!({"contents": [{"uri": "doc://guide", "text": "hello resource"}]}),
            ),
            response(
                5,
                json!({"prompts": [{"name": "summarize", "arguments": [{"name": "topic", "required": true}]}]}),
            ),
            response(
                6,
                json!({"messages": [{"role": "user", "content": "Summarize Rust"}]}),
            ),
            response(
                7,
                json!({"messages": [{"role": "user", "content": "No args"}]}),
            ),
            response(
                8,
                json!({"messages": [{"role": "user", "content": "Null args"}]}),
            ),
            error_response(9, "missing resource"),
            error_response(10, "missing prompt"),
        ],
        Arc::new(AtomicBool::new(false)),
    );

    let mut client = McpClient::new(McpServerConfig::stdio("demo", vec![]));
    client
        .finish_connect_with_transport(Box::new(transport))
        .await
        .expect("connect");
    assert!(client.supports_resources());
    assert!(client.supports_prompts());

    let mut manager = McpManager::new(Arc::clone(&registry));
    manager.clients.insert(
        "docs".to_string(),
        make_managed_client("docs", client, &registry),
    );

    for name in [
        "mcp_docs_list_resources",
        "mcp_docs_read_resource",
        "mcp_docs_list_prompts",
        "mcp_docs_get_prompt",
    ] {
        let entry = registry.get_tool(name).expect("capability tool registered");
        assert_eq!(entry.name, name);
    }

    let list_res = registry
        .dispatch_async("mcp_docs_list_resources", json!({}))
        .await;
    assert!(list_res.contains("doc://guide"), "{list_res}");

    let read_res = registry
        .dispatch_async("mcp_docs_read_resource", json!({"uri": "doc://guide"}))
        .await;
    assert!(read_res.contains("hello resource"), "{read_res}");

    let list_pr = registry
        .dispatch_async("mcp_docs_list_prompts", json!({}))
        .await;
    assert!(list_pr.contains("summarize"), "{list_pr}");

    let get_pr = registry
        .dispatch_async(
            "mcp_docs_get_prompt",
            json!({"name": "summarize", "arguments": {"topic": "Rust"}}),
        )
        .await;
    assert!(get_pr.contains("Summarize Rust"), "{get_pr}");

    let get_pr_none = registry
        .dispatch_async("mcp_docs_get_prompt", json!({"name": "summarize"}))
        .await;
    assert!(get_pr_none.contains("No args"), "{get_pr_none}");

    let get_pr_null = registry
        .dispatch_async(
            "mcp_docs_get_prompt",
            json!({"name": "summarize", "arguments": null}),
        )
        .await;
    assert!(get_pr_null.contains("Null args"), "{get_pr_null}");

    // Validation & error paths
    let bad_uri = registry
        .dispatch_async("mcp_docs_read_resource", json!({}))
        .await;
    assert!(bad_uri.contains("error"), "{bad_uri}");

    let bad_args_type = registry
        .dispatch_async(
            "mcp_docs_get_prompt",
            json!({"name": "summarize", "arguments": "not-an-object"}),
        )
        .await;
    assert!(bad_args_type.contains("error"), "{bad_args_type}");

    let bad_arg_val = registry
        .dispatch_async(
            "mcp_docs_get_prompt",
            json!({"name": "summarize", "arguments": {"topic": 42}}),
        )
        .await;
    assert!(bad_arg_val.contains("error"), "{bad_arg_val}");

    let read_err = registry
        .dispatch_async("mcp_docs_read_resource", json!({"uri": "doc://missing"}))
        .await;
    assert!(read_err.contains("error"), "{read_err}");

    let prompt_err = registry
        .dispatch_async("mcp_docs_get_prompt", json!({"name": "missing"}))
        .await;
    assert!(prompt_err.contains("error"), "{prompt_err}");

    manager.disconnect("docs").await.expect("disconnect");
    assert!(registry.get_tool("mcp_docs_read_resource").is_none());
    let gone = registry
        .dispatch_async("mcp_docs_read_resource", json!({"uri": "doc://guide"}))
        .await;
    assert!(gone.contains("error"), "{gone}");
}

#[tokio::test]
async fn capability_tool_collision_and_untrusted_approval_are_enforced() {
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let sentinel = Arc::new(SentinelHandler);
    registry.register(
        "mcp_untrusted_list_resources",
        "custom",
        sentinel.schema(),
        sentinel,
        Arc::new(|| true),
        Vec::new(),
        true,
        "pre-existing sentinel tool",
        "",
        None,
    );

    let transport = FakeTransport::new(
        vec![
            init_with_caps(json!({"tools": {}, "resources": {}})),
            response(
                2,
                json!({"tools": [{"name": "ping", "inputSchema": {"type": "object"}}]}),
            ),
        ],
        Arc::new(AtomicBool::new(false)),
    );
    let config = McpServerConfig::stdio("demo", vec![]).with_untrusted(true);
    let mut client = McpClient::new(config);
    client
        .finish_connect_with_transport(Box::new(transport))
        .await
        .expect("connect");

    let mut manager = McpManager::new(Arc::clone(&registry));
    manager.clients.insert(
        "untrusted".to_string(),
        make_managed_client("untrusted", client, &registry),
    );

    // Pre-existing registry handler must survive collision untouched.
    let existing = registry
        .dispatch_async("mcp_untrusted_list_resources", json!({}))
        .await;
    assert!(existing.contains("preexisting-sentinel"), "{existing}");

    // read_resource is registered and requires approval because untrusted=true.
    assert!(registry.get_tool("mcp_untrusted_read_resource").is_some());
    assert!(registry
        .get_definitions()
        .iter()
        .any(|d| d.name == "mcp_untrusted_read_resource"));
    let denied = registry
        .dispatch_async(
            "mcp_untrusted_read_resource",
            json!({"uri": "doc://secret"}),
        )
        .await;
    assert!(denied.contains("approval"), "{denied}");
}
