use super::*;
use crate::dm::DmManager;
use crate::gateway::{Gateway, GatewayConfig, IncomingMessage};
use crate::session::SessionManager;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "cron_fire_contract.rs"]
mod cron_fire_contract;

async fn spawn_one_request_server(
    mailbox: Arc<RwLock<ResponseMailbox>>,
    response_store: Arc<RwLock<ResponseStore>>,
    run_cancels: Arc<RwLock<RunCancelRegistry>>,
    run_store: Arc<RwLock<RunStore>>,
    cron_scheduler: Arc<CronScheduler>,
    inbound_tx: Arc<RwLock<Option<mpsc::Sender<ApiInboundRequest>>>>,
    auth_token: Option<String>,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.expect("accept");
        let runtime = ApiServerRuntime {
            mailbox,
            response_store,
            run_cancels,
            run_store,
            cron_scheduler,
            inbound_tx,
            auth_token,
        };
        handle_connection(stream, peer, runtime)
            .await
            .expect("handle connection");
    });
    (addr, handle)
}

async fn read_http_response(mut stream: tokio::net::TcpStream) -> String {
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await.expect("read response");
    String::from_utf8(bytes).expect("utf8 response")
}

struct ApiTestState {
    mailbox: Arc<RwLock<ResponseMailbox>>,
    response_store: Arc<RwLock<ResponseStore>>,
    run_cancels: Arc<RwLock<RunCancelRegistry>>,
    run_store: Arc<RwLock<RunStore>>,
    cron_scheduler: Arc<CronScheduler>,
    inbound_tx: Arc<RwLock<Option<mpsc::Sender<ApiInboundRequest>>>>,
    _cron_dir: tempfile::TempDir,
}

impl ApiTestState {
    fn new(tx: mpsc::Sender<ApiInboundRequest>) -> Self {
        let cron_dir = tempfile::tempdir().expect("cron tempdir");
        let cron_scheduler = Arc::new(hermes_cron::cron_scheduler_for_data_dir(
            cron_dir.path().join("cron"),
        ));
        Self {
            mailbox: Arc::new(RwLock::new(ResponseMailbox::default())),
            response_store: Arc::new(RwLock::new(ResponseStore::default())),
            run_cancels: Arc::new(RwLock::new(RunCancelRegistry::default())),
            run_store: Arc::new(RwLock::new(RunStore::default())),
            cron_scheduler,
            inbound_tx: Arc::new(RwLock::new(Some(tx))),
            _cron_dir: cron_dir,
        }
    }

    async fn roundtrip(&self, request: String, auth_token: Option<String>) -> String {
        let (addr, mut handle) = spawn_one_request_server(
            Arc::clone(&self.mailbox),
            Arc::clone(&self.response_store),
            Arc::clone(&self.run_cancels),
            Arc::clone(&self.run_store),
            Arc::clone(&self.cron_scheduler),
            Arc::clone(&self.inbound_tx),
            auth_token,
        )
        .await;

        let response = tokio::time::timeout(Duration::from_secs(10), async {
            let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
            client
                .write_all(request.as_bytes())
                .await
                .expect("write request");
            client.shutdown().await.expect("shutdown write side");
            let response = read_http_response(client).await;
            (&mut handle).await.expect("server task");
            response
        })
        .await;
        match response {
            Ok(response) => response,
            Err(_) => {
                handle.abort();
                let _ = handle.await;
                panic!("HTTP test request timed out");
            }
        }
    }
}

fn json_body(response: &str) -> serde_json::Value {
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .expect("http body");
    serde_json::from_str(body).expect("json body")
}

fn json_request(method: &str, path: &str, body: serde_json::Value) -> String {
    let body = body.to_string();
    format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    )
}

fn empty_request(method: &str, path: &str) -> String {
    format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n\r\n")
}

fn empty_request_with_bearer(method: &str, path: &str, token: &str) -> String {
    format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\n\r\n")
}

fn throwaway_cron_scheduler() -> Arc<CronScheduler> {
    Arc::new(hermes_cron::cron_scheduler_for_data_dir(
        std::env::temp_dir().join(format!("hermes-api-server-test-{}", uuid::Uuid::new_v4())),
    ))
}

async fn wait_for_run_status(
    run_store: &Arc<RwLock<RunStore>>,
    run_id: &str,
    expected: &str,
) -> RunRecord {
    for _ in 0..50 {
        if let Some(record) = run_store.read().await.get(run_id) {
            if record.status == expected {
                return record;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    run_store
        .read()
        .await
        .get(run_id)
        .expect("run should exist")
}

#[test]
fn parse_content_length_is_case_insensitive() {
    let h = "POST /x HTTP/1.1\r\nHost: localhost\r\nContent-Length: 42\r\n\r\n";
    assert_eq!(parse_content_length(h), 42);
    let h2 = "POST /x HTTP/1.1\r\ncontent-length: 9\r\n\r\n";
    assert_eq!(parse_content_length(h2), 9);
}

#[test]
fn build_prompt_from_messages_preserves_single_user_prompt() {
    let msgs = vec![ChatMessage {
        role: "user".into(),
        content: "final prompt".into(),
    }];
    assert_eq!(
        build_prompt_from_messages(&msgs).as_deref(),
        Some("final prompt")
    );
}

#[test]
fn build_prompt_from_messages_preserves_multi_message_transcript() {
    let msgs = vec![
        ChatMessage {
            role: "system".into(),
            content: "rules".into(),
        },
        ChatMessage {
            role: "assistant".into(),
            content: "hello".into(),
        },
        ChatMessage {
            role: "user".into(),
            content: "final prompt".into(),
        },
    ];
    let rendered = build_prompt_from_messages(&msgs).expect("prompt should exist");
    assert!(rendered.contains("[SYSTEM]\nrules"));
    assert!(rendered.contains("[ASSISTANT]\nhello"));
    assert!(rendered.contains("[USER]\nfinal prompt"));
}

#[test]
fn build_prompt_from_messages_requires_user_message() {
    let msgs = vec![
        ChatMessage {
            role: "system".into(),
            content: "rules".into(),
        },
        ChatMessage {
            role: "assistant".into(),
            content: "hello".into(),
        },
    ];
    assert!(build_prompt_from_messages(&msgs).is_none());
}

#[test]
fn network_accessibility_classifies_ip_binds() {
    assert!(!is_network_accessible("127.0.0.1"));
    assert!(!is_network_accessible("::1"));
    assert!(!is_network_accessible("::ffff:127.0.0.1"));
    assert!(is_network_accessible("0.0.0.0"));
    assert!(is_network_accessible("::"));
    assert!(is_network_accessible("10.0.0.1"));
    assert!(is_network_accessible("::ffff:0.0.0.0"));
}

#[test]
fn network_accessibility_hostname_resolution_is_fail_closed() {
    assert!(!is_network_accessible_with_lookup("localhost", |_| {
        Ok(vec!["127.0.0.1".parse().expect("loopback should parse")])
    }));

    assert!(is_network_accessible_with_lookup(
        "dual-stack.local",
        |_| {
            Ok(vec![
                "127.0.0.1".parse().expect("loopback should parse"),
                "10.0.0.7".parse().expect("private ip should parse"),
            ])
        }
    ));

    assert!(is_network_accessible_with_lookup(
        "nonexistent.invalid",
        |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "resolution failed",
            ))
        }
    ));
}

