//! Chat as Hermes Desktop drives it: `session.create`, `prompt.submit`, the streamed reply as
//! `message.*` events, and the saved transcript at `GET /api/sessions/{id}/messages`. The
//! model is a scripted OpenAI-compatible endpoint configured the way upstream's desktop tests
//! write `config.yaml`.

#[path = "support/gateway.rs"]
mod gateway;

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

const TOKEN: &str = "0123456789abcdef0123456789abcdef-test-token";

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A scripted model: every completion streams `pieces`, after `delay`, and fails with 400 when
/// the last message contains `FAIL`; each request body is kept.
#[derive(Clone)]
struct Model {
    pieces: Vec<&'static str>,
    delay: Duration,
    requests: Arc<Mutex<Vec<Value>>>,
    /// Each answer waits for a permit; a test holding them all holds the model.
    gate: Arc<tokio::sync::Semaphore>,
}

/// Permits in [`Model::gate`].
const GATE_PERMITS: u32 = 1000;

async fn complete(State(model): State<Model>, Json(body): Json<Value>) -> Response {
    let stream = body["stream"] == true;
    let fail = body["messages"]
        .as_array()
        .and_then(|m| m.last())
        .and_then(|m| m["content"].as_str().or(m["content"][0]["text"].as_str()))
        .is_some_and(|text| text.contains("FAIL"));
    model.requests.lock().unwrap().push(body);
    let _permit = model.gate.acquire().await.unwrap();
    tokio::time::sleep(model.delay).await;
    if fail {
        let error =
            json!({"error": {"message": "scripted failure", "type": "invalid_request_error"}});
        return (axum::http::StatusCode::BAD_REQUEST, Json(error)).into_response();
    }
    if !stream {
        let text: String = model.pieces.concat();
        return Json(json!({
            "id": "c", "object": "chat.completion", "model": "mock-model",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": text},
                         "finish_reason": "stop"}],
        }))
        .into_response();
    }
    let mut sse = String::new();
    for piece in &model.pieces {
        let chunk = json!({"id": "c", "object": "chat.completion.chunk", "model": "mock-model",
            "choices": [{"index": 0, "delta": {"content": piece}, "finish_reason": null}]});
        sse.push_str(&format!("data: {chunk}\n\n"));
    }
    let last = json!({"id": "c", "object": "chat.completion.chunk", "model": "mock-model",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});
    sse.push_str(&format!("data: {last}\n\ndata: [DONE]\n\n"));
    ([("content-type", "text/event-stream")], sse).into_response()
}

struct Started {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<Value>>>,
    gate: Arc<tokio::sync::Semaphore>,
    home: tempfile::TempDir,
}

/// Starts the scripted model and a gateway whose Hermes home names it as upstream's tests do
/// (`providers.<name>.api` and `key_env`).
async fn start(pieces: Vec<&'static str>, delay: Duration) -> Started {
    start_with(pieces, delay, None, "").await
}

const NATIVE_IMAGES: &str = "  image_input_mode: native\n";

/// As [`start`], with optional socket timeout and agent settings. These tests follow
/// the turn itself. Tool and index tests exercise the workspace separately.
async fn start_with(
    pieces: Vec<&'static str>,
    delay: Duration,
    write_timeout: Option<Duration>,
    agent_config: &str,
) -> Started {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let gate = Arc::new(tokio::sync::Semaphore::new(GATE_PERMITS as usize));
    let model = Model {
        pieces,
        delay,
        requests: Arc::clone(&requests),
        gate: Arc::clone(&gate),
    };
    let model_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model_addr = model_listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/chat/completions", post(complete))
        .with_state(model);
    tokio::spawn(async move { axum::serve(model_listener, app).await });

    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.yaml"),
        format!(
            "model:\n  default: mock-model\n  provider: mock\nproviders:\n  mock:\n    \
             api: http://{model_addr}/v1\n    name: Mock\n    api_mode: chat_completions\n    \
             key_env: DESKTOP_CHAT_TEST_KEY\n    models:\n      mock-model: {{}}\n\
             platform_toolsets:\n  desktop: []\nagent:\n  code_index_enabled: false\n{agent_config}"
        ),
    )
    .unwrap();
    let addr = gateway::serve(home.path(), TOKEN, write_timeout).await;
    Started {
        addr,
        requests,
        gate,
        home,
    }
}

/// A desktop connection: replies are matched by id, and events that arrive meanwhile are
/// kept for [`Client::turn_events`].
struct Client {
    socket: Socket,
    events: VecDeque<Value>,
}

async fn connect(addr: SocketAddr) -> Client {
    let request = format!("ws://{addr}/api/ws?token={TOKEN}")
        .into_client_request()
        .unwrap();
    let (socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let mut client = Client {
        socket,
        events: VecDeque::new(),
    };
    assert_eq!(client.next_json().await["params"]["type"], "gateway.ready");
    client
}

impl Client {
    async fn next_json(&mut self) -> Value {
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(20), self.socket.next())
                .await
                .expect("no frame within 20 seconds")
                .expect("socket closed");
            match frame.unwrap() {
                Message::Text(text) => return serde_json::from_str(&text).unwrap(),
                Message::Ping(_) | Message::Pong(_) => continue,
                other => panic!("unexpected frame {other:?}"),
            }
        }
    }

    async fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        // Null params are sent as absent ones, which a request may omit.
        let mut request = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if !params.is_null() {
            request["params"] = params;
        }
        self.send(id, request).await
    }

    /// Sends `request` as it is and returns the reply with `id`.
    async fn send(&mut self, id: u64, request: Value) -> Value {
        self.socket
            .send(Message::text(request.to_string()))
            .await
            .unwrap();
        loop {
            let frame = self.next_json().await;
            if frame["method"] == "event" {
                self.events.push_back(frame);
                continue;
            }
            assert_eq!(frame["id"], id, "{frame}");
            return frame;
        }
    }

    async fn create(&mut self) -> String {
        let reply = self
            .call(
                1,
                "session.create",
                json!({"source": "desktop", "cols": 96}),
            )
            .await;
        let result = &reply["result"];
        let id = result["session_id"]
            .as_str()
            .expect("a session id")
            .to_string();
        assert_eq!(result["stored_session_id"], id);
        assert_eq!(result["messages"], json!([]));
        id
    }

    async fn submit(&mut self, id: u64, session: &str, text: &str) -> Value {
        self.call(
            id,
            "prompt.submit",
            json!({"session_id": session, "text": text}),
        )
        .await
    }

    /// One turn's events up to `message.complete`: (type, payload, seq) each.
    async fn turn_events(&mut self, session: &str) -> Vec<(String, Value, u64)> {
        let mut events = Vec::new();
        loop {
            let frame = match self.events.pop_front() {
                Some(frame) => frame,
                None => self.next_json().await,
            };
            assert_eq!(frame["method"], "event", "{frame}");
            let params = &frame["params"];
            assert_eq!(params["session_id"], session, "{frame}");
            let kind = params["type"].as_str().unwrap().to_string();
            let seq = params["seq"].as_u64().expect("every event has a seq");
            let done = kind == "message.complete";
            events.push((kind, params["payload"].clone(), seq));
            if done {
                return events;
            }
        }
    }
}