#[test]
fn bind_guard_requires_token_only_for_network_accessible_hosts() {
    assert!(validate_bind_auth_token("127.0.0.1", None).is_ok());
    assert!(validate_bind_auth_token("::1", Some(" ")).is_ok());
    assert!(validate_bind_auth_token("127.0.0.1", Some("short-local")).is_ok());
    assert!(validate_bind_auth_token("127.0.0.1", Some("bad\x1btoken")).is_err());
    assert!(validate_bind_auth_token("127.0.0.1", Some("bad token")).is_err());

    assert!(validate_bind_auth_token("0.0.0.0", None).is_err());
    assert!(validate_bind_auth_token("::", Some("")).is_err());
    assert!(validate_bind_auth_token("0.0.0.0", Some(&"a".repeat(31))).is_err());
    assert!(validate_bind_auth_token("0.0.0.0", Some(&"a".repeat(32))).is_ok());
    assert!(validate_bind_auth_token("0.0.0.0", Some(&"a".repeat(512))).is_ok());
    assert!(validate_bind_auth_token("0.0.0.0", Some(&"a".repeat(513))).is_err());
    assert!(validate_bind_auth_token("127.0.0.1", Some(&"a".repeat(513))).is_err());
}

#[test]
fn image_marker_message_with_caption() {
    let marker = image_marker_message("https://cdn.example.com/a.png", Some("Diagram"));
    assert_eq!(
        marker,
        "[image] https://cdn.example.com/a.png | caption=Diagram"
    );
}

#[test]
fn image_marker_message_without_caption() {
    let marker = image_marker_message("https://cdn.example.com/a.png", Some("   "));
    assert_eq!(marker, "[image] https://cdn.example.com/a.png");
}

#[test]
fn parse_stop_run_path_accepts_valid_route() {
    assert_eq!(
        parse_stop_run_path("/v1/runs/run_abc123/stop"),
        Some("run_abc123")
    );
}

#[test]
fn parse_stop_run_path_rejects_invalid_route() {
    assert_eq!(parse_stop_run_path("/v1/runs//stop"), None);
    assert_eq!(parse_stop_run_path("/v1/runs/run_abc123"), None);
    assert_eq!(parse_stop_run_path("/v1/chat/completions"), None);
}

#[test]
fn parse_run_routes_accept_only_expected_subresources() {
    assert_eq!(
        parse_get_run_path("/v1/runs/run_abc123"),
        Some("run_abc123")
    );
    assert_eq!(
        parse_run_events_path("/v1/runs/run_abc123/events"),
        Some("run_abc123")
    );
    assert_eq!(
        parse_run_approval_path("/v1/runs/run_abc123/approval"),
        Some("run_abc123")
    );
    assert_eq!(parse_get_run_path("/v1/runs/run_abc123/events"), None);
    assert_eq!(parse_run_events_path("/v1/runs/run_abc123"), None);
}

#[test]
fn api_boolish_fields_accept_quoted_false() {
    let chat: ChatCompletionRequest = serde_json::from_value(serde_json::json!({
        "model": "hermes-agent",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": "false",
    }))
    .expect("quoted false stream should deserialize");
    assert!(!chat.stream);

    let responses: ResponsesRequest = serde_json::from_value(serde_json::json!({
        "model": "hermes-agent",
        "input": "hello",
        "stream": "false",
        "store": "false",
    }))
    .expect("quoted false stream/store should deserialize");
    assert!(!responses.stream);
    assert!(!responses.store);

    let approval: RunApprovalRequest = serde_json::from_value(serde_json::json!({
        "choice": "once",
        "all": "false",
    }))
    .expect("quoted false all should deserialize");
    assert!(!approval.all);
}

#[test]
fn api_boolish_fields_accept_numeric_and_null_values_and_reject_unknown_text() {
    for (value, expected) in [
        (serde_json::json!(null), false),
        (serde_json::json!(0), false),
        (serde_json::json!(2), true),
        (serde_json::json!(" YeS "), true),
    ] {
        let response: ResponsesRequest = serde_json::from_value(serde_json::json!({
            "input": "hello",
            "stream": value,
            "store": value,
        }))
        .unwrap();
        assert_eq!((response.stream, response.store), (expected, expected));
    }

    let error = serde_json::from_value::<ResponsesRequest>(serde_json::json!({
        "input": "hello",
        "stream": "sometimes",
    }))
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("invalid bool-like value \"sometimes\""));
}

#[test]
fn chat_message_content_arrays_normalize_to_text() {
    let chat: ChatCompletionRequest = serde_json::from_value(serde_json::json!({
        "model": "hermes-agent",
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "first"},
                {"type": "image_url", "image_url": {"url": "https://example.com/img.png"}},
                {"type": "input_text", "text": "second"},
                42,
                true,
                null,
                false
            ]
        }]
    }))
    .expect("content array should normalize");

    assert_eq!(chat.messages[0].content, "first\nsecond\n42\nTrue\nFalse");
}

#[test]
fn chat_message_content_normalization_is_bounded() {
    let many = (0..2000)
        .map(|_| serde_json::json!({"type": "text", "text": "x"}))
        .collect::<Vec<_>>();
    let chat: ChatCompletionRequest = serde_json::from_value(serde_json::json!({
        "model": "hermes-agent",
        "messages": [{"role": "user", "content": many}]
    }))
    .expect("large content array should normalize");

    assert_eq!(chat.messages[0].content.matches('x').count(), 1000);

    let huge = "x".repeat(100_000);
    let chat: ChatCompletionRequest = serde_json::from_value(serde_json::json!({
        "model": "hermes-agent",
        "messages": [{"role": "user", "content": huge}]
    }))
    .expect("huge string should normalize");
    assert_eq!(chat.messages[0].content.len(), MAX_CHAT_CONTENT_CHARS);

    let at_limit = (1..MAX_CHAT_CONTENT_DEPTH).fold(serde_json::json!("edge"), |part, _| {
        serde_json::json!([part])
    });
    let chat: ChatCompletionRequest = serde_json::from_value(serde_json::json!({
        "messages": [{"role": "user", "content": [at_limit, [at_limit], "sibling"]}]
    }))
    .expect("deep content should normalize");
    assert_eq!(chat.messages[0].content, "edge\nsibling");
}

#[test]
fn response_store_deletes_and_evicts_conversation_mappings() {
    let mut store = ResponseStore::new(2);
    let stored = |text: &str| StoredApiResponse {
        response: serde_json::json!({"id": text}),
        conversation_history: vec![ChatMessage {
            role: "assistant".into(),
            content: text.into(),
        }],
    };

    store.put("resp_1", stored("one"));
    store.set_conversation("chat-a", "resp_1");
    assert_eq!(store.get_conversation("chat-a").as_deref(), Some("resp_1"));
    assert!(store.delete("resp_1"));
    assert_eq!(store.get_conversation("chat-a"), None);

    store.put("resp_2", stored("two"));
    store.set_conversation("chat-b", "resp_2");
    store.put("resp_3", stored("three"));
    store.set_conversation("chat-c", "resp_3");
    store.put("resp_4", stored("four"));

    assert!(store.get("resp_2").is_none());
    assert_eq!(store.get_conversation("chat-b"), None);
    assert_eq!(store.get_conversation("chat-c").as_deref(), Some("resp_3"));
}

#[test]
fn api_discovery_bodies_expose_capabilities_toolsets_and_headers() {
    let capabilities = capabilities_response_body();
    assert_eq!(
        capabilities["endpoints"]["skills"],
        serde_json::json!({"method": "GET", "path": "/v1/skills"})
    );
    assert_eq!(
        capabilities["endpoints"]["toolsets"],
        serde_json::json!({"method": "GET", "path": "/v1/toolsets"})
    );

    let toolsets = toolsets_response_body();
    let data = toolsets["data"].as_array().expect("toolset list");
    let api_server = data
        .iter()
        .find(|entry| entry["name"] == "hermes-api-server")
        .expect("hermes-api-server toolset");
    assert_eq!(api_server["enabled"], true);
    assert!(api_server["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .any(|tool| tool == "terminal"));

    let response =
        json_http_response(HTTP_OK, &serde_json::json!({"status": "ok"})).expect("json response");
    assert!(response.contains("Connection: close\r\n"));
    assert!(sse_http_header().contains("Connection: close\r\n"));
    assert!(response.contains("X-Content-Type-Options: nosniff\r\n"));
    assert!(response.contains("Referrer-Policy: no-referrer\r\n"));
    assert!(response.contains("X-Frame-Options: DENY\r\n"));
    assert!(response
        .contains("Content-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\n"));
}

#[test]
fn skill_discovery_reads_nested_skill_dirs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let skill_dir = tmp.path().join("creative").join("ascii-art");
    std::fs::create_dir_all(&skill_dir).expect("create skill dir");
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "# ASCII Art\n\nGenerate terminal-friendly drawings.\n",
    )
    .expect("write skill");

    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    collect_skill_entries(tmp.path(), tmp.path(), &mut seen, &mut entries);

    assert_eq!(
        entries,
        vec![SkillListEntry {
            name: "ascii-art".into(),
            description: "Generate terminal-friendly drawings.".into(),
            category: "creative".into(),
        }]
    );
}

#[test]
fn skill_discovery_skips_hidden_dirs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for dir in [
        ".archive/old-skill",
        ".copying-1/new-skill",
        "creative/.hidden",
    ] {
        let skill_dir = tmp.path().join(dir);
        std::fs::create_dir_all(&skill_dir).expect("create skill dir");
        std::fs::write(skill_dir.join("SKILL.md"), "# Hidden\n\nNot listed.\n").expect("write");
    }

    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    collect_skill_entries(tmp.path(), tmp.path(), &mut seen, &mut entries);

    assert_eq!(entries, Vec::new());
}