async fn history(addr: SocketAddr, session: &str) -> Vec<(String, String)> {
    let response = reqwest::Client::new()
        .get(format!(
            "http://{addr}/api/sessions/{session}/messages?order=oldest&limit=500"
        ))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["role"].as_str().unwrap().to_string(),
                m["content"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_turn_streams_its_reply_and_is_saved() {
    // A character outside the BMP is 2 UTF-16 units, so the offsets differ from char counts.
    let started = start(vec!["Hello ", "wörld 😀", "!"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;

    // Like upstream's `hermes serve`, this gateway refuses a submission id before running
    // anything; the desktop then sends the prompt again without one.
    let params = json!({"session_id": session, "text": "U1-x7 hi", "submission_id": "s-1"});
    let reply = client.call(2, "prompt.submit", params).await;
    assert_eq!(reply["error"]["code"], 4000, "{reply}");
    assert!(reply["error"]["message"]
        .as_str()
        .is_some_and(|m| m.contains("submission_id")));
    assert!(started.requests.lock().unwrap().is_empty());
    let reply = client.submit(3, &session, "U1-x7 hi").await;
    assert_eq!(reply["result"]["status"], "streaming", "{reply}");
    // The reply was written before any of the turn's events.
    assert!(client.events.is_empty(), "{:?}", client.events);

    let events = client.turn_events(&session).await;
    let kinds: Vec<&str> = events.iter().map(|(k, _, _)| k.as_str()).collect();
    assert_eq!(kinds.first(), Some(&"message.start"));
    assert_eq!(kinds.last(), Some(&"message.complete"));
    let seqs: Vec<u64> = events.iter().map(|(_, _, s)| *s).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    let turn_id = events[0].1["turn_id"].as_str().unwrap().to_string();

    // Each delta carries the turn, segment 0 and its UTF-16 offset in the reply.
    let mut streamed = String::new();
    for (_, payload, _) in events.iter().filter(|(k, _, _)| k == "message.delta") {
        assert_eq!(payload["turn_id"], turn_id.as_str());
        assert_eq!(payload["segment"], 0);
        assert_eq!(payload["offset"], streamed.encode_utf16().count());
        streamed.push_str(payload["text"].as_str().unwrap());
    }
    assert_eq!(streamed, "Hello wörld 😀!");
    let complete = &events.last().unwrap().1;
    assert_eq!(complete["status"], "complete");
    assert_eq!(complete["text"], "Hello wörld 😀!");

    // The model was asked once, saw the user's words and was offered no tools (this
    // configuration turns them off). The reply lacks the prompt's `U1-x7`, which the agent
    // re-asks for only when tools are offered.
    let requests = started.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let first = &requests[0];
    let messages = first["messages"].as_array().unwrap();
    assert_eq!(messages.last().unwrap()["content"], "U1-x7 hi");
    assert!(
        first["tools"].as_array().is_none_or(Vec::is_empty),
        "{first}"
    );

    assert_eq!(
        history(started.addr, &session).await,
        vec![
            ("user".to_string(), "U1-x7 hi".to_string()),
            ("assistant".to_string(), "Hello wörld 😀!".to_string()),
        ]
    );
}

#[tokio::test]
async fn a_second_turn_carries_the_first() {
    let started = start(vec!["A"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    for (n, text) in [(2, "first"), (3, "second")] {
        let reply = client.submit(n, &session, text).await;
        assert_eq!(reply["result"]["status"], "streaming", "{reply}");
        client.turn_events(&session).await;
    }
    let second = started.requests.lock().unwrap().last().unwrap().clone();
    let said: Vec<(&str, &str)> = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] != "system")
        .map(|m| {
            (
                m["role"].as_str().unwrap(),
                m["content"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        said,
        vec![("user", "first"), ("assistant", "A"), ("user", "second")]
    );
    assert_eq!(history(started.addr, &session).await.len(), 4);
}

#[tokio::test]
async fn prompt_submit_refuses_bad_requests() {
    let started = start(vec!["slow"], Duration::from_millis(1500)).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let cases = [
        (json!({"text": "hi"}), 4000),
        (json!({"session_id": 7, "text": "hi"}), 4000),
        (json!({"session_id": "no-such-session", "text": "hi"}), 4001),
        (json!({"session_id": session, "text": ["hi"]}), 4000),
        (json!({"session_id": session}), 4012),
        (json!({"session_id": session, "text": "  "}), 4012),
        (json!(["hi"]), 4000),
    ];
    for (n, (params, code)) in cases.into_iter().enumerate() {
        let reply = client
            .call(10 + n as u64, "prompt.submit", params.clone())
            .await;
        assert_eq!(reply["error"]["code"], code, "{params}: {reply}");
    }

    // Params that are not an object are refused at the wire, before any method runs.
    for (n, params) in [Value::Null, json!(5)].into_iter().enumerate() {
        let id = 20 + n as u64;
        let request =
            json!({"jsonrpc": "2.0", "id": id, "method": "prompt.submit", "params": params});
        let reply = client.send(id, request).await;
        assert_eq!(reply["error"]["code"], -32600, "{reply}");
    }
    assert!(started.requests.lock().unwrap().is_empty());

    // One turn at a time per session: a second submit while the first runs waits for it.
    let reply = client.submit(30, &session, "one").await;
    assert_eq!(reply["result"]["status"], "streaming");
    let reply = client.submit(31, &session, "two").await;
    assert_eq!(reply["result"]["status"], "queued", "{reply}");
    client.turn_events(&session).await;
    client.turn_events(&session).await;
    let reply = client.submit(32, &session, "three").await;
    assert_eq!(reply["result"]["status"], "streaming", "{reply}");
}

/// A prompt sent during a turn runs after it, with the first turn's reply in its context, and
/// both are saved in order.
#[tokio::test]
async fn a_prompt_sent_during_a_turn_runs_after_it() {
    let started = start(vec!["re", "ply"], Duration::from_millis(500)).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let reply = client.submit(2, &session, "first").await;
    assert_eq!(reply["result"]["status"], "streaming", "{reply}");
    let reply = client.submit(3, &session, "second").await;
    assert_eq!(reply["result"]["status"], "queued", "{reply}");
    let first = client.turn_events(&session).await;
    let second = client.turn_events(&session).await;
    assert!(first.last().unwrap().2 < second[0].2);
    assert_eq!(second[0].0, "message.start");
    assert_eq!(second.last().unwrap().1["text"], "reply");
    let requests = started.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let context = requests[1]["messages"].to_string();
    assert!(
        context.contains("first") && context.contains("reply"),
        "{context}"
    );
    assert_eq!(
        history(started.addr, &session).await,
        [
            ("user".to_string(), "first".to_string()),
            ("assistant".to_string(), "reply".to_string()),
            ("user".to_string(), "second".to_string()),
            ("assistant".to_string(), "reply".to_string()),
        ]
    );
}

/// A session holds at most 16 prompts behind its running turn; the next is refused as busy.
#[tokio::test]
async fn a_full_queue_refuses_the_next_prompt() {
    let started = start(vec!["ok"], Duration::from_millis(3000)).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let reply = client.submit(2, &session, "running").await;
    assert_eq!(reply["result"]["status"], "streaming", "{reply}");
    for n in 0..16 {
        let reply = client
            .submit(10 + n, &session, &format!("waiting {n}"))
            .await;
        assert_eq!(reply["result"]["status"], "queued", "{n}: {reply}");
    }
    let reply = client.submit(30, &session, "one too many").await;
    assert_eq!(reply["error"]["code"], 4009, "{reply}");
}

/// Every connection that prompts a session gets its turns' events, each with the same seq.
#[tokio::test]
async fn a_turn_streams_to_every_connection_on_its_session() {
    let started = start(vec!["shared"], Duration::ZERO).await;
    let mut owner = connect(started.addr).await;
    let session = owner.create().await;
    let mut other = connect(started.addr).await;
    let reply = other.submit(2, &session, "from the other window").await;
    assert_eq!(reply["result"]["status"], "streaming", "{reply}");
    let seen_by_other = other.turn_events(&session).await;
    let seen_by_owner = owner.turn_events(&session).await;
    let seqs = |events: &[(String, Value, u64)]| events.iter().map(|e| e.2).collect::<Vec<_>>();
    assert_eq!(seqs(&seen_by_owner), seqs(&seen_by_other));
    assert_eq!(seen_by_owner.last().unwrap().1["text"], "shared");
}

/// `file.attach` (staging is tested in the crate, as it writes under the working folder):
/// each refusal comes before anything is written, and a host path is never read.
#[tokio::test]
async fn file_attach_refuses_bad_requests() {
    let started = start(vec!["x"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let data_url = "data:text/plain;base64,aGk=";
    let cases = [
        (json!({"data_url": data_url}), 4000),
        (
            json!({"session_id": "no-such-session", "data_url": data_url}),
            4001,
        ),
        (json!({"session_id": session, "path": "Cargo.toml"}), 4015),
        (json!({"session_id": session, "data_url": 5}), 4000),
        (
            json!({"session_id": session, "data_url": data_url, "name": 5}),
            4000,
        ),
        // Not base64: refused before the attachments folder is made.
        (
            json!({"session_id": session, "data_url": "data:text/plain,hi"}),
            5028,
        ),
    ];
    for (n, (params, code)) in cases.into_iter().enumerate() {
        let reply = client
            .call(10 + n as u64, "file.attach", params.clone())
            .await;
        assert_eq!(reply["error"]["code"], code, "{params}: {reply}");
    }
}

#[tokio::test]
async fn the_runtime_check_reports_the_configured_model() {
    let started = start(vec!["x"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let reply = client.call(1, "setup.runtime_check", json!({})).await;
    assert_eq!(reply["result"]["ok"], true, "{reply}");
    assert_eq!(reply["result"]["model"], "mock-model");
}

#[tokio::test]
async fn without_a_model_the_runtime_check_fails_and_a_turn_reports_an_error() {
    let home = tempfile::tempdir().unwrap();
    let config = hermes_config::GatewayConfig {
        home_dir: home.path().to_str().map(str::to_string),
        ..Default::default()
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let chat = hermes_desktop_gateway::Chat::new(config);
    tokio::spawn(hermes_desktop_gateway::serve(
        listener,
        TOKEN.to_string(),
        chat,
    ));
    let mut client = connect(addr).await;

    let reply = client.call(1, "setup.runtime_check", Value::Null).await;
    assert_eq!(reply["result"]["ok"], false, "{reply}");

    let session = client.create().await;
    let reply = client.submit(2, &session, "hi").await;
    assert_eq!(reply["result"]["status"], "streaming");
    let events = client.turn_events(&session).await;
    let complete = &events.last().unwrap().1;
    assert_eq!(complete["status"], "error", "{complete}");
    assert!(complete["error"].as_str().is_some_and(|e| !e.is_empty()));
}

/// The transcript route needs the token in `X-Hermes-Session-Token` and the WebSocket's
/// Origin rule; an id that cannot name a session is not looked up.
#[tokio::test]
async fn the_messages_route_needs_the_token() {
    let started = start(vec!["x"], Duration::ZERO).await;
    let url = |id: &str| format!("http://{}/api/sessions/{id}/messages", started.addr);
    let client = reqwest::Client::new();
    let status = |request: reqwest::RequestBuilder| async move {
        request.send().await.unwrap().status().as_u16()
    };

    assert_eq!(status(client.get(url("abc"))).await, 401);
    assert_eq!(
        status(
            client
                .get(url("abc"))
                .header("x-hermes-session-token", "wrong")
        )
        .await,
        401
    );
    // The query token is the WebSocket's; it does not open HTTP routes.
    assert_eq!(
        status(client.get(format!("{}?token={TOKEN}", url("abc")))).await,
        401
    );
    assert_eq!(
        status(
            client
                .get(url("abc"))
                .header("x-hermes-session-token", TOKEN)
                .header("origin", "https://attacker.example")
        )
        .await,
        403
    );
    for id in ["a%20b", "%2E%2E", "a%2Fb"] {
        assert_eq!(
            status(client.get(url(id)).header("x-hermes-session-token", TOKEN)).await,
            404,
            "{id}"
        );
    }
    assert_eq!(history(started.addr, "no-such-session").await, vec![]);
}

/// `order=latest` keeps the newest `limit` messages, still oldest first.
#[tokio::test]
async fn history_order_and_limit() {
    let started = start(vec!["A"], Duration::ZERO).await;
    let addr = started.addr;
    let mut client = connect(addr).await;
    let session = client.create().await;
    for (n, text) in [(2, "first"), (3, "second")] {
        client.submit(n, &session, text).await;
        client.turn_events(&session).await;
    }
    let page = |query: &'static str| {
        let url = format!("http://{addr}/api/sessions/{session}/messages?{query}");
        async move {
            let body: Value = reqwest::Client::new()
                .get(url)
                .header("x-hermes-session-token", TOKEN)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["content"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(page("order=latest&limit=2").await, ["second", "A"]);
    assert_eq!(page("order=oldest&limit=1").await, ["first"]);
    assert_eq!(page("limit=nonsense").await.len(), 4);
}

/// At most 8 turns run at once across the gateway; a ninth is refused until one ends.
#[tokio::test]
async fn turns_beyond_the_cap_are_refused() {
    let started = start(vec!["reply"], Duration::ZERO).await;
    let held = started.gate.acquire_many(GATE_PERMITS).await.unwrap();
    let mut client = connect(started.addr).await;
    let mut sessions = Vec::new();
    for _ in 0..9 {
        sessions.push(client.create().await);
    }
    for (n, session) in sessions[..8].iter().enumerate() {
        let reply = client.submit(10 + n as u64, session, "hi").await;
        assert_eq!(reply["result"]["status"], "streaming", "{reply}");
    }
    let reply = client.submit(30, &sessions[8], "hi").await;
    assert_eq!(reply["error"]["code"], 4090, "{reply}");
    drop(held);
    // A completed turn frees a slot.
    let mut reply = client.submit(31, &sessions[8], "hi").await;
    for id in 32..60 {
        if reply["result"]["status"] == "streaming" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        reply = client.submit(id, &sessions[8], "hi").await;
    }
    assert_eq!(reply["result"]["status"], "streaming", "{reply}");
}

/// A failed turn reports the error and keeps the user's prompt, which the next turn sends.
#[tokio::test]
async fn a_failed_turn_keeps_the_prompt() {
    let started = start(vec!["B"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;

    client.submit(2, &session, "FAIL please").await;
    let events = client.turn_events(&session).await;
    let complete = &events.last().unwrap().1;
    assert_eq!(complete["status"], "error", "{complete}");
    assert_eq!(
        history(started.addr, &session).await,
        vec![("user".to_string(), "FAIL please".to_string())]
    );

    client.submit(3, &session, "again").await;
    let events = client.turn_events(&session).await;
    assert_eq!(events.last().unwrap().1["status"], "complete");
    let last = started.requests.lock().unwrap().last().unwrap().clone();
    let said: Vec<&str> = last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert_eq!(said, ["FAIL please", "again"]);
}

/// A failure after a saved turn rewrites the session's rows as the stored ones, the system
/// prompt included, each once, then the failed prompt.
#[tokio::test]
async fn a_failed_turn_keeps_the_saved_rows_once() {
    let started = start(vec!["B"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    client.submit(2, &session, "first").await;
    client.turn_events(&session).await;
    let store = hermes_agent::SessionPersistence::new(started.home.path());
    let roles = |rows: Vec<hermes_core::Message>| {
        rows.into_iter()
            .map(|m| (format!("{:?}", m.role), m.content.unwrap_or_default()))
            .collect::<Vec<_>>()
    };
    let saved = roles(store.load_session(&session).unwrap());
    assert_eq!(
        saved.first().map(|r| r.0.as_str()),
        Some("System"),
        "{saved:?}"
    );

    client.submit(3, &session, "FAIL now").await;
    let events = client.turn_events(&session).await;
    assert_eq!(events.last().unwrap().1["status"], "error");
    let mut expected = saved.clone();
    expected.push(("User".to_string(), "FAIL now".to_string()));
    assert_eq!(roles(store.load_session(&session).unwrap()), expected);
}

type PlainSocket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

async fn next_text(ws: &mut PlainSocket) -> Value {
    loop {
        if let Message::Text(text) = ws.next().await.unwrap().unwrap() {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

/// A connection that sends a prompt and then reads nothing, with a small receive buffer so
/// its turn's frames stop at the socket.
async fn stalled_turn(addr: SocketAddr) -> (PlainSocket, String) {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    let stream = socket.connect(addr).await.unwrap();
    let request = format!("ws://{addr}/api/ws?token={TOKEN}")
        .into_client_request()
        .unwrap();
    let (mut ws, _) = tokio_tungstenite::client_async(request, stream)
        .await
        .unwrap();
    assert_eq!(next_text(&mut ws).await["params"]["type"], "gateway.ready");
    let create = json!({"jsonrpc": "2.0", "id": 1, "method": "session.create", "params": {}});
    ws.send(Message::text(create.to_string())).await.unwrap();
    let session = next_text(&mut ws).await["result"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let submit = json!({"jsonrpc": "2.0", "id": 2, "method": "prompt.submit",
        "params": {"session_id": session, "text": "hi"}});
    ws.send(Message::text(submit.to_string())).await.unwrap();
    (ws, session)
}

fn open_saved_reply_db(started: &Started) -> rusqlite::Connection {
    let store = hermes_agent::SessionPersistence::new(started.home.path());
    store.ensure_db().expect("initialise test session database");
    let db = rusqlite::Connection::open_with_flags(
        store.db_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open test session database for reading");
    // The gateway writes whilst this polls; wait out its locks as its own connections do.
    db.busy_timeout(Duration::from_secs(30))
        .expect("set busy timeout");
    db
}

async fn wait_for_saved_reply(db: &rusqlite::Connection, session: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    // Only the presence of a reply matters here. Reading the full HTTP history
    // also checks the schema and serialises previously saved messages.
    let mut saved = db
        .prepare(
            "SELECT EXISTS(
                SELECT 1 FROM messages WHERE session_id = ?1 AND active = 1 AND role = 'assistant'
            )",
        )
        .expect("prepare saved reply check");
    while !saved
        .query_row([session], |row| row.get::<_, bool>(0))
        .expect("check for saved reply")
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "turn {session} did not finish"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A finished turn keeps its slot until its events are written, so readers that stop reading
/// cannot pile up finished replies past the turn cap; a write that waits past the timeout
/// closes the connection and frees the slot.
#[tokio::test]
async fn a_stalled_reader_holds_its_turn_slot_until_it_is_closed() {
    // 4 MiB streamed and the same again in message.complete: more than a loopback socket's
    // buffers hold, so each stalled connection's writes stop. The reply streams as 4 frames
    // of 1 MiB because Windows takes a whole send while less than its send buffer (64 KiB) is
    // queued, so 2 large frames would both be taken and the slot freed.
    let piece: &'static str = Box::leak("x".repeat(1 << 20).into_boxed_str());
    // The timeout runs from when each frame is queued. A turn's last event is queued after its
    // reply is saved, and the gateway saves one turn at a time, so the first turn's deadline
    // runs whilst the other 7 are saved: those saves and the check below must fit inside it.
    // 30 seconds allowed only about 4 seconds a save of 8 MiB on a slow runner; 90 allows 12.
    let timeout = Duration::from_secs(90);
    let started = start_with(vec![piece; 4], Duration::ZERO, Some(timeout), "").await;
    let saved_replies = open_saved_reply_db(&started);
    let mut stalled = Vec::new();
    for _ in 0..8 {
        stalled.push(stalled_turn(started.addr).await);
    }
    // Each turn has finished once its reply is saved.
    for (_, session) in &stalled {
        wait_for_saved_reply(&saved_replies, session).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;

    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let reply = client.submit(2, &session, "hi").await;
    assert_eq!(reply["error"]["code"], 4090, "{reply}");

    // Use real time until all 8 replies are saved and a ninth turn is refused.
    // Advance only the write timeout, then let the sockets close in real time.
    let deadline = tokio::time::Instant::now() + timeout * 4;
    tokio::time::pause();
    tokio::time::advance(timeout).await;
    tokio::time::resume();
    let mut id = 3;
    let mut reply = client.submit(id, &session, "hi").await;
    while reply["result"]["status"] != "streaming" {
        assert!(tokio::time::Instant::now() < deadline, "{reply}");
        tokio::time::sleep(Duration::from_millis(250)).await;
        id += 1;
        reply = client.submit(id, &session, "hi").await;
    }
    drop(stalled);
}

/// A reader that pauses 4 seconds, takes one frame and pauses 4 more never makes a single
/// write wait the 6 second write timeout, yet the turn's last event, which carries its slot,
/// waits 8 seconds. A frame not written within the timeout of being queued closes the
/// connection, so that event is never delivered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_reader_is_closed_once_a_frame_has_waited_the_write_timeout() {
    // 8 MiB streamed as 8 frames of 1 MiB, and the same again in message.complete: more than
    // a loopback socket's buffers hold, so later frames wait for the reader.
    let piece: &'static str = Box::leak("x".repeat(1 << 20).into_boxed_str());
    let timeout = Duration::from_secs(6);
    let pause = Duration::from_secs(4);
    let started = start_with(vec![piece; 8], Duration::ZERO, Some(timeout), "").await;
    let saved_replies = open_saved_reply_db(&started);
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let submitted = tokio::time::Instant::now();
    let reply = client.submit(2, &session, "hi").await;
    assert_eq!(reply["result"]["status"], "streaming", "{reply}");
    // Every frame of the turn is queued once its reply is saved.
    wait_for_saved_reply(&saved_replies, &session).await;

    // The frames were queued before the saved reply was seen, so on a slow runner the
    // connection can close before the first delta is read. Each frame's deadline runs from its
    // queueing, which follows the submit, so no close may come before the write timeout.
    tokio::time::sleep(pause).await;
    let mut paused_again = false;
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(20), client.socket.next())
            .await
            .expect("no frame and no close within 20 seconds");
        match frame {
            Some(Ok(Message::Text(text))) => {
                let frame: Value = serde_json::from_str(&text).unwrap();
                assert_ne!(
                    frame["params"]["type"], "message.complete",
                    "the turn's last event reached a reader that paused twice for {pause:?}"
                );
                if !paused_again && frame["params"]["type"] == "message.delta" {
                    paused_again = true;
                    tokio::time::sleep(pause).await;
                }
            }
            Some(Ok(Message::Close(_)) | Err(_)) | None => {
                assert!(
                    paused_again || submitted.elapsed() >= timeout,
                    "closed {:?} after the submit, before the write timeout",
                    submitted.elapsed()
                );
                break;
            }
            Some(Ok(_)) => {}
        }
    }
}

/// A frame already past its deadline closes the connection even when the socket could take it
/// at once: with no time allowed, not even `gateway.ready` is written.
#[tokio::test]
async fn a_frame_past_its_deadline_is_not_written_even_to_an_idle_socket() {
    let started = start_with(vec!["hi"], Duration::ZERO, Some(Duration::ZERO), "").await;
    let request = format!("ws://{}/api/ws?token={TOKEN}", started.addr)
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(20), socket.next())
        .await
        .expect("no frame and no close within 20 seconds");
    assert!(
        !matches!(frame, Some(Ok(Message::Text(_)))),
        "a frame past its deadline was written: {frame:?}"
    );
}

/// The deadline is per frame, not per turn: a turn that runs longer than the write timeout
/// still reaches a client that keeps reading.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_longer_than_the_write_timeout_reaches_a_reader_that_keeps_up() {
    let timeout = Duration::from_secs(1);
    let started = start_with(vec!["slow ", "reply"], timeout * 3, Some(timeout), "").await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let reply = client.submit(2, &session, "hi").await;
    assert_eq!(reply["result"]["status"], "streaming", "{reply}");
    let events = client.turn_events(&session).await;
    let (kind, payload, _) = events.last().unwrap();
    assert_eq!(kind, "message.complete");
    assert_eq!(payload["text"], "slow reply", "{payload}");
}

/// The first turn event arrives while a separate connection still holds the session database.
/// Releasing the database after that event lets the turn finish normally.
#[tokio::test]
async fn a_slow_session_read_does_not_hold_the_turns_first_event() {
    let started = start_with(vec!["ok"], Duration::ZERO, None, "").await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let store = hermes_agent::SessionPersistence::new(started.home.path());
    store.load_session(&session).unwrap();
    let holder = rusqlite::Connection::open(store.db_path()).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let probe = rusqlite::Connection::open(store.db_path()).unwrap();
    probe.busy_timeout(Duration::ZERO).unwrap();
    let refused = probe
        .query_row("SELECT count(*) FROM sqlite_master", [], |row| {
            row.get::<_, i64>(0)
        })
        .expect_err("the database is not locked against readers");
    assert_eq!(
        refused.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy),
        "{refused}"
    );

    let reply = client.submit(2, &session, "hi").await;
    assert_eq!(reply["result"]["status"], "streaming", "{reply}");
    let first = match client.events.pop_front() {
        Some(frame) => frame,
        None => client.next_json().await,
    };
    assert_eq!(first["method"], "event", "{first}");
    assert_eq!(first["params"]["session_id"], session, "{first}");
    assert_eq!(first["params"]["type"], "message.start", "{first}");
    holder.execute_batch("COMMIT").unwrap();

    let events = client.turn_events(&session).await;
    let (kind, payload, _) = events.last().unwrap();
    assert_eq!(kind, "message.complete");
    assert_eq!(payload["text"], "ok", "{payload}");
}

/// A small payload that starts as a PNG does: the gateway checks only the signature.
fn png(tag: &str) -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    bytes.extend_from_slice(tag.as_bytes());
    bytes
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The files under `<home>/images`.
fn staged_images(home: &std::path::Path) -> Vec<std::path::PathBuf> {
    match std::fs::read_dir(home.join("images")) {
        Ok(entries) => entries.map(|e| e.unwrap().path()).collect(),
        Err(_) => Vec::new(),
    }
}

/// `image.attach_bytes` stages the bytes under the gateway's home, and the next prompt, only,
/// sends the model the image and the staged path, as upstream's remote-topology spec expects.
#[tokio::test]
async fn an_attached_image_goes_to_the_model_with_the_next_prompt() {
    // As the spec's backend: mock-model has no vision support, so only `native` sends the parts.
    let started = start_with(vec!["saw it"], Duration::ZERO, None, NATIVE_IMAGES).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let image = png("client-only");

    let params = json!({"session_id": session, "content_base64": b64(&image),
                        "filename": "../../shot.png", "ext": "exe"});
    let reply = client.call(2, "image.attach_bytes", params).await;
    let result = &reply["result"];
    assert_eq!(result["attached"], true, "{reply}");
    assert_eq!(result["count"], 1);
    assert_eq!(result["bytes"], image.len());
    // The client's name and extension are not used: the bytes name the file.
    let staged = std::path::PathBuf::from(result["path"].as_str().unwrap());
    assert_eq!(staged_images(started.home.path()), vec![staged.clone()]);
    assert_eq!(staged.extension().unwrap(), "png");
    assert_eq!(std::fs::read(&staged).unwrap(), image);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(started.home.path().join("images"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    let reply = client.submit(3, &session, "U2 what is this").await;
    assert_eq!(reply["result"]["status"], "streaming", "{reply}");
    let complete = client.turn_events(&session).await.pop().unwrap().1;
    assert_eq!(complete["status"], "complete", "{complete}");

    // Upstream's prompt text: the words, then a marker naming each staged image, which the
    // desktop matches against its own row.
    let words = format!(
        "U2 what is this\n\n[Image attached at: {}]",
        staged.display()
    );
    let user = |body: &Value| body["messages"].as_array().unwrap().last().unwrap().clone();
    let first = user(&started.requests.lock().unwrap()[0]);
    let parts = first["content"].as_array().expect("text and image parts");
    assert_eq!(parts[0]["text"], words.as_str());
    let url = parts[1]["image_url"]["url"].as_str().unwrap();
    assert_eq!(url, format!("data:image/png;base64,{}", b64(&image)));
    assert_eq!(parts.len(), 2);

    // As upstream, the saved prompt is its text, so the transcript holds no image data.
    let shown = history(started.addr, &session).await;
    assert_eq!(shown[0], ("user".to_string(), words.clone()));

    // The image went with that prompt only: the next request carries it as text.
    client.submit(4, &session, "U3 and now").await;
    client.turn_events(&session).await;
    let second = started.requests.lock().unwrap()[1]["messages"].clone();
    let users: Vec<&Value> = second
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| &m["content"])
        .collect();
    assert_eq!(users, [&json!(words), &json!("U3 and now")]);
}

/// A failed turn with an image keeps its prompt as text, as a turn that completes does.
#[tokio::test]
async fn a_failed_image_turn_keeps_its_prompt_as_text() {
    let started = start_with(vec!["x"], Duration::ZERO, None, NATIVE_IMAGES).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let params = json!({"session_id": session, "content_base64": b64(&png("x"))});
    let reply = client.call(2, "image.attach_bytes", params).await;
    let staged = reply["result"]["path"].as_str().unwrap().to_string();

    client.submit(3, &session, "FAIL with an image").await;
    let complete = client.turn_events(&session).await.pop().unwrap().1;
    assert_eq!(complete["status"], "error", "{complete}");
    let words = format!("FAIL with an image\n\n[Image attached at: {staged}]");
    assert_eq!(
        history(started.addr, &session).await,
        vec![("user".to_string(), words)]
    );
}

/// Each refusal comes before anything is written under the home.
#[tokio::test]
async fn image_attach_bytes_refuses_bad_requests() {
    let started = start(vec!["x"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let image = b64(&png("x"));
    let cases = [
        (json!({"content_base64": image}), 4000),
        (
            json!({"session_id": "no-such-session", "content_base64": image}),
            4001,
        ),
        (json!({"session_id": session}), 4015),
        (json!({"session_id": session, "content_base64": "  "}), 4015),
        (json!({"session_id": session, "content_base64": 5}), 4000),
        (
            json!({"session_id": session, "content_base64": "not base64!"}),
            4017,
        ),
        // Text, not an image, under the `data` alias.
        (json!({"session_id": session, "data": b64(b"hello")}), 4016),
    ];
    for (n, (params, code)) in cases.into_iter().enumerate() {
        let reply = client
            .call(10 + n as u64, "image.attach_bytes", params.clone())
            .await;
        assert_eq!(reply["error"]["code"], code, "{params}: {reply}");
    }
    assert!(staged_images(started.home.path()).is_empty());
}

/// An image whose request is over the 16 MiB message limit is still read, as a `file.attach`
/// request is, rather than closing the connection.
#[tokio::test]
async fn a_large_image_is_attached() {
    let started = start(vec!["x"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let mut image = png("large");
    image.resize(13 << 20, 7);
    let params = json!({"session_id": session, "content_base64": b64(&image)});
    assert!(params.to_string().len() > hermes_desktop_gateway::MAX_MESSAGE_BYTES);
    let reply = client.call(2, "image.attach_bytes", params).await;
    assert_eq!(reply["result"]["bytes"], image.len(), "{}", reply["error"]);
}

/// A request over the message limit keeps the profile it names: one this gateway does not serve
/// is refused, and nothing is staged here.
#[tokio::test]
async fn a_large_image_for_another_profile_is_refused_and_not_staged() {
    let started = start(vec!["x"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let mut image = png("large");
    image.resize(13 << 20, 7);
    let params = json!({"session_id": session, "content_base64": b64(&image), "profile": "inbox"});
    assert!(params.to_string().len() > hermes_desktop_gateway::MAX_MESSAGE_BYTES);
    let reply = client.call(2, "image.attach_bytes", params).await;
    assert_eq!(
        reply["error"]["message"], "profile_mismatch: no such profile",
        "{reply}"
    );
    assert!(staged_images(started.home.path()).is_empty());
}

/// As upstream, an empty or null `content_base64` gives way to the `data` alias, in a small
/// request and in one over the message limit.
#[tokio::test]
async fn an_empty_content_base64_gives_way_to_data() {
    let started = start(vec!["x"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let mut large = png("large");
    large.resize(13 << 20, 7);
    let cases = [
        (json!(null), png("a")),
        (json!(""), png("b")),
        (json!(""), large),
    ];
    for (n, (primary, image)) in cases.into_iter().enumerate() {
        let params = json!({"session_id": session, "content_base64": primary, "data": b64(&image)});
        let reply = client
            .call(2 + n as u64, "image.attach_bytes", params)
            .await;
        assert_eq!(reply["result"]["bytes"], image.len(), "{}", reply["error"]);
    }
    // A blank but not empty one is taken, as upstream's `or` takes it, and refused as missing.
    let params = json!({"session_id": session, "content_base64": "  ", "data": b64(&png("c"))});
    let reply = client.call(9, "image.attach_bytes", params).await;
    assert_eq!(reply["error"]["code"], 4015, "{reply}");
}

/// A staged image that can no longer be read fails the turn before the model is asked, and
/// the session keeps the prompt's words, as for any failed turn.
#[tokio::test]
async fn an_unreadable_staged_image_fails_the_turn_and_keeps_its_words() {
    let started = start_with(vec!["x"], Duration::ZERO, None, NATIVE_IMAGES).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let params = json!({"session_id": session, "content_base64": b64(&png("gone"))});
    let reply = client.call(2, "image.attach_bytes", params).await;
    let staged = reply["result"]["path"].as_str().unwrap().to_string();
    std::fs::remove_file(&staged).unwrap();

    client.submit(3, &session, "U5 look").await;
    let complete = client.turn_events(&session).await.pop().unwrap().1;
    assert_eq!(complete["status"], "error", "{complete}");
    let words = format!("U5 look\n\n[Image attached at: {staged}]");
    assert_eq!(
        history(started.addr, &session).await,
        vec![("user".to_string(), words)]
    );
    assert!(started.requests.lock().unwrap().is_empty());
}

/// Each session's staged images go with its own next prompt only, once, a prompt queued behind
/// a turn included.
#[tokio::test]
async fn staged_images_go_with_their_own_sessions_next_prompt_once() {
    let started = start_with(vec!["ok"], Duration::from_millis(1000), None, NATIVE_IMAGES).await;
    let mut client = connect(started.addr).await;
    let (a, b) = (client.create().await, client.create().await);
    let attach =
        |session: &str, tag: &str| json!({"session_id": session, "content_base64": b64(&png(tag))});
    client
        .call(10, "image.attach_bytes", attach(&a, "a1"))
        .await;
    client
        .call(11, "image.attach_bytes", attach(&b, "b1"))
        .await;
    client.submit(12, &a, "A1").await;
    // Staged during A's turn, which the model holds for a second.
    client
        .call(13, "image.attach_bytes", attach(&a, "a2"))
        .await;
    let queued = client.submit(14, &a, "A again").await;
    assert_eq!(queued["result"]["status"], "queued", "{queued}");
    client.turn_events(&a).await;
    client.turn_events(&a).await;
    client.submit(15, &a, "A2").await;
    client.turn_events(&a).await;
    client.submit(16, &b, "B1").await;
    client.turn_events(&b).await;

    let images = |body: &Value| -> Vec<String> {
        let parts = &body["messages"].as_array().unwrap().last().unwrap()["content"];
        parts
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| part["image_url"]["url"].as_str().map(str::to_string))
            .collect()
    };
    let url = |tag: &str| format!("data:image/png;base64,{}", b64(&png(tag)));
    let seen: Vec<Vec<String>> = started
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(images)
        .collect();
    assert_eq!(
        seen,
        [vec![url("a1")], vec![url("a2")], vec![], vec![url("b1")]]
    );
}

/// `session.events.since` replays the events after a watermark, from any connection.
#[tokio::test]
async fn events_since_replays_what_a_client_missed() {
    let started = start(vec!["one ", "two"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    client.submit(2, &session, "hi").await;
    let streamed = client.turn_events(&session).await;
    let last = streamed.last().unwrap().2;

    let mut late = connect(started.addr).await;
    let replay = late
        .call(
            1,
            "session.events.since",
            json!({"session_id": session, "last_seen": 0}),
        )
        .await;
    let result = &replay["result"];
    let kinds: Vec<&str> = result["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    let expected: Vec<&str> = streamed.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(kinds, expected, "{replay}");
    assert_eq!(result["count"], streamed.len(), "{replay}");
    assert_eq!(result["latest_seq"], last, "{replay}");
    assert_eq!(result["truncated"], false, "{replay}");
    assert_eq!(result["open_requests"], json!([]), "{replay}");
    let epoch = result["epoch"].as_str().unwrap().to_string();
    assert!(!epoch.is_empty());

    let caught_up = late
        .call(
            2,
            "session.events.since",
            json!({"session_id": session, "last_seen": last - 1}),
        )
        .await;
    assert_eq!(caught_up["result"]["count"], 1, "{caught_up}");
    assert_eq!(caught_up["result"]["events"][0]["type"], "message.complete");
    assert_eq!(caught_up["result"]["epoch"], epoch.as_str());

    let unknown = late
        .call(3, "session.events.since", json!({"session_id": "nope"}))
        .await;
    assert_eq!(unknown["result"]["events"], json!([]), "{unknown}");
    assert_eq!(unknown["result"]["latest_seq"], 0, "{unknown}");
    let bad = late
        .call(
            4,
            "session.events.since",
            json!({"session_id": session, "last_seen": "x"}),
        )
        .await;
    assert_eq!(bad["error"]["code"], -32602, "{bad}");
}

#[tokio::test]
async fn session_status_reports_the_requested_sessions_model_title_and_running_turn() {
    let started = start(vec!["done"], Duration::ZERO).await;
    let held = started.gate.acquire_many(GATE_PERMITS).await.unwrap();
    let mut client = connect(started.addr).await;
    let active = client.create().await;
    let idle = client.create().await;
    let read = |id: &str| json!({"session_id": id});
    let model = client
        .call(
            2,
            "config.set",
            json!({"session_id": idle, "key": "model", "value": "other-model"}),
        )
        .await;
    assert!(model.get("error").is_none(), "{model}");
    let title = client
        .call(
            3,
            "session.title",
            json!({"session_id": idle, "title": "Trip plans"}),
        )
        .await;
    assert!(title.get("error").is_none(), "{title}");
    let submitted = client.submit(4, &active, "hello").await;
    assert_eq!(submitted["result"]["status"], "streaming", "{submitted}");
    let running = client.call(5, "session.status", read(&active)).await;
    assert_eq!(
        running["result"],
        json!({"output":format!("Session ID: {active}\nConfigured model: mock:mock-model\nAgent Running: Yes")}),
        "{running}"
    );
    let other = client.call(6, "session.status", read(&idle)).await;
    assert_eq!(
        other["result"],
        json!({"output":format!("Session ID: {idle}\nTitle: Trip plans\nConfigured model: other-model\nAgent Running: No")}),
        "{other}"
    );
    drop(held);
    client.turn_events(&active).await;
    let done = client.call(7, "session.status", read(&active)).await;
    assert!(done["result"]["output"]
        .as_str()
        .unwrap()
        .ends_with("Agent Running: No"));
}

#[tokio::test]
async fn session_status_refuses_unknown_and_malformed_ids() {
    let started = start(vec!["done"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    for (params, code) in [
        (json!({}), 4001),
        (json!({"session_id":null}), 4001),
        (json!({"session_id":"missing"}), 4001),
        (json!({"session_id":3}), 4000),
    ] {
        let reply = client.call(2, "session.status", params).await;
        assert_eq!(reply["error"]["code"], code, "{reply}");
    }
}

/// `session.title` reads and sets a live session's title, which a later turn keeps; it refuses
/// an empty title, a missing id and an unknown session.
#[tokio::test]
async fn a_session_title_is_set_read_and_kept() {
    let started = start(vec!["ok"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let read = client
        .call(2, "session.title", json!({"session_id": session}))
        .await;
    assert_eq!(read["result"]["title"], "", "{read}");
    let set = client
        .call(
            3,
            "session.title",
            json!({"session_id": session, "title": "  Trip plans "}),
        )
        .await;
    assert_eq!(set["result"]["title"], "Trip plans", "{set}");
    assert_eq!(set["result"]["pending"], false, "{set}");
    client.submit(4, &session, "hello").await;
    client.turn_events(&session).await;
    let read = client
        .call(5, "session.title", json!({"session_id": session}))
        .await;
    assert_eq!(read["result"]["title"], "Trip plans", "{read}");
    assert_eq!(read["result"]["session_key"], session.as_str(), "{read}");
    let renamed = client
        .call(
            6,
            "session.title",
            json!({"session_id": session, "title": "Trip"}),
        )
        .await;
    assert_eq!(renamed["result"]["title"], "Trip", "{renamed}");
    // Upstream's sanitize_title: control, zero-width and bidi characters go, runs of
    // whitespace become one space, and 100 characters is the most it keeps.
    let cleaned = client
        .call(
            7,
            "session.title",
            json!({"session_id": session, "title": "a\u{202e}b \u{200b}\t c\u{7}\u{feff}\u{fffc}"}),
        )
        .await;
    assert_eq!(cleaned["result"]["title"], "ab c", "{cleaned}");
    let read = client
        .call(8, "session.title", json!({"session_id": session}))
        .await;
    assert_eq!(read["result"]["title"], "ab c", "{read}");
    let longest = "\u{e9}".repeat(100);
    let kept = client
        .call(
            9,
            "session.title",
            json!({"session_id": session, "title": longest}),
        )
        .await;
    assert_eq!(kept["result"]["title"], longest.as_str(), "{kept}");
    let cases = [
        (
            json!({"session_id": session, "title": "x".repeat(101)}),
            4022,
        ),
        (
            json!({"session_id": session, "title": "\u{200b}\u{202e}"}),
            4021,
        ),
        (json!({"session_id": session, "title": "   "}), 4021),
        (json!({"session_id": session, "title": null}), 4021),
        (json!({"title": "x"}), 4006),
        (json!({"session_id": "no-such-session", "title": "x"}), 4001),
        (json!({"session_id": session, "title": 7}), 4000),
    ];
    for (n, (params, code)) in cases.into_iter().enumerate() {
        let reply = client
            .call(10 + n as u64, "session.title", params.clone())
            .await;
        assert_eq!(reply["error"]["code"], code, "{params}: {reply}");
    }
}

/// The terminal UI's `session.resume` on another connection: the saved messages with `text`,
/// and the turns started on the first connection from then on.
#[tokio::test]
async fn a_legacy_resume_returns_the_messages_and_streams_later_turns() {
    let started = start(vec!["answer"], Duration::ZERO).await;
    let mut owner = connect(started.addr).await;
    let session = owner.create().await;
    owner.submit(2, &session, "question").await;
    owner.turn_events(&session).await;

    let mut other = connect(started.addr).await;
    let resumed = other
        .call(
            1,
            "session.resume",
            json!({"session_id": session, "cols": 80}),
        )
        .await;
    let result = &resumed["result"];
    assert_eq!(result["session_id"], session.as_str(), "{resumed}");
    assert_eq!(result["resumed"], session.as_str(), "{resumed}");
    assert_eq!(result["message_count"], 2, "{resumed}");
    let rows: Vec<(&str, &str)> = result["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["role"].as_str().unwrap(), r["text"].as_str().unwrap()))
        .collect();
    assert_eq!(rows, [("user", "question"), ("assistant", "answer")]);
    assert!(result["info"]["model"].is_string(), "{resumed}");
    assert_eq!(result["session_key"], session.as_str(), "{resumed}");
    assert_eq!(result["running"], false, "{resumed}");
    assert_eq!(result["status"], "idle", "{resumed}");

    owner.submit(3, &session, "again").await;
    let seen = other.turn_events(&session).await;
    assert_eq!(seen[0].0, "message.start");
    assert_eq!(seen.last().unwrap().1["text"], "answer");

    for (n, (params, code)) in [
        (json!({}), 4006),
        (json!({"session_id": "no-such-session"}), 4007),
        (json!({"session_id": "../state"}), 4007),
        (json!({"session_id": 5}), 4000),
    ]
    .into_iter()
    .enumerate()
    {
        let reply = other
            .call(10 + n as u64, "session.resume", params.clone())
            .await;
        assert_eq!(reply["error"]["code"], code, "{params}: {reply}");
    }
}

/// A resume during a turn streams that turn from its subscription on; the client recovers the
/// turn's earlier events with `session.events.since`, so by `seq` it holds every event of the
/// turn the owner saw, in order, none lost.
#[tokio::test]
async fn a_resume_during_a_turn_recovers_its_earlier_events_by_seq() {
    let started = start(vec!["one ", "two"], Duration::ZERO).await;
    // The model is held, so the turn still runs when the second connection resumes.
    let held = started.gate.acquire_many(GATE_PERMITS).await.unwrap();
    let mut owner = connect(started.addr).await;
    let session = owner.create().await;
    owner.submit(2, &session, "question").await;
    let first = match owner.events.pop_front() {
        Some(frame) => frame,
        None => owner.next_json().await,
    };
    assert_eq!(first["method"], "event", "{first}");
    owner.events.push_front(first);

    let mut other = connect(started.addr).await;
    let resumed = other
        .call(1, "session.resume", json!({"session_id": session}))
        .await;
    assert_eq!(resumed["result"]["running"], true, "{resumed}");
    let replay = other
        .call(
            2,
            "session.events.since",
            json!({"session_id": session, "last_seen": 0}),
        )
        .await;
    assert_eq!(replay["result"]["truncated"], false, "{replay}");
    drop(held);
    let streamed = other.turn_events(&session).await;
    let owned = owner.turn_events(&session).await;
    assert!(
        streamed[0].2 > owned[0].2,
        "the resume came after the turn's first event: {streamed:?}"
    );

    let mut by_seq = std::collections::BTreeMap::new();
    for event in replay["result"]["events"].as_array().unwrap() {
        let seq = event["seq"].as_u64().unwrap();
        let kind = event["type"].as_str().unwrap().to_string();
        by_seq.insert(seq, (kind, event["payload"].clone(), seq));
    }
    for event in streamed {
        by_seq.insert(event.2, event);
    }
    let recovered: Vec<_> = by_seq.into_values().collect();
    assert_eq!(recovered, owned);
}

/// A session stages at most 16 images: the 17th is refused, and its file is not kept.
#[tokio::test]
async fn a_seventeenth_staged_image_is_refused() {
    let started = start(vec!["ok"], Duration::ZERO).await;
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    for n in 0..16u64 {
        let params = json!({"session_id": session, "content_base64": b64(&png(&format!("{n}")))});
        let reply = client.call(2 + n, "image.attach_bytes", params).await;
        assert_eq!(reply["result"]["count"], n + 1, "{reply}");
    }
    let params = json!({"session_id": session, "content_base64": b64(&png("over"))});
    let reply = client.call(20, "image.attach_bytes", params).await;
    assert_eq!(reply["error"]["code"], 4018, "{reply}");
    assert_eq!(staged_images(started.home.path()).len(), 16);
}

/// When saving a completed turn fails, message.complete carries a warning and GET messages is 500.
#[tokio::test]
async fn an_unwritable_session_store_warns_on_complete_and_returns_500_on_history() {
    let started = start(vec!["saved-later"], Duration::ZERO).await;
    let held = started.gate.acquire_many(GATE_PERMITS).await.unwrap();
    let mut client = connect(started.addr).await;
    let session = client.create().await;
    let reply = client
        .call(
            2,
            "prompt.submit",
            json!({"session_id": session, "text": "hi"}),
        )
        .await;
    assert_eq!(reply["result"]["status"], "streaming", "{reply}");
    tokio::time::timeout(Duration::from_secs(30), async {
        while started.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("model request arrived");
    let db = started.home.path().join("sessions.db");
    let _ = std::fs::remove_file(&db);
    std::fs::create_dir(&db).unwrap();
    drop(held);
    let events = client.turn_events(&session).await;
    let complete = events
        .iter()
        .find(|(kind, _, _)| kind == "message.complete")
        .expect("message.complete event");
    assert_eq!(complete.1["status"], "complete");
    assert!(complete.1["warning"].is_string(), "{}", complete.1);

    let history = reqwest::Client::new()
        .get(format!(
            "http://{}/api/sessions/{session}/messages",
            started.addr
        ))
        .header("X-Hermes-Session-Token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(history.status(), 500);
}