#[test]
fn skills_response_prefers_project_entries_and_sorts_the_catalog() {
    const CHILD: &str = "HERMES_API_SKILLS_RESPONSE_TEST_CHILD";
    const VERIFIED: &str = "validated the skills response";
    if std::env::var_os(CHILD).is_some() {
        assert_eq!(
            skills_response_body(),
            serde_json::json!({
                "object": "list",
                "data": [
                    {"name": "alpha", "description": "Home skill.", "category": "general"},
                    {"name": "shared", "description": "Project skill.", "category": "writing"},
                    {"name": "zulu", "description": "Optional skill.", "category": "general"}
                ]
            })
        );
        println!("{VERIFIED}");
        return;
    }

    let sandbox = tempfile::tempdir().expect("skill discovery sandbox");
    for (path, description) in [
        ("project/skills/writing/shared", "Project skill."),
        ("project/optional-skills/shared", "Optional duplicate."),
        ("project/optional-skills/zulu", "Optional skill."),
        ("home/skills/alpha", "Home skill."),
        ("home/skills/shared", "Home duplicate."),
    ] {
        let path = sandbox.path().join(path);
        std::fs::create_dir_all(&path).expect("create skill fixture");
        std::fs::write(path.join("SKILL.md"), format!("# Skill\n\n{description}\n"))
            .expect("write skill fixture");
    }

    let (_, module) = module_path!().split_once("::").expect("libtest module");
    let executable = std::env::current_exe().expect("locate libtest executable"); // nosemgrep: rust.lang.security.current-exe.current-exe
    let output = std::process::Command::new(executable)
        .args(["--exact", "--nocapture"])
        .arg(format!(
            "{module}::skills_response_prefers_project_entries_and_sorts_the_catalog"
        ))
        .current_dir(sandbox.path().join("project"))
        .env("HERMES_HOME", sandbox.path().join("home"))
        .env(CHILD, "1")
        .output()
        .expect("run isolated skill discovery");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains(VERIFIED),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn responses_body_shape_matches_openai_responses_contract() {
    let body = make_responses_api_body("resp_abc", "hermes-agent", "done", Some("resp_prev"));
    assert_eq!(body["id"], "resp_abc");
    assert_eq!(body["object"], "response");
    assert_eq!(body["previous_response_id"], "resp_prev");
    assert_eq!(body["output"][0]["type"], "message");
    assert_eq!(body["output"][0]["content"][0]["type"], "output_text");
    assert_eq!(body["output"][0]["content"][0]["text"], "done");
}

#[tokio::test]
async fn api_discovery_endpoint_serves_capabilities_with_security_headers() {
    let (tx, _rx) = mpsc::channel(1);
    let (addr, handle) = spawn_one_request_server(
        Arc::new(RwLock::new(ResponseMailbox::default())),
        Arc::new(RwLock::new(ResponseStore::default())),
        Arc::new(RwLock::new(RunCancelRegistry::default())),
        Arc::new(RwLock::new(RunStore::default())),
        throwaway_cron_scheduler(),
        Arc::new(RwLock::new(Some(tx))),
        None,
    )
    .await;

    let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
    client
        .write_all(b"GET /v1/capabilities HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .expect("write request");
    client.shutdown().await.expect("shutdown write side");
    let response = read_http_response(client).await;
    handle.await.expect("server task");

    assert!(response.starts_with("HTTP/1.1 200 OK"));
    assert!(response.contains("X-Content-Type-Options: nosniff\r\n"));
    assert!(response.contains("\"skills\":{\"method\":\"GET\",\"path\":\"/v1/skills\"}"));
    assert!(response.contains("\"toolsets\":{\"method\":\"GET\",\"path\":\"/v1/toolsets\"}"));
}

#[tokio::test]
async fn responses_endpoint_accepts_input_and_quoted_false_without_storing() {
    let mailbox = Arc::new(RwLock::new(ResponseMailbox::default()));
    let response_store = Arc::new(RwLock::new(ResponseStore::default()));
    let run_cancels = Arc::new(RwLock::new(RunCancelRegistry::default()));
    let (tx, mut rx) = mpsc::channel(1);
    let (addr, handle) = spawn_one_request_server(
        Arc::clone(&mailbox),
        Arc::clone(&response_store),
        Arc::clone(&run_cancels),
        Arc::new(RwLock::new(RunStore::default())),
        throwaway_cron_scheduler(),
        Arc::new(RwLock::new(Some(tx))),
        None,
    )
    .await;

    let body = serde_json::json!({
        "model": "hermes-agent",
        "input": "hello",
        "store": "false",
        "stream": "false",
    })
    .to_string();
    let request = format!(
        "POST /v1/responses HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );

    let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
    client
        .write_all(request.as_bytes())
        .await
        .expect("write request");

    let inbound = rx.recv().await.expect("inbound request");
    assert_eq!(inbound.model.as_deref(), Some("hermes-agent"));
    assert_eq!(inbound.prompt, "hello");
    let sender = mailbox
        .read()
        .await
        .pending
        .get(&inbound.session_id)
        .cloned()
        .expect("pending response sender");
    sender.send("done".to_string()).await.expect("send reply");

    let response = read_http_response(client).await;
    handle.await.expect("server task");

    assert!(response.starts_with("HTTP/1.1 200 OK"));
    assert!(!response.contains("text/event-stream"));
    assert!(response.contains("\"object\":\"response\""));
    assert!(response.contains("\"text\":\"done\""));
    assert!(response_store.read().await.entries.is_empty());
}

#[tokio::test]
async fn responses_endpoint_stores_streams_and_deletes_conversation_replies() {
    let (tx, mut rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let mailbox = Arc::clone(&state.mailbox);
    let respond = async {
        for (request, reply) in [
            ("First fixture question", "First fixture reply"),
            ("Follow-up fixture question", "Follow-up fixture reply"),
        ] {
            let inbound = rx.recv().await.expect("inbound response request");
            assert_eq!(inbound.session_id, "fixture-thread");
            assert!(inbound.prompt.contains(request), "{}", inbound.prompt);
            if request == "Follow-up fixture question" {
                assert!(inbound.prompt.contains("First fixture question"));
                assert!(inbound.prompt.contains("First fixture reply"));
            }
            let sender = mailbox
                .read()
                .await
                .pending
                .get(&inbound.session_id)
                .cloned()
                .expect("pending response sender");
            sender.send(reply.to_string()).await.expect("fixture reply");
        }
    };

    let requests = async {
        let first = state
            .roundtrip(
                json_request(
                    "POST",
                    "/v1/responses",
                    serde_json::json!({
                        "conversation": "fixture-thread",
                        "input": "First fixture question",
                        "store": true,
                    }),
                ),
                None,
            )
            .await;
        assert!(first.starts_with("HTTP/1.1 200 OK"), "{first}");
        let first = json_body(&first);
        let first_id = first["id"].as_str().expect("first response id");

        let follow_up = state
            .roundtrip(
                json_request(
                    "POST",
                    "/v1/responses",
                    serde_json::json!({
                        "conversation": "fixture-thread",
                        "input": "Follow-up fixture question",
                        "store": true,
                        "stream": true,
                    }),
                ),
                None,
            )
            .await;
        assert!(follow_up.contains("text/event-stream"), "{follow_up}");
        assert!(follow_up.lines().any(|line| line == "data: [DONE]"));
        let event = follow_up
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .expect("response event");
        let second: serde_json::Value = serde_json::from_str(event).expect("response event JSON");
        assert_eq!(second["previous_response_id"], first_id);
        assert!(event.contains("Follow-up fixture reply"));
        let second_id = second["id"].as_str().expect("second response id");
        let path = format!("/v1/responses/{second_id}");

        let fetched = state.roundtrip(empty_request("GET", &path), None).await;
        assert!(fetched.starts_with("HTTP/1.1 200 OK"), "{fetched}");
        assert_eq!(json_body(&fetched), second);
        let deleted = state.roundtrip(empty_request("DELETE", &path), None).await;
        assert!(deleted.starts_with("HTTP/1.1 200 OK"), "{deleted}");
        assert_eq!(json_body(&deleted)["deleted"], true);
        assert_eq!(json_body(&deleted)["id"], second_id);
        for method in ["GET", "DELETE"] {
            let missing = state.roundtrip(empty_request(method, &path), None).await;
            assert!(missing.starts_with("HTTP/1.1 404"), "{missing}");
        }

        let missing_previous = state
            .roundtrip(
                json_request(
                    "POST",
                    "/v1/responses",
                    serde_json::json!({
                        "input": "Fixture with missing previous response",
                        "previous_response_id": second_id,
                    }),
                ),
                None,
            )
            .await;
        assert!(
            missing_previous.starts_with("HTTP/1.1 404"),
            "{missing_previous}"
        );
        assert!(missing_previous.contains("Previous response not found"));
    };
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(requests, respond);
    })
    .await
    .expect("complete response lifecycle");
}

#[tokio::test]
async fn completion_endpoints_validate_input_and_clean_up_when_inbound_is_unavailable() {
    let (tx, rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    drop(rx);
    for (path, invalid, valid) in [
        (
            "/v1/responses",
            serde_json::json!({"input": " "}),
            serde_json::json!({"input": "Fixture response request"}),
        ),
        (
            "/v1/chat/completions",
            serde_json::json!({"messages": [{"role": "system", "content": "Fixture notes"}]}),
            serde_json::json!({"messages": [{"role": "user", "content": "Fixture chat request"}]}),
        ),
    ] {
        let malformed = state
            .roundtrip(json_request("POST", path, serde_json::json!(42)), None)
            .await;
        assert!(malformed.starts_with("HTTP/1.1 400"), "{malformed}");
        let error = &json_body(&malformed)["error"];
        assert_eq!(error["type"], "invalid_request_error");
        assert!(error["message"]
            .as_str()
            .unwrap()
            .starts_with("Invalid request:"));

        let invalid = state
            .roundtrip(json_request("POST", path, invalid), None)
            .await;
        assert!(invalid.starts_with("HTTP/1.1 400"), "{invalid}");
        assert_eq!(
            json_body(&invalid)["error"]["type"],
            "invalid_request_error"
        );

        let missing = state
            .roundtrip(json_request("POST", path, valid), None)
            .await;
        assert!(missing.starts_with("HTTP/1.1 503"), "{missing}");
        assert!(missing.contains("Gateway inbound queue is unavailable"));
        assert!(state.mailbox.read().await.pending.is_empty());
        assert!(state.run_cancels.read().await.pending.is_empty());
    }
}

#[tokio::test]
async fn http_discovery_serves_health_and_model_catalogue() {
    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    for path in ["/", "/health", "/health/detailed", "/v1/health"] {
        let response = state.roundtrip(empty_request("GET", path), None).await;
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        let body = json_body(&response);
        assert_eq!(body["status"], "ok");
        assert_eq!(body["adapter"], "api-server");
        if matches!(path, "/health/detailed" | "/v1/health") {
            assert_eq!(body["features"]["responses"], true);
        }
    }

    let response = state
        .roundtrip(empty_request("GET", "/v1/models"), None)
        .await;
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    let body = json_body(&response);
    assert_eq!(body["object"], "list");
    assert!(body["data"]
        .as_array()
        .expect("model catalogue")
        .iter()
        .any(|model| model["id"] == "hermes-agent"));
}

#[tokio::test]
async fn streamed_chat_completion_deltas_preserve_multibyte_reply() {
    let reply = "Done 🎉🎉 文件已经整理好了，共有十二个文件。✅ 好的";
    let (tx, mut rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let request = json_request(
        "POST",
        "/v1/chat/completions",
        serde_json::json!({
            "messages": [{"role": "user", "content": "tidy the files"}],
            "stream": true,
        }),
    );
    let mailbox = Arc::clone(&state.mailbox);
    let answer = tokio::spawn(async move {
        let inbound = rx.recv().await.expect("inbound request");
        let sender = mailbox
            .read()
            .await
            .pending
            .get(&inbound.session_id)
            .cloned()
            .expect("pending response sender");
        sender.send(reply.to_string()).await.expect("send reply");
    });

    let response = state.roundtrip(request, None).await;
    answer.await.expect("answer task");

    assert!(response.contains("text/event-stream"), "{response}");
    let streamed: String = response
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .filter_map(|data| {
            let chunk: serde_json::Value = serde_json::from_str(data).expect("chunk json");
            chunk["choices"][0]["delta"]["content"]
                .as_str()
                .map(str::to_string)
        })
        .collect();
    assert_eq!(streamed, reply);
}

#[tokio::test]
async fn concurrent_sends_do_not_block_api_request_cleanup() {
    let adapter = Arc::new(ApiServerAdapter::new(ApiServerConfig::default()));
    let (tx, mut rx) = mpsc::channel(1);
    let (addr, handle) = spawn_one_request_server(
        Arc::clone(&adapter.mailbox),
        Arc::clone(&adapter.response_store),
        Arc::clone(&adapter.run_cancels),
        Arc::clone(&adapter.run_store),
        throwaway_cron_scheduler(),
        Arc::new(RwLock::new(Some(tx))),
        None,
    )
    .await;
    let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
    client
        .write_all(
            json_request(
                "POST",
                "/v1/chat/completions",
                serde_json::json!({
                    "messages": [{"role": "user", "content": "hello"}],
                    "stream": false,
                }),
            )
            .as_bytes(),
        )
        .await
        .expect("write request");
    let inbound = rx.recv().await.expect("inbound request");

    // Three sends race for the one-message reply mailbox, as spawned gateway
    // sends can during a turn.
    let sends: Vec<_> = ["first reply", "second message", "third message"]
        .into_iter()
        .map(|text| {
            let adapter = Arc::clone(&adapter);
            let chat_id = inbound.session_id.clone();
            tokio::spawn(async move { adapter.send_message(&chat_id, text, None).await })
        })
        .collect();

    let response = tokio::time::timeout(Duration::from_secs(5), read_http_response(client))
        .await
        .expect("API request should finish instead of waiting on the mailbox lock");
    for send in sends {
        tokio::time::timeout(Duration::from_secs(5), send)
            .await
            .expect("send should finish")
            .expect("send task")
            .expect("send result");
    }
    handle.await.expect("server task");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert_eq!(
        json_body(&response)["choices"][0]["message"]["content"],
        "first reply"
    );
    assert!(adapter.mailbox.read().await.pending.is_empty());
}

#[tokio::test]
async fn status_updates_do_not_complete_pending_http_mailbox() {
    let adapter = ApiServerAdapter::new(ApiServerConfig::default());
    let (reply_tx, mut reply_rx) = mpsc::channel(1);
    adapter
        .mailbox
        .write()
        .await
        .pending
        .insert("api-session".to_string(), reply_tx);

    adapter
        .send_or_update_status(
            "api-session",
            "lifecycle",
            "Preflight compression check: 6% context usage, no compression needed",
            None,
        )
        .await
        .expect("status update");

    let status_result =
        tokio::time::timeout(std::time::Duration::from_millis(20), reply_rx.recv()).await;
    assert!(
        status_result.is_err(),
        "status update must not satisfy API response"
    );

    adapter
        .send_message("api-session", "final assistant reply", None)
        .await
        .expect("final reply");
    let final_reply = tokio::time::timeout(std::time::Duration::from_secs(1), reply_rx.recv())
        .await
        .expect("final timeout");
    assert_eq!(final_reply.as_deref(), Some("final assistant reply"));
}

async fn api_gateway(config: GatewayConfig) -> (Arc<ApiServerAdapter>, Arc<Gateway>) {
    let adapter = Arc::new(ApiServerAdapter::new(ApiServerConfig::default()));
    let mut dm_manager = DmManager::with_pair_behavior();
    dm_manager.authorize_user("api-client");
    let gateway = Arc::new(Gateway::new(
        Arc::new(SessionManager::new(
            hermes_config::session::SessionConfig::default(),
        )),
        dm_manager,
        config,
    ));
    gateway
        .register_adapter("api_server", adapter.clone())
        .await;
    (adapter, gateway)
}

/// Runs a non-streaming gateway turn that optionally emits a tool progress
/// note before its final reply, and returns what the HTTP client receives.
async fn chat_completion_content_through_gateway(progress_note: Option<&'static str>) -> String {
    let (adapter, gateway) = api_gateway(GatewayConfig::default()).await;
    let gateway_for_turn = Arc::downgrade(&gateway);
    gateway
        .set_message_handler_with_context(Arc::new(move |_messages, ctx| {
            let gateway = gateway_for_turn.clone();
            Box::pin(async move {
                if let Some(note) = progress_note {
                    let gateway = gateway.upgrade().expect("gateway alive during turn");
                    gateway
                        .send_non_conversational_message(&ctx.platform, &ctx.chat_id, note, None)
                        .await?;
                }
                Ok("final assistant reply".to_string())
            })
        }))
        .await;
    chat_completion_through_gateway(&adapter, &gateway).await
}

/// Sends one non-streaming chat completion, routes it through `gateway` and
/// returns the assistant content the HTTP client receives.
async fn chat_completion_through_gateway(adapter: &ApiServerAdapter, gateway: &Gateway) -> String {
    let (tx, mut rx) = mpsc::channel(1);
    let (addr, handle) = spawn_one_request_server(
        Arc::clone(&adapter.mailbox),
        Arc::clone(&adapter.response_store),
        Arc::clone(&adapter.run_cancels),
        Arc::clone(&adapter.run_store),
        throwaway_cron_scheduler(),
        Arc::new(RwLock::new(Some(tx))),
        None,
    )
    .await;
    let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
    client
        .write_all(
            json_request(
                "POST",
                "/v1/chat/completions",
                serde_json::json!({
                    "messages": [{"role": "user", "content": "list the files"}],
                    "stream": false,
                }),
            )
            .as_bytes(),
        )
        .await
        .expect("write request");

    let inbound = rx.recv().await.expect("inbound request");
    gateway
        .route_message(&IncomingMessage {
            platform: "api_server".to_string(),
            chat_id: inbound.session_id.clone(),
            user_id: inbound.user_id.clone(),
            text: inbound.prompt.clone(),
            message_id: Some(inbound.request_id.clone()),
            thread_id: None,
            is_dm: true,
        })
        .await
        .expect("route api request");

    let response = read_http_response(client).await;
    handle.await.expect("server task");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    json_body(&response)["choices"][0]["message"]["content"]
        .as_str()
        .expect("assistant content")
        .to_string()
}

#[tokio::test]
async fn chat_completion_returns_final_reply_after_tool_progress_note() {
    let content = chat_completion_content_through_gateway(Some("💻 terminal: \"ls\"")).await;
    assert_eq!(content, "final assistant reply");
}

#[tokio::test]
async fn chat_completion_returns_final_reply_after_progress_note_with_image_link() {
    let content = chat_completion_content_through_gateway(Some(
        "🌐 browser: \"![shot](https://example.com/shot.png)\"",
    ))
    .await;
    assert_eq!(content, "final assistant reply");
}

#[tokio::test]
async fn chat_completion_returns_final_reply_without_tool_use() {
    let content = chat_completion_content_through_gateway(None).await;
    assert_eq!(content, "final assistant reply");
}

#[tokio::test]
async fn chat_completion_returns_final_reply_when_gateway_streams() {
    let (adapter, gateway) = api_gateway(GatewayConfig {
        streaming_enabled: true,
        ..GatewayConfig::default()
    })
    .await;
    gateway
        .set_streaming_handler_with_context(Arc::new(|_messages, _ctx, on_chunk| {
            Box::pin(async move {
                on_chunk("partial preview text long enough to flush the stream buffer".to_string());
                // Let the spawned preview send reach the adapter before the
                // turn ends, as it would during a real streamed turn.
                tokio::time::sleep(Duration::from_millis(50)).await;
                Ok("final assistant reply".to_string())
            })
        }))
        .await;
    let content = chat_completion_through_gateway(&adapter, &gateway).await;
    assert_eq!(content, "final assistant reply");
}

#[tokio::test]
async fn api_jobs_endpoint_crud_filters_and_actions() {
    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);

    let create_response = state
        .roundtrip(
            json_request(
                "POST",
                "/api/jobs",
                serde_json::json!({
                    "name": "test-job",
                    "schedule": "*/5 * * * *",
                    "prompt": "do something",
                    "repeat": 2,
                }),
            ),
            None,
        )
        .await;
    assert!(create_response.starts_with("HTTP/1.1 200 OK"));
    let created = json_body(&create_response);
    let job_id = created["job"]["id"].as_str().expect("job id").to_string();
    assert_eq!(created["job"]["name"], "test-job");
    assert_eq!(created["job"]["deliver"], "local");
    assert_eq!(created["job"]["enabled"], true);

    let list_response = state
        .roundtrip(empty_request("GET", "/api/jobs"), None)
        .await;
    let list = json_body(&list_response);
    assert_eq!(list["jobs"].as_array().expect("jobs").len(), 1);

    let update_response = state
        .roundtrip(
            json_request(
                "PATCH",
                &format!("/api/jobs/{job_id}"),
                serde_json::json!({
                    "name": "updated-name",
                    "skill": "browser",
                    "evil_field": "ignored",
                    "__proto__": "ignored",
                }),
            ),
            None,
        )
        .await;
    assert!(update_response.starts_with("HTTP/1.1 200 OK"));
    assert_eq!(json_body(&update_response)["job"]["name"], "updated-name");
    assert_eq!(
        json_body(&update_response)["job"]["skills"],
        serde_json::json!(["browser"])
    );

    let no_valid_update_response = state
        .roundtrip(
            json_request(
                "PATCH",
                &format!("/api/jobs/{job_id}"),
                serde_json::json!({"evil_field": "ignored"}),
            ),
            None,
        )
        .await;
    assert!(no_valid_update_response.starts_with("HTTP/1.1 400 Bad Request"));

    let pause_response = state
        .roundtrip(
            json_request(
                "POST",
                &format!("/api/jobs/{job_id}/pause"),
                serde_json::json!({}),
            ),
            None,
        )
        .await;
    assert!(pause_response.starts_with("HTTP/1.1 200 OK"));
    assert_eq!(json_body(&pause_response)["job"]["enabled"], false);

    let filtered_response = state
        .roundtrip(empty_request("GET", "/api/jobs"), None)
        .await;
    assert!(json_body(&filtered_response)["jobs"]
        .as_array()
        .expect("jobs")
        .is_empty());

    let include_disabled_response = state
        .roundtrip(
            empty_request("GET", "/api/jobs?include_disabled=true"),
            None,
        )
        .await;
    assert_eq!(
        json_body(&include_disabled_response)["jobs"]
            .as_array()
            .expect("jobs")
            .len(),
        1
    );

    let resume_response = state
        .roundtrip(
            json_request(
                "POST",
                &format!("/api/jobs/{job_id}/resume"),
                serde_json::json!({}),
            ),
            None,
        )
        .await;
    assert!(resume_response.starts_with("HTTP/1.1 200 OK"));
    assert_eq!(json_body(&resume_response)["job"]["enabled"], true);

    let delete_response = state
        .roundtrip(
            empty_request("DELETE", &format!("/api/jobs/{job_id}")),
            None,
        )
        .await;
    assert!(delete_response.starts_with("HTTP/1.1 200 OK"));
    assert_eq!(json_body(&delete_response)["ok"], true);

    let missing_response = state
        .roundtrip(empty_request("GET", &format!("/api/jobs/{job_id}")), None)
        .await;
    assert!(missing_response.starts_with("HTTP/1.1 404 Not Found"));
}

/// `gateway.multiplex_profiles` adds no `/p/<profile>/` prefix yet: with multiplexing off, every
/// path under `/p/`, `/p/default/` included, is an unknown route, with or without a key.
#[tokio::test]
async fn profile_prefix_paths_are_not_found_without_multiplexing() {
    let (tx, mut rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    for path in [
        "/p/",
        "/p/default",
        "/p/default/",
        "/p/default/health",
        "/p/default/v1/models",
        "/p/work/v1/models",
    ] {
        let reply = state.roundtrip(empty_request("GET", path), None).await;
        assert!(
            reply.starts_with("HTTP/1.1 404 Not Found"),
            "{path}: {reply}"
        );
        assert_eq!(json_body(&reply)["error"]["type"], "not_found", "{path}");
    }
    let chat = json_request(
        "POST",
        "/p/default/v1/chat/completions",
        serde_json::json!({"model": "hermes", "messages": [{"role": "user", "content": "hi"}]}),
    );
    let reply = state.roundtrip(chat, None).await;
    assert!(reply.starts_with("HTTP/1.1 404 Not Found"), "{reply}");
    assert!(rx.try_recv().is_err());

    let keyed = empty_request_with_bearer("GET", "/p/default/v1/models", "sk-secret");
    let reply = state.roundtrip(keyed, Some("sk-secret".into())).await;
    assert!(reply.starts_with("HTTP/1.1 404 Not Found"), "{reply}");
}

#[tokio::test]
async fn api_jobs_endpoint_validates_input_ids_and_auth() {
    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);

    let missing_name_response = state
        .roundtrip(
            json_request(
                "POST",
                "/api/jobs",
                serde_json::json!({
                    "schedule": "*/5 * * * *",
                    "prompt": "do something",
                }),
            ),
            None,
        )
        .await;
    assert!(missing_name_response.starts_with("HTTP/1.1 400 Bad Request"));

    let unknown_field_response = state
        .roundtrip(
            json_request(
                "PATCH",
                "/api/jobs/aabbccddeeff",
                serde_json::json!({"evil_field": "ignored"}),
            ),
            None,
        )
        .await;
    assert!(unknown_field_response.starts_with("HTTP/1.1 404 Not Found"));

    let invalid_id_response = state
        .roundtrip(empty_request("GET", "/api/jobs/not-a-valid-hex!"), None)
        .await;
    assert!(invalid_id_response.starts_with("HTTP/1.1 400 Bad Request"));

    let auth_response = state
        .roundtrip(empty_request("GET", "/api/jobs"), Some("sk-secret".into()))
        .await;
    assert!(auth_response.starts_with("HTTP/1.1 401 Unauthorized"));

    let authed_response = state
        .roundtrip(
            empty_request_with_bearer("GET", "/api/jobs", "sk-secret"),
            Some("sk-secret".into()),
        )
        .await;
    assert!(authed_response.starts_with("HTTP/1.1 200 OK"));
}

#[test]
fn invalid_job_ids_return_a_consistent_error_with_or_without_context() {
    let context = ApiJobRequestContext {
        method: "GET",
        raw_path: "/api/jobs/missing",
        headers: "User-Agent: fixture client\r\n",
    };
    assert!(invalid_api_job_id_response("A0-e7", Some(context)).is_none());
    let overlong = "a".repeat(65);
    for id in ["", "missing", overlong.as_str()] {
        let (status, body) = invalid_api_job_id_response(id, Some(context)).unwrap();
        assert_eq!((status.code, status.reason), (400, "Bad Request"));
        assert_eq!(body["error"]["message"], "Invalid job id");
        assert_eq!(body["error"]["type"], "invalid_request_error");
        assert_eq!(body["error"]["code"], "400");
        let (status_without_context, body_without_context) =
            invalid_api_job_id_response(id, None).unwrap();
        assert_eq!(status_without_context.code, status.code);
        assert_eq!(status_without_context.reason, status.reason);
        assert_eq!(body_without_context, body);
    }
}

#[test]
fn job_audit_context_omits_missing_fields_and_bounds_unicode_metadata() {
    let context = ApiJobRequestContext {
        method: " ",
        raw_path: "",
        headers: "User-Agent:  \r\n",
    };
    assert_eq!(audit_log_suffix(context), "source='unknown'");

    let prefix = "/api/jobs/";
    let path = format!("  {prefix}{}  ", "é".repeat(510));
    let expected_path = format!("{prefix}{}", "é".repeat(500 - prefix.len()));
    let context = ApiJobRequestContext {
        method: "  GET ",
        raw_path: &path,
        headers: concat!(
            "GET /api/jobs/missing HTTP/1.1\r\n",
            "Host: localhost\r\n",
            "x-forwarded-for: 192.0.2.15, 198.51.100.2 \r\n",
            "X-Real-IP: 203.0.113.7\r\n",
            "USER-AGENT:\tfixture: client\r\n",
        ),
    };
    assert_eq!(
        audit_log_suffix(context),
        format!(
            r#"forwarded_for="192.0.2.15, 198.51.100.2" real_ip="203.0.113.7" method="GET" path="{expected_path}" user_agent="fixture: client""#
        )
    );
    assert_eq!(clean_audit_log_value(Some("one\r\ntwo"), 20), "one  two");
}

#[tokio::test]
async fn cron_fire_endpoint_uses_nas_auth_not_generic_api_token() {
    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);

    let response = state
        .roundtrip(
            json_request(
                "POST",
                "/api/cron/fire",
                serde_json::json!({"job_id": "job-1"}),
            ),
            Some("api-secret".to_string()),
        )
        .await;
    assert!(response.starts_with("HTTP/1.1 401 Unauthorized"));
    let body = json_body(&response);
    assert_eq!(
        body["error"]["message"].as_str(),
        Some("Missing Chronos bearer token")
    );
}

#[tokio::test]
async fn api_jobs_endpoint_manual_run_updates_job_state() {
    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let create_response = state
        .roundtrip(
            json_request(
                "POST",
                "/api/jobs",
                serde_json::json!({
                    "name": "script-job",
                    "schedule": "*/5 * * * *",
                    "prompt": "run script",
                    "script": "printf job-ok",
                    "no_agent": true,
                }),
            ),
            None,
        )
        .await;
    assert!(create_response.starts_with("HTTP/1.1 200 OK"));
    let job_id = json_body(&create_response)["job"]["id"]
        .as_str()
        .expect("job id")
        .to_string();

    let run_response = state
        .roundtrip(
            json_request(
                "POST",
                &format!("/api/jobs/{job_id}/run"),
                serde_json::json!({}),
            ),
            None,
        )
        .await;
    assert!(run_response.starts_with("HTTP/1.1 200 OK"));
    let run = json_body(&run_response);
    assert_eq!(run["job"]["id"], job_id);
    assert!(run["job"]["last_run"].is_string());
    let stored = state
        .cron_scheduler
        .get_job(&job_id)
        .await
        .expect("stored job");
    assert!(stored.owner.as_ref().is_some_and(|o| o.is_local_cli()));
}

#[test]
fn resolve_api_cron_owner_fails_closed_on_config_error_and_empty_scope() {
    let err = resolve_api_cron_owner::<String>(Err("bad yaml".into())).unwrap_err();
    assert_eq!(err["error"]["type"], "server_error");
    assert!(err["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("bad yaml"));

    let mut empty_cfg = hermes_config::GatewayConfig::default();
    empty_cfg
        .platform_toolsets
        .insert("cron".to_string(), vec!["cronjob".to_string()]);
    let empty_err = resolve_api_cron_owner::<String>(Ok(empty_cfg)).unwrap_err();
    assert_eq!(empty_err["error"]["type"], "server_error");
    assert!(empty_err["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("no tools are authorised"));

    let ok_owner =
        resolve_api_cron_owner::<String>(Ok(hermes_config::GatewayConfig::default())).unwrap();
    assert!(ok_owner.is_local_cli());
    assert!(!ok_owner.tool_scope.is_empty());
}

#[tokio::test]
async fn runs_endpoint_starts_completes_status_and_events() {
    let (tx, mut rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let start_response = state
        .roundtrip(
            json_request(
                "POST",
                "/v1/runs",
                serde_json::json!({
                    "model": "hermes-agent",
                    "input": "hello",
                    "session_id": "space-session",
                }),
            ),
            None,
        )
        .await;

    assert!(start_response.starts_with("HTTP/1.1 202 Accepted"));
    let start = json_body(&start_response);
    assert_eq!(start["status"], "started");
    let run_id = start["run_id"].as_str().expect("run id").to_string();
    assert!(run_id.starts_with("run_"));

    let inbound = rx.recv().await.expect("inbound run");
    assert_eq!(inbound.request_id, run_id);
    assert_eq!(inbound.session_id, "space-session");
    assert_eq!(inbound.prompt, "hello");

    let sender = state
        .mailbox
        .read()
        .await
        .pending
        .get("space-session")
        .cloned()
        .expect("pending run response");
    sender.send("done".to_string()).await.expect("send reply");
    let record = wait_for_run_status(&state.run_store, &run_id, "completed").await;
    assert_eq!(record.output.as_deref(), Some("done"));

    let status_response = state
        .roundtrip(empty_request("GET", &format!("/v1/runs/{run_id}")), None)
        .await;
    assert!(status_response.starts_with("HTTP/1.1 200 OK"));
    let status = json_body(&status_response);
    assert_eq!(status["run_id"], run_id);
    assert_eq!(status["status"], "completed");
    assert_eq!(status["session_id"], "space-session");
    assert_eq!(status["output"], "done");
    assert_eq!(status["last_event"], "run.completed");
    assert!(status["usage"]["total_tokens"].as_u64().unwrap_or_default() > 0);

    let events_response = state
        .roundtrip(
            empty_request("GET", &format!("/v1/runs/{run_id}/events")),
            None,
        )
        .await;
    assert!(events_response.starts_with("HTTP/1.1 200 OK"));
    assert!(events_response.contains("Content-Type: text/event-stream"));
    assert!(events_response.contains("event: run.completed"));
    assert!(events_response.contains("\"output\":\"done\""));
    assert!(events_response.contains("data: [DONE]"));
}

#[tokio::test]
async fn runs_endpoint_rejects_invalid_history_without_allocating_run() {
    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let response = state
        .roundtrip(
            json_request(
                "POST",
                "/v1/runs",
                serde_json::json!({
                    "input": "hello",
                    "conversation_history": {"role": "user"},
                }),
            ),
            None,
        )
        .await;

    assert!(response.starts_with("HTTP/1.1 400 Bad Request"));
    assert!(state.run_store.read().await.records.is_empty());
}

#[tokio::test]
async fn runs_stop_marks_active_run_cancelled_and_events_emit_failure() {
    let (tx, mut rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let start_response = state
        .roundtrip(
            json_request("POST", "/v1/runs", serde_json::json!({"input": "hold"})),
            None,
        )
        .await;
    let run_id = json_body(&start_response)["run_id"]
        .as_str()
        .expect("run id")
        .to_string();
    let inbound = rx.recv().await.expect("inbound run");
    assert_eq!(inbound.request_id, run_id);

    let stop_response = state
        .roundtrip(
            json_request(
                "POST",
                &format!("/v1/runs/{run_id}/stop"),
                serde_json::json!({}),
            ),
            None,
        )
        .await;
    assert!(stop_response.starts_with("HTTP/1.1 200 OK"));
    let stop = json_body(&stop_response);
    assert_eq!(stop["run_id"], run_id);
    assert_eq!(stop["status"], "stopping");

    let record = wait_for_run_status(&state.run_store, &run_id, "cancelled").await;
    assert_eq!(record.last_event.as_deref(), Some("run.failed"));

    let status_response = state
        .roundtrip(empty_request("GET", &format!("/v1/runs/{run_id}")), None)
        .await;
    let status = json_body(&status_response);
    assert_eq!(status["status"], "cancelled");

    let events_response = state
        .roundtrip(
            empty_request("GET", &format!("/v1/runs/{run_id}/events")),
            None,
        )
        .await;
    assert!(events_response.contains("event: run.failed"));
    assert!(events_response.contains("Run stopped"));
}

#[tokio::test]
async fn runs_approval_without_pending_returns_conflict() {
    let (tx, mut rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let start_response = state
        .roundtrip(
            json_request("POST", "/v1/runs", serde_json::json!({"input": "hello"})),
            None,
        )
        .await;
    let run_id = json_body(&start_response)["run_id"]
        .as_str()
        .expect("run id")
        .to_string();

    let inbound = rx.recv().await.expect("inbound run");
    let sender = state
        .mailbox
        .read()
        .await
        .pending
        .get(&inbound.session_id)
        .cloned()
        .expect("pending run response");
    sender.send("done".to_string()).await.expect("send reply");
    let _record = wait_for_run_status(&state.run_store, &run_id, "completed").await;

    let path = format!("/v1/runs/{run_id}/approval");
    let invalid_approval = state
        .roundtrip(
            json_request("POST", &path, serde_json::json!({"choice": 42})),
            None,
        )
        .await;
    assert!(invalid_approval.starts_with("HTTP/1.1 400 Bad Request"));
    assert_eq!(
        json_body(&invalid_approval)["error"]["type"],
        "invalid_request_error"
    );

    let approval_response = state
        .roundtrip(
            json_request(
                "POST",
                &path,
                serde_json::json!({"choice": "once", "all": "false"}),
            ),
            None,
        )
        .await;
    assert!(approval_response.starts_with("HTTP/1.1 409 Conflict"));
    let body = json_body(&approval_response);
    assert_eq!(body["error"]["code"], "409");
    assert_eq!(body["error"]["type"], "approval_not_pending");
}

#[tokio::test]
async fn runs_endpoints_require_bearer_auth_when_configured() {
    let (tx, _rx) = mpsc::channel(1);
    let state = ApiTestState::new(tx);
    let response = state
        .roundtrip(
            json_request("POST", "/v1/runs", serde_json::json!({"input": "hello"})),
            Some("sk-secret".to_string()),
        )
        .await;
    assert!(response.starts_with("HTTP/1.1 401 Unauthorized"));
    assert!(state.run_store.read().await.records.is_empty());
}

include!("job_contract_tests.rs");
include!("run_event_contract_tests.rs");
