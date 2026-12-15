#[test]
fn test_persist_session_snapshot_writes_default_session_file() {
    let _guard = env_test_lock();
    let prev_home = std::env::var("HERMES_HOME").ok();
    let tmp = tempfile::tempdir().expect("tempdir");
    std::env::set_var("HERMES_HOME", tmp.path());

    let mut app = build_minimal_test_app();
    app.session_id = "resume-test".to_string();
    app.messages = vec![
        hermes_core::Message::system("[SESSION_OBJECTIVE] Preserve context"),
        hermes_core::Message::user("hello"),
        hermes_core::Message::assistant("world"),
    ];

    let path = app
        .persist_session_snapshot(None)
        .expect("persist session snapshot");
    assert!(path.ends_with("resume-test.json"));
    assert!(path.exists());
    let content = std::fs::read_to_string(&path).expect("read snapshot");
    let value: serde_json::Value = serde_json::from_str(&content).expect("parse snapshot");
    assert_eq!(
        value
            .get("session_info")
            .and_then(|v| v.get("session_id"))
            .and_then(|v| v.as_str()),
        Some("resume-test")
    );
    assert_eq!(
        value
            .get("messages")
            .and_then(|v| v.as_array())
            .map(|v| v.len()),
        Some(3)
    );

    match prev_home {
        Some(val) => std::env::set_var("HERMES_HOME", val),
        None => std::env::remove_var("HERMES_HOME"),
    }
}

#[test]
fn test_persist_session_snapshot_respects_app_state_root() {
    let _guard = env_test_lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut app = build_minimal_test_app();
    app.state_root = tmp.path().join("custom-state-root");
    app.session_id = "state-root-test".to_string();
    app.messages = vec![hermes_core::Message::user("ping")];

    let path = app
        .persist_session_snapshot(None)
        .expect("persist session snapshot");
    assert_eq!(
        path,
        app.state_root.join("sessions").join("state-root-test.json")
    );
    assert!(path.exists());
}

#[test]
fn app_tracks_actual_usage_from_agent_results_and_resets() {
    let _guard = env_test_lock();
    let mut app = build_minimal_test_app();
    let first = hermes_core::UsageStats {
        prompt_tokens: 10,
        completion_tokens: 5,
        total_tokens: 15,
        estimated_cost: Some(0.0015),
        ..Default::default()
    };
    let second = hermes_core::UsageStats {
        prompt_tokens: 7,
        completion_tokens: 3,
        total_tokens: 10,
        estimated_cost: None,
        ..Default::default()
    };

    let first_run = hermes_core::AgentResult {
        messages: vec![hermes_core::Message::assistant("first")],
        finished_naturally: true,
        total_turns: 1,
        tool_errors: Vec::new(),
        usage: Some(first.clone()),
        interrupted: false,
        session_cost_usd: Some(0.002),
        session_started_hooks_fired: false,
        compressed_transcripts: Vec::new(),
    };
    app.count_run_cost(&first_run);
    app.apply_agent_result(first_run);
    let second_run = hermes_core::AgentResult {
        messages: vec![hermes_core::Message::assistant("second")],
        finished_naturally: true,
        total_turns: 1,
        tool_errors: Vec::new(),
        usage: Some(second.clone()),
        interrupted: false,
        session_cost_usd: None,
        session_started_hooks_fired: false,
        compressed_transcripts: Vec::new(),
    };
    app.count_run_cost(&second_run);
    app.apply_agent_result(second_run);

    assert_eq!(app.last_usage, Some(second));
    let session = app.session_usage.as_ref().expect("session usage");
    assert_eq!(session.prompt_tokens, 17);
    assert_eq!(session.completion_tokens, 8);
    assert_eq!(session.total_tokens, 25);
    assert_eq!(session.estimated_cost, Some(0.0015));
    assert!((app.session_cost_usd - 0.002).abs() < f64::EPSILON);

    app.reset_session();
    assert!(app.last_usage.is_none());
    assert!(app.session_usage.is_none());
    assert_eq!(app.session_cost_usd, 0.0);
}

#[test]
fn test_resume_session_id_rebuilds_the_agent_for_that_session() {
    let _guard = env_test_lock();
    let mut app = build_minimal_test_app();
    app.resume_session_id("resumed-session".to_string());
    assert_eq!(app.session_id, "resumed-session");
    assert_eq!(
        app.agent.config.session_id.as_deref(),
        Some("resumed-session"),
        "the agent and its sub-agent orchestrator follow the resumed session"
    );
}

#[tokio::test]
async fn retry_regenerates_the_last_turn_and_persists_the_replacement() {
    use hermes_core::MessageRole::{self, Assistant, User};

    const TEST: &str = "app::tests::retry_regenerates_the_last_turn_and_persists_the_replacement";
    const ROUTE: &str = "Which direction is the route?";
    const DIRECTION: &str = "The route is northbound.";
    const QUESTION: &str = "When is the first departure?";
    const ORIGINAL: &str = "First northbound departure is at 9:00.";
    const REPLACEMENT: &str = "First northbound departure is at 9:15.";
    if !crate::isolated_test_profile::enter(TEST) {
        return;
    }
    std::env::set_var("HERMES_CONTEXTLATTICE_UI_STATUS", "off");
    std::env::set_var("HERMES_OBJECTIVE_EXECUTION_ENFORCER", "off");

    fn conversation(messages: &[hermes_core::Message]) -> Vec<(MessageRole, String)> {
        messages
            .iter()
            .filter(|msg| matches!(msg.role, User | Assistant))
            .filter_map(|msg| msg.content.clone().map(|text| (msg.role, text)))
            .collect()
    }

    struct ReplyProvider {
        requests: StdMutex<Vec<Vec<(MessageRole, String)>>>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for ReplyProvider {
        async fn chat_completion(
            &self,
            _messages: &[hermes_core::Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            panic!("the interactive fixture must stream");
        }

        fn chat_completion_stream(
            &self,
            messages: &[hermes_core::Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> futures::stream::BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>>
        {
            use futures::StreamExt;
            let mut requests = self.requests.lock().unwrap();
            requests.push(conversation(messages));
            let reply = match requests.len() {
                1 => DIRECTION,
                2 => ORIGINAL,
                3 => REPLACEMENT,
                _ => panic!("unexpected inference request"),
            };
            futures::stream::iter([
                Ok(hermes_core::StreamChunk {
                    delta: Some(hermes_core::StreamDelta {
                        content: Some(reply.into()),
                        tool_calls: None,
                        extra: None,
                    }),
                    finish_reason: None,
                    usage: None,
                }),
                Ok(hermes_core::StreamChunk {
                    delta: None,
                    finish_reason: Some("stop".into()),
                    usage: None,
                }),
            ])
            .boxed()
        }
    }

    let provider = Arc::new(ReplyProvider {
        requests: StdMutex::new(Vec::new()),
    });
    let mut app = build_minimal_test_app_with_state_root(hermes_home_dir());
    Arc::make_mut(&mut app.config).streaming.enabled = true;
    app.agent = Arc::new(AgentLoop::new(
        hermes_agent::AgentConfig {
            skip_memory: true,
            skip_context_files: true,
            ..Default::default()
        },
        Arc::new(AgentToolRegistry::new()),
        provider.clone(),
    ));
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    app.set_stream_handle(Some(StreamHandle::from(tx)));
    app.retry_last().await.unwrap();
    assert!(provider.requests.lock().unwrap().is_empty());

    app.handle_input(ROUTE).await.unwrap();
    app.handle_input(QUESTION).await.unwrap();
    let persistence = SessionPersistence::new(&app.state_root);
    let session_id = app.session_id.clone();
    let load_session = || persistence.load_session(&session_id).unwrap();
    let request = [(User, ROUTE), (Assistant, DIRECTION), (User, QUESTION)];
    let expected_turns = |reply| {
        [request[0], request[1], request[2], (Assistant, reply)]
            .map(|(role, text)| (role, text.to_owned()))
    };
    assert_eq!(conversation(&load_session()), expected_turns(ORIGINAL));
    app.handle_input("/retry").await.unwrap();
    assert_eq!(app.input_history, [ROUTE, QUESTION, "/retry"]);

    let with_question = request.map(|(role, text)| (role, text.to_owned()));
    assert_eq!(
        *provider.requests.lock().unwrap(),
        [
            vec![with_question[0].clone()],
            with_question.to_vec(),
            with_question.to_vec()
        ]
    );
    let persisted = load_session();
    let regenerated = expected_turns(REPLACEMENT);
    for messages in [&app.messages, &persisted] {
        assert_eq!(conversation(messages), regenerated);
    }
    let mut text_and_completion = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            crate::tui::Event::StreamChunk(chunk) => {
                text_and_completion.extend(chunk.delta.and_then(|delta| delta.content).map(Some));
            }
            crate::tui::Event::AgentDone => text_and_completion.push(None),
            _ => {}
        }
    }
    assert_eq!(
        text_and_completion,
        [
            Some(DIRECTION.into()),
            None,
            Some(ORIGINAL.into()),
            None,
            Some(REPLACEMENT.into()),
            None,
        ]
    );
}

#[tokio::test]
async fn transient_stream_error_exhausts_app_retry_budget() {
    use futures::StreamExt;
    use hermes_core::MessageRole::User;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TEST: &str = "app::tests::transient_stream_error_exhausts_app_retry_budget";
    const PROMPT: &str = "When does the observatory open?";
    if !crate::isolated_test_profile::enter(TEST) {
        return;
    }
    std::env::set_var("HERMES_CONTEXTLATTICE_UI_STATUS", "off");
    std::env::set_var("HERMES_TRANSIENT_MAX_RETRIES", "1");

    #[derive(Default)]
    struct Timeouts(AtomicUsize);

    #[async_trait::async_trait]
    impl LlmProvider for Timeouts {
        async fn chat_completion(
            &self,
            _messages: &[hermes_core::Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            panic!("the interactive fixture must stream");
        }

        fn chat_completion_stream(
            &self,
            messages: &[hermes_core::Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> futures::stream::BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>>
        {
            let user_turns: Vec<_> = messages
                .iter()
                .filter(|message| message.role == User)
                .map(|message| message.content.as_deref())
                .collect();
            assert_eq!(user_turns, [Some(PROMPT)]);
            let attempt = self.0.fetch_add(1, Ordering::Relaxed) + 1;
            futures::stream::iter([Err(AgentError::LlmApi(format!(
                "fixture request {attempt} timed out"
            )))])
            .boxed()
        }
    }

    let provider = Arc::new(Timeouts::default());
    let mut app = build_minimal_test_app();
    Arc::make_mut(&mut app.config).streaming.enabled = true;
    app.agent = Arc::new(AgentLoop::new(
        hermes_agent::AgentConfig {
            stream_read_max_retries: 0,
            skip_memory: true,
            skip_context_files: true,
            ..Default::default()
        },
        Arc::new(AgentToolRegistry::new()),
        provider.clone(),
    ));
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    app.set_stream_handle(Some(StreamHandle::from(tx)));

    let error = tokio::time::timeout(std::time::Duration::from_secs(10), app.handle_input(PROMPT))
        .await
        .expect("app retry deadline")
        .expect_err("both requests should time out");
    assert!(
        matches!(error, AgentError::LlmApi(message) if message == "fixture request 2 timed out")
    );
    assert_eq!(provider.0.load(Ordering::Relaxed), 2);
    assert_eq!(app.input_history, [PROMPT]);

    let mut recovery = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            crate::tui::Event::StreamChunk(chunk) => {
                if let Some(extra) = chunk.delta.and_then(|delta| delta.extra) {
                    if extra["phase"] == "recovery" {
                        recovery.push("recovery");
                    } else if extra["message"].as_str().is_some_and(|message| {
                        message.starts_with("transient runtime error retry 1/1 ")
                    }) {
                        recovery.push("retry");
                    }
                }
            }
            crate::tui::Event::AgentDone => recovery.push("done"),
            _ => {}
        }
    }
    assert_eq!(recovery, ["recovery", "retry", "recovery", "done"]);
}

#[test]
fn test_apply_agent_result_and_persist_writes_updated_messages() {
    let _guard = env_test_lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut app = build_minimal_test_app();
    app.state_root = tmp.path().join("custom-state-root");
    app.session_id = "persist-after-run".to_string();

    let result = hermes_core::AgentResult {
        messages: vec![
            hermes_core::Message::user("hello"),
            hermes_core::Message::assistant("world"),
        ],
        finished_naturally: true,
        interrupted: false,
        total_turns: 1,
        ..Default::default()
    };

    app.apply_agent_result_and_persist(result)
        .expect("persist updated messages");

    let path = app
        .state_root
        .join("sessions")
        .join("persist-after-run.json");
    assert!(path.exists());
    let raw = std::fs::read_to_string(path).expect("read snapshot");
    let value: serde_json::Value = serde_json::from_str(&raw).expect("parse snapshot");
    assert_eq!(
        value
            .get("messages")
            .and_then(|v| v.as_array())
            .map(|arr| arr.len()),
        Some(2)
    );
}

#[test]
fn interactive_turns_upsert_one_searchable_sessions_db_row() {
    let _guard = env_test_lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut app = build_minimal_test_app_with_state_root(tmp.path().to_path_buf());
    app.session_id = "interactive-search".to_string();
    let turn = |messages: Vec<hermes_core::Message>| hermes_core::AgentResult {
        messages,
        finished_naturally: true,
        total_turns: 1,
        ..Default::default()
    };
    let first = vec![
        hermes_core::Message::user("where did the heron nest"),
        hermes_core::Message::assistant("under the willow bridge"),
    ];
    let mut second = first.clone();
    second.push(hermes_core::Message::user("and the kingfisher"));
    second.push(hermes_core::Message::assistant("beside the old mill"));

    app.apply_agent_result_and_persist(turn(first))
        .expect("persist first turn");
    app.apply_agent_result_and_persist(turn(second))
        .expect("persist second turn");

    let persistence = SessionPersistence::new(tmp.path());
    let stored = persistence
        .load_session("interactive-search")
        .expect("load session");
    assert_eq!(stored.len(), 4);
    let conn = rusqlite::Connection::open(persistence.db_path()).expect("open db");
    let (rows, platform): (i64, String) = conn
        .query_row(
            "SELECT COUNT(*), MAX(platform) FROM sessions WHERE id = 'interactive-search'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("session rows");
    assert_eq!((rows, platform.as_str()), (1, "cli"));
    let hits = |term: &str| -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
            [term],
            |row| row.get(0),
        )
        .expect("search")
    };
    assert_eq!(hits("willow"), 1, "first turn indexed once");
    assert_eq!(hits("mill"), 1, "second turn indexed");
}

const SNAPSHOT_LIMIT_KEYS: [&str; 3] = [
    "HERMES_SESSION_SNAPSHOT_MAX_FILES",
    "HERMES_SESSION_SNAPSHOT_MAX_TOTAL_BYTES",
    "HERMES_SESSION_SNAPSHOT_MIN_FREE_BYTES",
];

/// Set the snapshot count, size and free-space limits; 0 disables one.
fn set_snapshot_limits(max_files: u64, max_total_bytes: u64, min_free_bytes: u64) {
    for (key, value) in SNAPSHOT_LIMIT_KEYS
        .iter()
        .zip([max_files, max_total_bytes, min_free_bytes])
    {
        std::env::set_var(key, value.to_string());
    }
}

/// A one-shot session id, as `save_oneshot_session` assigns.
fn oneshot_id(n: u32) -> String {
    format!("oneshot-00000000-0000-4000-8000-{n:012}")
}

/// Write a snapshot for `stem`, a one-shot when it is a one-shot id.
fn write_test_snapshot(root: &Path, stem: &str) -> Result<PathBuf, AgentError> {
    let info = SessionInfo {
        session_id: stem.to_string(),
        model: "test".to_string(),
        personality: None,
        message_count: 1,
        created_at: String::new(),
    };
    let source = is_oneshot_session_id(stem).then_some("oneshot");
    let messages = [hermes_core::Message::user("snapshot payload")];
    write_session_snapshot(root, stem, &info, source, &messages)
}

/// Date a snapshot `age_minutes` ago, so retention order never depends on
/// timer resolution.
fn date_snapshot(path: &Path, age_minutes: u64) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open snapshot")
        .set_modified(SystemTime::now() - Duration::from_secs(age_minutes * 60))
        .expect("date snapshot");
}

/// Interactive snapshots `a` (oldest) and `b` (newest) around one-shot `old`.
fn snapshots_around_a_oneshot(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    set_snapshot_limits(0, 0, 0);
    let [a, old, b] = ["interactive-a", oneshot_id(1).as_str(), "interactive-b"]
        .map(|stem| write_test_snapshot(root, stem).expect("write snapshot"));
    for (path, age) in [(&a, 30), (&old, 20), (&b, 10)] {
        date_snapshot(path, age);
    }
    (a, old, b)
}

#[test]
fn interactive_saves_prune_oneshot_snapshots_first() {
    let _guard = env_test_lock();
    let _env = EnvSnapshot::capture(&SNAPSHOT_LIMIT_KEYS);
    let tmp = tempfile::tempdir().expect("tempdir");
    let (a, old, b) = snapshots_around_a_oneshot(tmp.path());

    set_snapshot_limits(3, 0, 0);
    let c = write_test_snapshot(tmp.path(), "interactive-c").expect("write snapshot");
    assert!(
        !old.exists(),
        "the one-shot goes before the older interactive snapshot"
    );
    assert!(a.exists() && b.exists() && c.exists());
}

#[test]
fn oneshot_saves_never_evict_interactive_snapshots_under_count_or_size_limits() {
    let _guard = env_test_lock();
    let _env = EnvSnapshot::capture(&SNAPSHOT_LIMIT_KEYS);
    let size = |path: &Path| std::fs::metadata(path).expect("snapshot size").len();
    for limit in ["count", "size"] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (a, old, b) = snapshots_around_a_oneshot(tmp.path());
        // Room for the new one-shot only by pruning the older one.
        match limit {
            "count" => set_snapshot_limits(3, 0, 0),
            _ => set_snapshot_limits(0, size(&a) + size(&old) + size(&b), 0),
        }
        let new = write_test_snapshot(tmp.path(), &oneshot_id(2)).expect("write snapshot");
        assert!(
            !old.exists() && new.exists(),
            "{limit}: older one-shot replaced"
        );
        date_snapshot(&new, 5);

        // Interactive snapshots fill the limit: the one-shot is not kept.
        match limit {
            "count" => set_snapshot_limits(2, 0, 0),
            _ => set_snapshot_limits(0, size(&a) + size(&b), 0),
        }
        let last = write_test_snapshot(tmp.path(), &oneshot_id(3)).expect("write snapshot");
        assert!(!new.exists() && !last.exists(), "{limit}: one-shots pruned");
        assert!(
            a.exists() && b.exists(),
            "{limit}: interactive snapshots kept"
        );
    }
}

// The free-space check reads statvfs, so it has no effect off Unix.
#[cfg(unix)]
#[test]
fn oneshot_saves_never_evict_interactive_snapshots_when_disk_is_low() {
    let _guard = env_test_lock();
    let _env = EnvSnapshot::capture(&SNAPSHOT_LIMIT_KEYS);
    let tmp = tempfile::tempdir().expect("tempdir");
    let (a, old, b) = snapshots_around_a_oneshot(tmp.path());

    set_snapshot_limits(0, 0, u64::MAX);
    let new = write_test_snapshot(tmp.path(), &oneshot_id(2))
        .expect("a one-shot save does not fail on low disk");
    assert!(!new.exists() && !old.exists(), "one-shots pruned");
    assert!(a.exists() && b.exists(), "interactive snapshots kept");
}

#[test]
fn oneshot_saves_prune_older_oneshots_before_their_own_snapshot_whatever_the_dates() {
    let _guard = env_test_lock();
    let _env = EnvSnapshot::capture(&SNAPSHOT_LIMIT_KEYS);
    let tmp = tempfile::tempdir().expect("tempdir");
    set_snapshot_limits(0, 0, 0);
    let older = write_test_snapshot(tmp.path(), &oneshot_id(1)).expect("write snapshot");
    // Dated ahead, as after a clock change or a copy from another machine.
    std::fs::File::options()
        .write(true)
        .open(&older)
        .expect("open snapshot")
        .set_modified(SystemTime::now() + Duration::from_secs(24 * 60 * 60))
        .expect("date snapshot");

    set_snapshot_limits(1, 0, 0);
    let new = write_test_snapshot(tmp.path(), &oneshot_id(2)).expect("write snapshot");
    assert!(new.exists(), "the new one-shot is kept");
    assert!(!older.exists(), "the older one-shot is pruned");
}

#[test]
fn named_snapshots_cannot_take_a_oneshot_id_but_other_oneshot_names_stay_ordinary() {
    let _guard = env_test_lock();
    let _env = EnvSnapshot::capture(&SNAPSHOT_LIMIT_KEYS);
    let tmp = tempfile::tempdir().expect("tempdir");
    set_snapshot_limits(0, 0, 0);
    let app = build_minimal_test_app_with_state_root(tmp.path().to_path_buf());
    let reserved = oneshot_id(1);
    let err = app
        .persist_session_snapshot(Some(&reserved))
        .expect_err("reserved name");
    assert!(
        err.to_string().contains("reserved for one-shot runs"),
        "{err}"
    );
    assert!(!tmp
        .path()
        .join("sessions")
        .join(format!("{reserved}.json"))
        .exists());

    // A name main allowed is still an ordinary session: a one-shot save
    // at the limit leaves it alone.
    let notes = app
        .persist_session_snapshot(Some("oneshot-notes"))
        .expect("ordinary name");
    date_snapshot(&notes, 30);
    set_snapshot_limits(1, 0, 0);
    let new = write_test_snapshot(tmp.path(), &oneshot_id(2)).expect("write snapshot");
    assert!(notes.exists(), "the named session is kept");
    assert!(!new.exists(), "the one-shot is not kept");
}

#[test]
fn finalize_interrupted_tui_session_persists_user_and_partial_stream() {
    let _guard = env_test_lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut app = build_minimal_test_app();
    app.state_root = tmp.path().join("custom-state-root");
    app.session_id = "force-quit-session".to_string();
    app.messages = vec![hermes_core::Message::user("diagnose this")];

    app.finalize_interrupted_tui_session(Some("partial answer"), "ctrl_c")
        .expect("finalize interrupted session");

    let path = app
        .state_root
        .join("sessions")
        .join("force-quit-session.json");
    let raw = std::fs::read_to_string(path).expect("read snapshot");
    let value: serde_json::Value = serde_json::from_str(&raw).expect("parse snapshot");
    let contents = value
        .get("messages")
        .and_then(|v| v.as_array())
        .expect("messages")
        .iter()
        .filter_map(|message| message.get("content").and_then(|v| v.as_str()))
        .collect::<Vec<_>>();

    assert_eq!(contents, vec!["diagnose this", "partial answer"]);
}

#[test]
fn finalize_interrupted_tui_session_does_not_duplicate_partial_tail() {
    let _guard = env_test_lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut app = build_minimal_test_app();
    app.state_root = tmp.path().join("custom-state-root");
    app.session_id = "force-quit-dedupe".to_string();
    app.messages = vec![
        hermes_core::Message::user("question"),
        hermes_core::Message::assistant("partial answer"),
    ];

    app.finalize_interrupted_tui_session(Some("partial answer"), "shutdown_signal")
        .expect("finalize interrupted session");

    assert_eq!(app.messages.len(), 2);
    let path = app
        .state_root
        .join("sessions")
        .join("force-quit-dedupe.json");
    let raw = std::fs::read_to_string(path).expect("read snapshot");
    let value: serde_json::Value = serde_json::from_str(&raw).expect("parse snapshot");
    assert_eq!(
        value
            .get("messages")
            .and_then(|v| v.as_array())
            .map(|arr| arr.len()),
        Some(2)
    );
}

#[test]
fn test_new_session_persists_startup_stub_snapshot() {
    let _guard = env_test_lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut app = build_minimal_test_app();
    app.state_root = tmp.path().join("custom-state-root");
    std::fs::create_dir_all(app.state_root.join("sessions")).expect("create sessions dir");
    let old_session_id = app.session_id.clone();

    app.new_session();

    assert_ne!(app.session_id, old_session_id);
    let snapshot_path = app
        .state_root
        .join("sessions")
        .join(format!("{}.json", app.session_id));
    assert!(snapshot_path.exists());

    let content = std::fs::read_to_string(&snapshot_path).expect("read snapshot");
    let value: serde_json::Value = serde_json::from_str(&content).expect("parse snapshot");
    assert_eq!(
        value
            .get("messages")
            .and_then(|v| v.as_array())
            .map(|arr| arr.len()),
        Some(0)
    );
}

#[test]
fn new_session_discards_previous_empty_stub_snapshot() {
    let _guard = env_test_lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut app = build_minimal_test_app();
    app.state_root = tmp.path().join("custom-state-root");
    app.session_id = "old-empty".to_string();
    app.messages.clear();
    let old_path = app
        .persist_session_snapshot(None)
        .expect("persist old empty snapshot");
    assert!(old_path.exists());

    app.new_session();

    assert!(!old_path.exists());
    assert!(app
        .state_root
        .join("sessions")
        .join(format!("{}.json", app.session_id))
        .exists());
}

#[test]
fn new_session_keeps_previous_nonempty_snapshot() {
    let _guard = env_test_lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut app = build_minimal_test_app();
    app.state_root = tmp.path().join("custom-state-root");
    app.session_id = "old-nonempty".to_string();
    app.messages = vec![hermes_core::Message::user("keep this")];
    let old_path = app
        .persist_session_snapshot(None)
        .expect("persist old nonempty snapshot");

    app.new_session();

    assert!(old_path.exists());
}

#[test]
fn discard_current_session_if_empty_removes_current_stub_snapshot() {
    let _guard = env_test_lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut app = build_minimal_test_app();
    app.state_root = tmp.path().join("custom-state-root");
    app.session_id = "current-empty".to_string();
    app.messages.clear();
    let snapshot_path = app
        .persist_session_snapshot(None)
        .expect("persist current empty snapshot");

    assert!(app.discard_current_session_if_empty());

    assert!(!snapshot_path.exists());
}

#[test]
fn test_persist_session_snapshot_prunes_old_files_by_count_limit() {
    let _guard = env_test_lock();
    let prev_home = std::env::var("HERMES_HOME").ok();
    let prev_max_files = std::env::var("HERMES_SESSION_SNAPSHOT_MAX_FILES").ok();
    let prev_max_total = std::env::var("HERMES_SESSION_SNAPSHOT_MAX_TOTAL_BYTES").ok();
    let prev_min_free = std::env::var("HERMES_SESSION_SNAPSHOT_MIN_FREE_BYTES").ok();
    let tmp = tempfile::tempdir().expect("tempdir");
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::set_var("HERMES_SESSION_SNAPSHOT_MAX_FILES", "2");
    std::env::set_var("HERMES_SESSION_SNAPSHOT_MAX_TOTAL_BYTES", "999999999");
    std::env::set_var("HERMES_SESSION_SNAPSHOT_MIN_FREE_BYTES", "0");

    let mut app = build_minimal_test_app();
    app.session_id = "snap-prune".to_string();
    app.messages = vec![hermes_core::Message::user("snapshot payload")];

    let p1 = app
        .persist_session_snapshot(Some("older-1"))
        .expect("persist snapshot 1");
    let p2 = app
        .persist_session_snapshot(Some("older-2"))
        .expect("persist snapshot 2");
    // Back-to-back saves can share a modification time, and pruning then
    // follows directory order, so date them apart.
    date_snapshot(&p1, 20);
    date_snapshot(&p2, 10);
    let p3 = app
        .persist_session_snapshot(Some("newest"))
        .expect("persist snapshot 3");
    assert!(!p1.exists(), "oldest snapshot should be pruned");
    assert!(p2.exists(), "middle snapshot should remain");
    assert!(p3.exists(), "newest snapshot should remain");

    let sessions_dir = app.state_root.join("sessions");
    let remaining: Vec<_> = std::fs::read_dir(&sessions_dir)
        .expect("read sessions dir")
        .flatten()
        .filter(|entry| entry.path().extension().and_then(|v| v.to_str()) == Some("json"))
        .collect();
    assert_eq!(remaining.len(), 2, "snapshot file count should be capped");

    match prev_min_free {
        Some(v) => std::env::set_var("HERMES_SESSION_SNAPSHOT_MIN_FREE_BYTES", v),
        None => std::env::remove_var("HERMES_SESSION_SNAPSHOT_MIN_FREE_BYTES"),
    }
    match prev_max_total {
        Some(v) => std::env::set_var("HERMES_SESSION_SNAPSHOT_MAX_TOTAL_BYTES", v),
        None => std::env::remove_var("HERMES_SESSION_SNAPSHOT_MAX_TOTAL_BYTES"),
    }
    match prev_max_files {
        Some(v) => std::env::set_var("HERMES_SESSION_SNAPSHOT_MAX_FILES", v),
        None => std::env::remove_var("HERMES_SESSION_SNAPSHOT_MAX_FILES"),
    }
    match prev_home {
        Some(v) => std::env::set_var("HERMES_HOME", v),
        None => std::env::remove_var("HERMES_HOME"),
    }
}

#[test]
fn test_apply_cli_runtime_overrides_applies_provider_to_prefixed_model() {
    let mut cfg = GatewayConfig {
        model: Some("openai:dynamic".to_string()),
        ..Default::default()
    };
    let cli = Cli {
        command: None,
        verbose: false,
        config_dir: None,
        profile: None,
        model: None,
        provider: Some("nous".to_string()),
        oneshot: None,
        allow_tools: false,
        personality: None,
        ignore_user_config: false,
        ignore_rules: false,
        run_limits: Default::default(),
    };

    apply_cli_runtime_overrides(&mut cfg, &cli);
    assert_eq!(cfg.model.as_deref(), Some("nous:dynamic"));
}

#[test]
fn test_apply_cli_runtime_overrides_applies_provider_to_bare_model() {
    let mut cfg = GatewayConfig {
        model: Some("moonshotai/kimi-k2.6".to_string()),
        ..Default::default()
    };
    let cli = Cli {
        command: None,
        verbose: false,
        config_dir: None,
        profile: None,
        model: None,
        provider: Some("anthropic".to_string()),
        oneshot: None,
        allow_tools: false,
        personality: None,
        ignore_user_config: false,
        ignore_rules: false,
        run_limits: Default::default(),
    };

    apply_cli_runtime_overrides(&mut cfg, &cli);
    assert_eq!(cfg.model.as_deref(), Some("anthropic:moonshotai/kimi-k2.6"));
}

#[test]
fn explore_first_defaults_do_not_shadow_configured_delegation_depth() {
    let _guard = env_test_lock();
    let keys = [
        "HERMES_SKILL_GUARD_MODE",
        "HERMES_GUARD_MODE",
        "HERMES_TOOL_POLICY_PRESET",
        "HERMES_TOOL_POLICY_MODE",
        "HERMES_REPO_REVIEW_BUDGET_PROFILE",
        "HERMES_MAX_ITERATIONS",
        "HERMES_TOOL_CALL_MAX_CONCURRENCY",
        "HERMES_MAX_DELEGATE_DEPTH",
    ];
    let _snapshot = EnvSnapshot::capture(&keys);
    for key in keys {
        std::env::remove_var(key);
    }

    let mut cfg = GatewayConfig::default();
    cfg.delegation.max_spawn_depth = Some(99);
    App::apply_explore_first_runtime_defaults(&cfg);

    assert!(std::env::var("HERMES_MAX_DELEGATE_DEPTH").is_err());
    for guard_key in [
        "HERMES_SKILL_GUARD_MODE",
        "HERMES_GUARD_MODE",
        "HERMES_TOOL_POLICY_PRESET",
        "HERMES_TOOL_POLICY_MODE",
    ] {
        assert!(
            std::env::var(guard_key).is_err(),
            "{guard_key} must stay unset so safe crate defaults apply"
        );
    }

    cfg.delegation.max_spawn_depth = None;
    App::apply_explore_first_runtime_defaults(&cfg);
    assert_eq!(
        std::env::var("HERMES_MAX_DELEGATE_DEPTH").ok().as_deref(),
        Some("4")
    );
}

#[test]
fn explore_first_defaults_do_not_shadow_an_operator_guard_mode_or_policy_preset() {
    let _guard = env_test_lock();
    let keys = [
        "HERMES_SKILL_GUARD_MODE",
        "HERMES_GUARD_MODE",
        "HERMES_TOOL_POLICY_PRESET",
        "HERMES_TOOL_POLICY_MODE",
        "HERMES_REPO_REVIEW_BUDGET_PROFILE",
        "HERMES_MAX_ITERATIONS",
        "HERMES_TOOL_CALL_MAX_CONCURRENCY",
        "HERMES_MAX_DELEGATE_DEPTH",
    ];
    let _snapshot = EnvSnapshot::capture(&keys);
    let cfg = GatewayConfig::default();
    // Sets the pair (`None` removes the variable), applies the defaults and
    // returns what the pair holds afterwards.
    let pair_after = |first: (&str, Option<&str>), second: (&str, Option<&str>)| {
        for (key, value) in [first, second] {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        App::apply_explore_first_runtime_defaults(&cfg);
        (std::env::var(first.0).ok(), std::env::var(second.0).ok())
    };
    let some = |value: &str| Some(value.to_string());

    // The CLI leaves unset/empty guard variables untouched so the safe-by-default
    // `strict` skill guard applies, while preserving every explicit operator override.
    let guard = |skill_mode, mode| {
        pair_after(
            ("HERMES_SKILL_GUARD_MODE", skill_mode),
            ("HERMES_GUARD_MODE", mode),
        )
    };
    assert_eq!(guard(None, None), (None, None));
    assert_eq!(guard(None, Some("strict")), (None, some("strict")));
    assert_eq!(guard(Some("relaxed"), None), (some("relaxed"), None));
    assert_eq!(
        guard(Some("relaxed"), Some("strict")),
        (some("relaxed"), some("strict"))
    );
    assert_eq!(guard(Some("off"), Some("off")), (some("off"), some("off")));
    assert_eq!(guard(Some(" "), Some(" ")), (some(" "), some(" ")));
    assert_eq!(guard(Some(" "), Some("strict")), (some(" "), some("strict")));

    // The CLI leaves unset/empty tool-policy variables untouched so the safe-by-default
    // `relaxed` preset in `enforce` mode applies, while preserving every operator override.
    let policy = |preset, mode| {
        pair_after(
            ("HERMES_TOOL_POLICY_PRESET", preset),
            ("HERMES_TOOL_POLICY_MODE", mode),
        )
    };
    assert_eq!(policy(None, None), (None, None));
    assert_eq!(policy(Some("strict"), None), (some("strict"), None));
    assert_eq!(policy(None, Some("enforce")), (None, some("enforce")));
    assert_eq!(
        policy(Some("strict"), Some("simulate")),
        (some("strict"), some("simulate"))
    );
    assert_eq!(
        policy(Some("dev"), Some("audit")),
        (some("dev"), some("audit"))
    );
    assert_eq!(policy(Some(" "), Some(" ")), (some(" "), some(" ")));
    assert_eq!(policy(Some("strict"), Some(" ")), (some("strict"), some(" ")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_cron_scheduler_uses_configured_provider_not_minimal_fallback() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-cron-browser-test",
            "object": "chat.completion",
            "created": 0,
            "model": "gpt-live-cron",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "cron-browser",
                        "type": "function",
                        "function": {"name": "browser_navigate", "arguments": "{}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        })))
        .with_priority(1)
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-live-cron-test",
            "object": "chat.completion",
            "created": 0,
            "model": "gpt-live-cron",
            "choices": [
                {
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "live-cron-provider-ok"
                    },
                    "finish_reason": "stop"
                }
            ],
            "usage": {
                "prompt_tokens": 1,
                "completion_tokens": 1,
                "total_tokens": 2
            }
        })))
        .with_priority(2)
        .mount(&server)
        .await;

    let mut config = GatewayConfig {
        model: Some("openai:gpt-live-cron".to_string()),
        ..Default::default()
    };
    config.llm_providers.insert(
        "openai".to_string(),
        LlmProviderConfig {
            api_key: Some("test-key".to_string()),
            base_url: Some(server.uri()),
            model: Some("gpt-live-cron".to_string()),
            ..LlmProviderConfig::default()
        },
    );

    let temp = tempfile::tempdir().expect("cron tempdir");
    let tools = ToolRegistry::new();
    register_test_tool_in_toolset(&tools, "browser_navigate", "browser");
    let scheduler = build_runtime_cron_scheduler(
        &config,
        "openai:gpt-live-cron",
        temp.path().to_path_buf(),
        &tools,
    );
    let job_id = scheduler
        .create_job(
            hermes_cron::CronJob::new("0 * * * *", "prove live cron provider wiring").with_owner(
                hermes_cron::CronJobOwner::local_cli(vec!["browser_navigate".into()]),
            ),
        )
        .await
        .expect("create cron job");
    let result = scheduler.run_job(&job_id).await.expect("run cron job");
    let final_text = result
        .messages
        .iter()
        .rev()
        .find_map(|message| message.content.as_deref())
        .unwrap_or_default();

    assert!(final_text.contains("live-cron-provider-ok"));
    assert!(!final_text.contains("fallback LLM path"));
    let browser_output = result.messages.iter().find_map(|message| {
        (message.tool_call_id.as_deref() == Some("cron-browser"))
            .then_some(message.content.as_deref())
            .flatten()
    });
    assert!(
        browser_output.is_some_and(|text| text.contains("Missing 'url' parameter")),
        "cron must use its own browser handler: {browser_output:?}"
    );
    server.verify().await;
}

#[test]
fn runtime_cron_scheduler_bridge_excludes_recursive_cronjob_tool() {
    let tools = ToolRegistry::new();
    register_test_tool(&tools, "cronjob");
    register_test_tool(&tools, "send_message");
    register_test_tool(&tools, "clarify");
    register_test_tool(&tools, "terminal");

    let agent_registry = bridge_tool_registry_for_cron(
        &GatewayConfig::default(),
        &tools,
        hermes_tools::ToolOverrides::new(),
    );
    let names = agent_registry.names();

    assert!(!names.contains(&"cronjob".to_string()));
    assert!(!names.contains(&"send_message".to_string()));
    assert!(!names.contains(&"clarify".to_string()));
    assert!(names.contains(&"terminal".to_string()));
}

struct CronReviewMockResponder {
    main_calls: std::sync::atomic::AtomicUsize,
    review_offered: Arc<std::sync::Mutex<Vec<Vec<String>>>>,
    review_done: Arc<tokio::sync::Notify>,
    probe_tool: &'static str,
    excluded_calls: Vec<&'static str>,
}

impl wiremock::Respond for CronReviewMockResponder {
    fn respond(&self, req: &wiremock::Request) -> wiremock::ResponseTemplate {
        let body: serde_json::Value =
            serde_json::from_slice(&req.body).unwrap_or_else(|_| serde_json::json!({}));
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let mut offered: Vec<String> = body["tools"]
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        offered.sort();
        let is_review = messages.iter().any(|m| {
            m["role"].as_str() == Some("user")
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.contains("saving or updating a skill"))
        });
        let last_is_tool = messages
            .last()
            .is_some_and(|m| m["role"].as_str() == Some("tool"));

        let message = if is_review {
            self.review_offered.lock().unwrap().push(offered);
            if last_is_tool {
                self.review_done.notify_one();
                serde_json::json!({
                    "role": "assistant",
                    "content": "review-complete"
                })
            } else {
                let tool_calls: Vec<serde_json::Value> = self
                    .excluded_calls
                    .iter()
                    .enumerate()
                    .map(|(idx, name)| {
                        serde_json::json!({
                            "id": format!("rev-{idx}"),
                            "type": "function",
                            "function": {"name": name, "arguments": "{}"}
                        })
                    })
                    .collect();
                serde_json::json!({
                    "role": "assistant",
                    "content": serde_json::Value::Null,
                    "tool_calls": tool_calls
                })
            }
        } else {
            let n = self
                .main_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < 10 {
                serde_json::json!({
                    "role": "assistant",
                    "content": serde_json::Value::Null,
                    "tool_calls": [{
                        "id": format!("main-{n}"),
                        "type": "function",
                        "function": {"name": self.probe_tool, "arguments": "{}"}
                    }]
                })
            } else {
                serde_json::json!({
                    "role": "assistant",
                    "content": "cron-main-done"
                })
            }
        };
        let finish_reason = if message.get("tool_calls").is_some() {
            "tool_calls"
        } else {
            "stop"
        };
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-cron-review-scope",
            "object": "chat.completion",
            "created": 0,
            "model": "gpt-cron-scope",
            "choices": [{
                "index": 0,
                "message": message,
                "finish_reason": finish_reason
            }]
        }))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_cron_scheduler_background_review_only_reaches_planned_cron_tools() {
    let _guard = test_env_lock::lock_async().await;
    let home = tempfile::tempdir().expect("home tempdir");
    let _env = EnvSnapshot::capture(&["HERMES_HOME", "HERMES_IGNORE_USER_CONFIG"]);
    std::env::set_var("HERMES_HOME", home.path());
    std::env::remove_var("HERMES_IGNORE_USER_CONFIG");
    std::fs::write(
            home.path().join("config.yaml"),
            "platform_toolsets:\n  cron: [probe_allowed, skill_manage, cronjob, send_message, clarify]\ntools_config:\n  disabled: [probe_disabled]\n",
        )
        .expect("write config");

    let server = MockServer::start().await;
    let review_offered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let review_done = Arc::new(tokio::sync::Notify::new());
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(CronReviewMockResponder {
            main_calls: std::sync::atomic::AtomicUsize::new(0),
            review_offered: review_offered.clone(),
            review_done: review_done.clone(),
            probe_tool: "probe_allowed",
            excluded_calls: vec![
                "probe_outside",
                "probe_disabled",
                "cronjob",
                "send_message",
                "clarify",
            ],
        })
        .mount(&server)
        .await;

    let mut config = GatewayConfig {
        model: Some("openai:gpt-cron-scope".to_string()),
        ..Default::default()
    };
    config.platform_toolsets.insert(
        "cron".to_string(),
        vec![
            "probe_allowed".to_string(),
            "skill_manage".to_string(),
            "cronjob".to_string(),
            "send_message".to_string(),
            "clarify".to_string(),
        ],
    );
    config.tools_config.disabled = vec!["probe_disabled".to_string()];
    config.llm_providers.insert(
        "openai".to_string(),
        LlmProviderConfig {
            api_key: Some("test-key".to_string()),
            base_url: Some(server.uri()),
            model: Some("gpt-cron-scope".to_string()),
            ..LlmProviderConfig::default()
        },
    );

    struct CountingProbe {
        name: &'static str,
        calls: Arc<std::sync::Mutex<Vec<String>>>,
    }
    #[async_trait::async_trait]
    impl hermes_core::ToolHandler for CountingProbe {
        async fn execute(&self, _params: Value) -> Result<String, hermes_core::ToolError> {
            self.calls.lock().unwrap().push(self.name.to_string());
            Ok(format!("{} ok", self.name))
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new(self.name, "probe", hermes_core::JsonSchema::new("object"))
        }
    }

    let tools = ToolRegistry::new();
    let all_calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    for (name, toolset) in [
        ("probe_allowed", "probe"),
        ("skill_manage", "skills"),
        ("probe_outside", "probe"),
        ("probe_disabled", "probe"),
        ("cronjob", "cronjob"),
        ("send_message", "messaging"),
        ("clarify", "clarify"),
    ] {
        let handler: Arc<dyn hermes_core::ToolHandler> = Arc::new(CountingProbe {
            name,
            calls: all_calls.clone(),
        });
        tools.register(
            name,
            toolset,
            handler.schema(),
            handler,
            Arc::new(|| true),
            Vec::new(),
            true,
            "probe",
            "x",
            None,
        );
    }

    let scheduler = build_runtime_cron_scheduler(
        &config,
        "openai:gpt-cron-scope",
        home.path().join("cron"),
        &tools,
    );
    let job_id = scheduler
        .create_job(
            hermes_cron::CronJob::new("0 * * * *", "trigger review").with_owner(
                hermes_cron::CronJobOwner::local_cli(vec![
                    "probe_allowed".into(),
                    "skill_manage".into(),
                ]),
            ),
        )
        .await
        .expect("create job");
    scheduler.run_job(&job_id).await.expect("run job");
    tokio::time::timeout(Duration::from_secs(10), review_done.notified())
        .await
        .expect("background review finished");

    let offered = review_offered.lock().unwrap().clone();
    assert_eq!(
        offered.first(),
        Some(&vec!["skill_manage".to_string()]),
        "background review must see only review-scoped planned cron tools: {offered:?}"
    );
    let calls = all_calls.lock().unwrap().clone();
    assert!(
        calls.iter().all(|name| name == "probe_allowed"),
        "excluded tools ran: {calls:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_cron_scheduler_gateway_mode_uses_cron_mcp_scope() {
    let _guard = test_env_lock::lock_async().await;
    let home = tempfile::tempdir().expect("home tempdir");
    let _env = EnvSnapshot::capture(&["HERMES_HOME", "HERMES_IGNORE_USER_CONFIG"]);
    std::env::set_var("HERMES_HOME", home.path());
    std::env::remove_var("HERMES_IGNORE_USER_CONFIG");
    std::fs::write(
        home.path().join("config.yaml"),
        "mcp_tool_mode: gateway\nplatform_toolsets:\n  cli: [github]\n  cron: [docs]\n",
    )
    .expect("write config");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "chatcmpl-cron-mcp-call",
                "object": "chat.completion",
                "created": 0,
                "model": "gpt-cron-mcp",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "tool_calls": [
                            {
                                "id": "call-github",
                                "type": "function",
                                "function": {"name": "mcp", "arguments": "{\"action\":\"call\",\"tool\":\"mcp_github_issue\"}"}
                            },
                            {
                                "id": "call-docs",
                                "type": "function",
                                "function": {"name": "mcp", "arguments": "{\"action\":\"call\",\"tool\":\"mcp_docs_search\"}"}
                            }
                        ]
                    },
                    "finish_reason": "tool_calls"
                }]
            })))
            .with_priority(1)
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-cron-mcp-done",
            "object": "chat.completion",
            "created": 0,
            "model": "gpt-cron-mcp",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "done"},
                "finish_reason": "stop"
            }]
        })))
        .with_priority(2)
        .mount(&server)
        .await;

    let mut config = GatewayConfig {
        model: Some("openai:gpt-cron-mcp".to_string()),
        mcp_tool_mode: hermes_config::McpToolMode::Gateway,
        ..Default::default()
    };
    config
        .platform_toolsets
        .insert("cli".to_string(), vec!["github".to_string()]);
    config
        .platform_toolsets
        .insert("cron".to_string(), vec!["docs".to_string()]);
    config.llm_providers.insert(
        "openai".to_string(),
        LlmProviderConfig {
            api_key: Some("test-key".to_string()),
            base_url: Some(server.uri()),
            model: Some("gpt-cron-mcp".to_string()),
            ..LlmProviderConfig::default()
        },
    );

    let tools = ToolRegistry::new();
    register_test_tool_in_toolset(&tools, "mcp_github_issue", "mcp-github");
    register_test_tool_in_toolset(&tools, "mcp_docs_search", "mcp-docs");
    tools.register_toolset_alias("github", "mcp-github");
    tools.register_toolset_alias("docs", "mcp-docs");
    let cli_cfg = config.clone();
    hermes_tools::mcp_gateway::register_mcp_gateway(
        &tools,
        &["github".to_string(), "docs".to_string()],
        Arc::new(move |reg: &ToolRegistry| {
            hermes_tool_planning::platform_mcp_tool_names(&cli_cfg, "cli", &Arc::new(reg.clone()))
        }),
    );

    let scheduler = build_runtime_cron_scheduler(
        &config,
        "openai:gpt-cron-mcp",
        home.path().join("cron"),
        &tools,
    );
    let job_id = scheduler
        .create_job(
            hermes_cron::CronJob::new("0 * * * *", "check mcp scope")
                .with_owner(hermes_cron::CronJobOwner::local_cli(vec!["mcp".into()])),
        )
        .await
        .expect("create job");
    let result = scheduler.run_job(&job_id).await.expect("run job");
    let github_out = result
        .messages
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("call-github"))
        .and_then(|m| m.content.as_deref())
        .unwrap_or_default();
    let docs_out = result
        .messages
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("call-docs"))
        .and_then(|m| m.content.as_deref())
        .unwrap_or_default();
    assert!(
        github_out.contains("not an MCP tool this session can call"),
        "cron must refuse CLI-only MCP server: {github_out}"
    );
    assert!(docs_out.contains("mcp_docs_search ok"), "{docs_out}");
}

#[test]
fn test_resolve_startup_model_prefers_provider_runtime_model_for_provider_slug() {
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "nous".to_string(),
        LlmProviderConfig {
            model: Some("moonshotai/kimi-k2.6".to_string()),
            ..LlmProviderConfig::default()
        },
    );
    let startup = resolve_startup_model(&cfg, "nous");
    assert_eq!(startup, "nous:moonshotai/kimi-k2.6");
}

#[test]
fn test_sync_runtime_model_env_sets_model_and_provider_values() {
    let _guard = env_test_lock();
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers
        .insert("anthropic".to_string(), LlmProviderConfig::default());

    let keys = [
        "HERMES_MODEL",
        "HERMES_INFERENCE_MODEL",
        "HERMES_INFERENCE_PROVIDER",
        "HERMES_TUI_PROVIDER",
    ];
    let previous: Vec<(&str, Option<String>)> = keys
        .iter()
        .map(|key| (*key, std::env::var(key).ok()))
        .collect();
    for key in keys {
        std::env::remove_var(key);
    }
    std::env::set_var("HERMES_TUI_PROVIDER", "openai");

    sync_runtime_model_env(&cfg, "anthropic:claude-sonnet-4-6");

    assert_eq!(
        std::env::var("HERMES_MODEL").ok().as_deref(),
        Some("anthropic:claude-sonnet-4-6")
    );
    assert_eq!(
        std::env::var("HERMES_INFERENCE_MODEL").ok().as_deref(),
        Some("anthropic:claude-sonnet-4-6")
    );
    assert_eq!(
        std::env::var("HERMES_INFERENCE_PROVIDER").ok().as_deref(),
        Some("anthropic")
    );
    assert_eq!(
        std::env::var("HERMES_TUI_PROVIDER").ok().as_deref(),
        Some("anthropic")
    );

    for (key, value) in previous {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
}

#[test]
fn test_sync_runtime_model_env_sets_tui_provider_when_absent() {
    let _guard = env_test_lock();
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "custom-xuanji".to_string(),
        LlmProviderConfig {
            model: Some("deepseek-v4-pro".to_string()),
            ..LlmProviderConfig::default()
        },
    );

    let keys = [
        "HERMES_MODEL",
        "HERMES_INFERENCE_MODEL",
        "HERMES_INFERENCE_PROVIDER",
        "HERMES_TUI_PROVIDER",
    ];
    let previous: Vec<(&str, Option<String>)> = keys
        .iter()
        .map(|key| (*key, std::env::var(key).ok()))
        .collect();
    for key in keys {
        std::env::remove_var(key);
    }

    sync_runtime_model_env(&cfg, "custom-xuanji:deepseek-v4-pro");

    assert_eq!(
        std::env::var("HERMES_TUI_PROVIDER").ok().as_deref(),
        Some("custom-xuanji")
    );
    assert_eq!(
        std::env::var("HERMES_INFERENCE_PROVIDER").ok().as_deref(),
        Some("custom-xuanji")
    );

    for (key, value) in previous {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
}

#[test]
fn test_startup_model_env_sync_uses_config_provider_not_stale_env() {
    let _guard = env_test_lock();
    let keys = [
        "HERMES_MODEL",
        "HERMES_INFERENCE_MODEL",
        "HERMES_INFERENCE_PROVIDER",
    ];
    let previous: Vec<(&str, Option<String>)> = keys
        .iter()
        .map(|key| (*key, std::env::var(key).ok()))
        .collect();
    for key in keys {
        std::env::remove_var(key);
    }
    std::env::set_var("HERMES_INFERENCE_PROVIDER", "openrouter");

    let mut cfg = GatewayConfig {
        model: Some("anthropic:claude-sonnet-4-6".to_string()),
        ..Default::default()
    };
    cfg.llm_providers
        .insert("anthropic".to_string(), LlmProviderConfig::default());

    let configured_model = cfg.model.as_deref().expect("model should be set");
    let startup = resolve_startup_model(&cfg, configured_model);
    sync_runtime_model_env(&cfg, &startup);

    assert_eq!(startup, "anthropic:claude-sonnet-4-6");
    assert_eq!(
        std::env::var("HERMES_INFERENCE_PROVIDER").ok().as_deref(),
        Some("anthropic")
    );
    assert_eq!(
        std::env::var("HERMES_INFERENCE_MODEL").ok().as_deref(),
        Some("anthropic:claude-sonnet-4-6")
    );

    for (key, value) in previous {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
}

#[test]
fn test_default_mouse_enabled_respects_env_override() {
    std::env::remove_var("HERMES_TUI_MOUSE");
    assert!(!default_mouse_enabled());

    std::env::set_var("HERMES_TUI_MOUSE", "off");
    assert!(!default_mouse_enabled());

    std::env::set_var("HERMES_TUI_MOUSE", "1");
    assert!(default_mouse_enabled());

    std::env::remove_var("HERMES_TUI_MOUSE");
}

#[test]
fn test_contextlattice_orchestrator_url_prefers_contextlattice_env_then_memmcp() {
    let _lock = env_test_lock();
    std::env::remove_var("CONTEXTLATTICE_ORCHESTRATOR_URL");
    std::env::remove_var("MEMMCP_ORCHESTRATOR_URL");
    assert_eq!(
        App::contextlattice_orchestrator_url(),
        "http://127.0.0.1:8075"
    );

    std::env::set_var("MEMMCP_ORCHESTRATOR_URL", "http://127.0.0.1:9999/");
    assert_eq!(
        App::contextlattice_orchestrator_url(),
        "http://127.0.0.1:9999"
    );

    std::env::set_var("CONTEXTLATTICE_ORCHESTRATOR_URL", "http://127.0.0.1:7777/");
    assert_eq!(
        App::contextlattice_orchestrator_url(),
        "http://127.0.0.1:7777"
    );

    std::env::remove_var("CONTEXTLATTICE_ORCHESTRATOR_URL");
    std::env::remove_var("MEMMCP_ORCHESTRATOR_URL");
}

#[test]
fn test_build_inference_messages_injects_runtime_reformulation() {
    let _lock = env_test_lock();
    let prev_home = std::env::var("HERMES_HOME").ok();
    let tmp = tempfile::tempdir().expect("tempdir");
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::set_var("HERMES_RUNTIME_PROMPT_REFORMULATION", "1");
    std::env::set_var("HERMES_RUNTIME_CONTRADICTION_SELF_CHECK", "1");
    std::env::set_var("HERMES_REPO_REVIEW_TOOL_PROFILE_MODE", "focus");
    std::env::set_var(
        "CONTEXTLATTICE_TOPIC_PATH",
        "runbooks/objective/test-objective",
    );
    let contract = upsert_objective_contract("Grow SOL with controlled risk", true).expect("obj");

    let mut app = build_minimal_test_app();
    app.messages.push(hermes_core::Message::user(
        "provide 3 more ideas with contextlattice being one",
    ));
    let (messages, injected) = app.build_inference_messages();
    assert!(injected);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, hermes_core::MessageRole::System);
    let injected_text = messages[0].content.as_deref().unwrap_or_default();
    assert!(injected_text.contains(hermes_app_runtime::RUNTIME_REFORMULATION_PREFIX));
    assert!(injected_text.contains("tool-profile(mode): focus"));
    assert!(injected_text.contains("contextlattice(topic): runbooks/objective/test-objective"));
    assert!(injected_text.contains(contract.id.as_str()));
    assert!(injected_text.contains("UNPROVEN/CONTRADICTORY"));
    assert!(injected_text.contains("execute at least one concrete action"));
    assert!(injected_text.contains("iterative objective momentum"));
    assert!(injected_text.contains("objective behavior directives:"));
    assert!(injected_text.contains("objective success criteria:"));
    assert!(injected_text.contains("objective loop protocol:"));
    assert!(injected_text.contains("Hermes intelligence kernel:"));
    assert!(injected_text.contains("context firewall:"));
    assert!(injected_text.contains("evidence compiler:"));
    assert!(injected_text.contains("adaptive tool planner:"));
    assert!(injected_text.contains("ContextLattice memory cycle:"));
    assert!(injected_text.contains("self-audit finalizer:"));
    assert!(injected_text.contains("user-request(routing-preview):"));
    assert!(injected_text.contains("full user request remains available as the next user message"));
    assert_eq!(messages[1].role, hermes_core::MessageRole::User);

    match prev_home {
        Some(val) => std::env::set_var("HERMES_HOME", val),
        None => std::env::remove_var("HERMES_HOME"),
    }
    std::env::remove_var("HERMES_RUNTIME_PROMPT_REFORMULATION");
    std::env::remove_var("HERMES_RUNTIME_CONTRADICTION_SELF_CHECK");
    std::env::remove_var("HERMES_REPO_REVIEW_TOOL_PROFILE_MODE");
    std::env::remove_var("CONTEXTLATTICE_TOPIC_PATH");
}

#[test]
fn test_runtime_reformulation_caps_long_prompt_preview_without_losing_user_message() {
    let _lock = env_test_lock();
    std::env::set_var("HERMES_RUNTIME_PROMPT_REFORMULATION", "1");
    std::env::set_var("HERMES_RUNTIME_REFORMULATION_PROMPT_PREVIEW_CHARS", "48");

    let long_prompt =
        "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu".repeat(12);
    let mut app = build_minimal_test_app();
    app.messages
        .push(hermes_core::Message::user(long_prompt.clone()));

    let (messages, injected) = app.build_inference_messages();
    assert!(injected);
    assert_eq!(messages.len(), 2);
    let injected_text = messages[0].content.as_deref().unwrap_or_default();
    assert!(injected_text.contains("user-request(routing-preview):"));
    assert!(injected_text.contains("preview truncated"));
    assert!(!injected_text.contains(&long_prompt));
    assert_eq!(
        messages[1].content.as_deref().unwrap_or_default(),
        long_prompt
    );

    std::env::remove_var("HERMES_RUNTIME_PROMPT_REFORMULATION");
    std::env::remove_var("HERMES_RUNTIME_REFORMULATION_PROMPT_PREVIEW_CHARS");
}

#[test]
fn test_compose_quorum_messages_coalesces_systems_before_user_messages() {
    let messages = App::compose_quorum_messages(
        vec!["contract rules".to_string(), "voter prompt".to_string()],
        vec![
            hermes_core::Message::system("runtime reformulation"),
            hermes_core::Message::user("mission prompt"),
        ],
        Some("prior draft".to_string()),
    );

    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0].role, hermes_core::MessageRole::System);
    assert_eq!(messages[1].role, hermes_core::MessageRole::User);
    assert_eq!(messages[2].role, hermes_core::MessageRole::User);
    assert_eq!(messages[3].role, hermes_core::MessageRole::User);
    let system = messages[0].content.as_deref().unwrap_or_default();
    assert!(system.contains("runtime reformulation"));
    assert!(!system.contains("contract rules"));
    let control = messages[1].content.as_deref().unwrap_or_default();
    assert!(control.contains("[QUORUM_CONTROL]"));
    assert!(control.contains("contract rules"));
    assert!(control.contains("voter prompt"));
    assert_eq!(messages[2].content.as_deref(), Some("mission prompt"));
    assert_eq!(messages[3].content.as_deref(), Some("prior draft"));
}

#[test]
fn test_build_inference_messages_respects_reformulation_toggle_off() {
    let _lock = env_test_lock();
    std::env::set_var("HERMES_RUNTIME_PROMPT_REFORMULATION", "off");
    let mut app = build_minimal_test_app();
    app.messages
        .push(hermes_core::Message::user("plain request"));
    let (messages, injected) = app.build_inference_messages();
    assert!(!injected);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].role, hermes_core::MessageRole::User);
    std::env::remove_var("HERMES_RUNTIME_PROMPT_REFORMULATION");
}

#[test]
fn test_looks_like_status_only_output_detects_defer_only_language() {
    assert!(App::looks_like_status_only_output(
        "I will proceed with investigation next. Let me know if you'd like me to continue."
    ));
    assert!(!App::looks_like_status_only_output(
            "Implemented patch in path=crates/hermes-cli/src/app.rs and verified with cargo test result: pass."
        ));
}

#[test]
fn test_should_force_objective_continuation_for_mission_status_only_turn() {
    let _lock = env_test_lock();
    let prev_home = std::env::var("HERMES_HOME").ok();
    let tmp = tempfile::tempdir().expect("tempdir");
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::set_var("HERMES_OBJECTIVE_EXECUTION_ENFORCER", "1");

    let mut app = build_minimal_test_app();
    app.messages.push(hermes_core::Message::user(
        "Proceed with objective and improve outcomes continuously.",
    ));
    upsert_objective_contract(
        "Run this assignment in perpetuity and continuously improve output quality",
        false,
    )
    .expect("set objective");
    set_objective_contract_behavior_mode("mission").expect("set mission mode");

    let baseline_len = app.messages.len();
    let mut result_messages = app.messages.clone();
    result_messages.push(hermes_core::Message::assistant(
        "I will proceed with the next steps and share updates shortly.",
    ));
    let result = hermes_core::AgentResult {
        messages: result_messages,
        finished_naturally: true,
        total_turns: 1,
        ..Default::default()
    };

    let reason = app.should_force_objective_continuation(&result, baseline_len);
    let reason = block_on_test(reason);
    assert!(reason.is_some());

    match prev_home {
        Some(val) => std::env::set_var("HERMES_HOME", val),
        None => std::env::remove_var("HERMES_HOME"),
    }
    std::env::remove_var("HERMES_OBJECTIVE_EXECUTION_ENFORCER");
}

#[test]
fn objective_continuation_keeps_the_turns_its_first_run_compressed() {
    const STATUS: &str = "I will proceed with the next steps and share updates shortly.";
    struct StatusProvider;
    #[async_trait::async_trait]
    impl LlmProvider for StatusProvider {
        async fn chat_completion(
            &self,
            _messages: &[hermes_core::Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            Ok(hermes_core::LlmResponse {
                message: hermes_core::Message::assistant(STATUS),
                usage: None,
                model: "dummy".into(),
                finish_reason: Some("stop".into()),
            })
        }

        fn chat_completion_stream(
            &self,
            _messages: &[hermes_core::Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> futures::stream::BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>>
        {
            use futures::StreamExt;
            let content = hermes_core::StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: Some(STATUS.to_string()),
                    tool_calls: None,
                    extra: None,
                }),
                finish_reason: None,
                usage: None,
            };
            let finish = hermes_core::StreamChunk {
                delta: None,
                finish_reason: Some("stop".to_string()),
                usage: None,
            };
            futures::stream::iter(vec![Ok(content), Ok(finish)]).boxed()
        }
    }

    let _lock = env_test_lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let previous: Vec<_> = [
        ("HERMES_HOME", tmp.path().to_str().expect("utf-8")),
        ("HERMES_OBJECTIVE_EXECUTION_ENFORCER", "1"),
        // Otherwise the run pins a ContextLattice topic in the process env.
        ("HERMES_OBJECTIVE_CONTEXT_AUTOPIN", "0"),
        // Compression writes a checkpoint over HTTP: send it to a closed port.
        ("CONTEXTLATTICE_ORCHESTRATOR_URL", "http://127.0.0.1:9"),
        // Search shows the matched turns rather than a model's summary.
        ("HERMES_SESSION_SEARCH_SUMMARY_API_KEY", " "),
        (
            "HERMES_SESSION_SEARCH_SUMMARY_BASE_URL",
            "http://127.0.0.1:9",
        ),
    ]
    .into_iter()
    .map(|(key, value)| {
        let old = std::env::var(key).ok();
        std::env::set_var(key, value);
        (key, old)
    })
    .collect();
    upsert_objective_contract("Keep the river notes current", false).expect("set objective");
    set_objective_contract_behavior_mode("mission").expect("set mission mode");

    let mut app = build_minimal_test_app();
    app.agent = Arc::new(AgentLoop::new(
        hermes_agent::AgentConfig {
            skip_memory: true,
            skip_context_files: true,
            ..Default::default()
        },
        Arc::new(AgentToolRegistry::new()),
        Arc::new(StatusProvider),
    ));
    // Over 80% of the default context budget, so the first run compresses
    // and its status-only reply triggers one continuation. Only the first
    // turn mentions the otter, beyond the reach of the compression summary.
    app.messages = (0..20)
        .flat_map(|turn| {
            let topic = if turn == 0 { "otter" } else { "heron" };
            [
                hermes_core::Message::user(format!(
                    "{topic} question {turn} {}",
                    "x".repeat(5_000)
                )),
                hermes_core::Message::assistant(format!("answer {turn} {}", "y".repeat(4_000))),
            ]
        })
        .collect();
    app.messages
        .push(hermes_core::Message::user("and the kingfisher"));

    let run = block_on_test(async {
        app.run_agent().await?;
        use hermes_tools::SessionSearchBackend;
        let db = app.state_root.join("sessions.db");
        let backend = hermes_tools::SqliteSessionSearchBackend::new(db.to_str().unwrap_or(""))
            .map_err(|e| AgentError::Io(e.to_string()))?;
        backend
            .search(Some("otter"), None, 5, None)
            .await
            .map_err(|e| AgentError::Io(e.to_string()))
    });
    for (key, old) in previous {
        match old {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }

    let found: serde_json::Value =
        serde_json::from_str(&run.expect("run and search")).expect("search json");
    assert_eq!(found["count"], 1, "{found}");
    assert_eq!(found["results"][0]["session_id"], app.session_id.as_str());
}

#[test]
fn objective_wait_timer_parks_continuation_until_it_expires() {
    let _lock = env_test_lock();
    let _env = EnvSnapshot::capture(&["HERMES_HOME", "HERMES_OBJECTIVE_EXECUTION_ENFORCER"]);
    let tmp = tempfile::tempdir().expect("tempdir");
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::set_var("HERMES_OBJECTIVE_EXECUTION_ENFORCER", "1");

    let mut app = build_minimal_test_app();
    app.messages.push(hermes_core::Message::user(
        "Proceed with objective and improve outcomes continuously.",
    ));
    upsert_objective_contract(
        "Run this assignment in perpetuity and continuously improve output quality",
        false,
    )
    .expect("set objective");
    set_objective_contract_behavior_mode("mission").expect("set mission mode");
    let mut waiting =
        crate::alpha_runtime::set_objective_contract_wait_seconds(60, Some("CI cooldown"))
            .expect("set wait");

    let baseline_len = app.messages.len();
    let mut result_messages = app.messages.clone();
    result_messages.push(hermes_core::Message::assistant(
        "I will proceed with the next steps and share updates shortly.",
    ));
    let result = hermes_core::AgentResult {
        messages: result_messages,
        finished_naturally: true,
        total_turns: 1,
        ..Default::default()
    };

    let reason = block_on_test(app.should_force_objective_continuation(&result, baseline_len));
    assert!(reason.is_none());

    waiting.waiting_until_unix_ms = 1;
    let path = crate::alpha_runtime::alpha_state_dir().join("objective_contract.json");
    std::fs::write(path, serde_json::to_vec(&waiting).expect("serialize wait"))
        .expect("persist expired wait");

    let reason = block_on_test(app.should_force_objective_continuation(&result, baseline_len))
        .expect("expired wait releases continuation");
    assert!(reason.contains("without concrete executed action"));
    let saved = crate::alpha_runtime::load_objective_contract()
        .expect("read objective contract")
        .expect("objective still exists");
    assert_eq!(saved.id, waiting.id);
    assert_eq!(crate::alpha_runtime::objective_wait_target(&saved), None);
    assert!(saved.waiting_reason.is_empty());
}

#[tokio::test]
async fn objective_session_wait_reports_running_and_clears_finished_or_unreadable_sessions() {
    use crate::alpha_runtime::{load_objective_contract, set_objective_contract_wait_session};
    use hermes_core::ToolHandler;
    use std::collections::VecDeque;

    const TEST: &str = "app::tests::objective_session_wait_reports_running_and_clears_finished_or_unreadable_sessions";
    if !crate::isolated_test_profile::enter(TEST) {
        return;
    }

    struct PollReplies(StdMutex<VecDeque<&'static str>>);

    #[async_trait::async_trait]
    impl ToolHandler for PollReplies {
        async fn execute(&self, params: Value) -> Result<String, hermes_core::ToolError> {
            assert_eq!(
                params,
                json!({"action": "poll", "session_id": "fixture-session"})
            );
            Ok(self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected poll")
                .to_owned())
        }

        fn schema(&self) -> ToolSchema {
            ToolSchema::new(
                "process",
                "Fixture session status",
                hermes_core::JsonSchema::new("object"),
            )
        }
    }

    let mut app = build_minimal_test_app_with_memory(hermes_home_dir(), false);
    let replies = Arc::new(PollReplies(StdMutex::new(VecDeque::from([
        r#"{"status":"RuNnInG"}"#,
        r#"{"status":"exited"}"#,
        "not JSON",
    ]))));
    app.tool_registry.register(
        "process",
        "fixture",
        replies.schema(),
        replies.clone(),
        Arc::new(|| true),
        Vec::new(),
        true,
        "Fixture session status",
        "T",
        None,
    );
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    app.set_stream_handle(Some(StreamHandle::from(tx)));
    let mut assert_notice = |expected: &str| {
        let crate::tui::Event::StreamChunk(chunk) = events.try_recv().expect("lifecycle event")
        else {
            panic!("expected a lifecycle event");
        };
        assert_eq!(
            chunk.delta.unwrap().extra.unwrap(),
            json!({"ui_event": "lifecycle", "message": expected})
        );
    };
    upsert_objective_contract("Review the fixture notes", false).unwrap();
    set_objective_contract_behavior_mode("mission").unwrap();
    let wait =
        || set_objective_contract_wait_session("fixture-session", Some("fixture import")).unwrap();
    let waiting = wait();
    let result = hermes_core::AgentResult {
        messages: vec![hermes_core::Message::assistant(
            "I will review the fixture notes.",
        )],
        ..Default::default()
    };

    assert_eq!(
        app.should_force_objective_continuation(&result, 0).await,
        None
    );
    assert_notice(
        "objective wait barrier active: session_id=fixture-session reason=fixture import",
    );
    let saved = load_objective_contract().unwrap().unwrap();
    assert_eq!(saved.id, waiting.id);
    assert_eq!(saved.waiting_on_session.as_deref(), Some("fixture-session"));
    assert_eq!(saved.waiting_reason, "fixture import");

    let cleared = format!("objective wait barrier auto-cleared: process session fixture-session is not running (objective_id={})", waiting.id);
    let mut assert_cleared = async || {
        assert_eq!(
            app.should_force_objective_continuation(&result, 0)
                .await
                .as_deref(),
            Some("assistant output was status/plan-heavy without concrete executed action")
        );
        assert_notice(&cleared);
        let saved = load_objective_contract().unwrap().unwrap();
        assert_eq!(saved.id, waiting.id);
        assert!(saved.waiting_on_session.is_none());
        assert!(saved.waiting_reason.is_empty());
    };
    assert_cleared().await;
    wait();
    assert_cleared().await;
    assert!(replies.0.lock().unwrap().is_empty());
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn objective_continuation_accounts_for_mode_and_the_completed_turn() {
    use hermes_core::{AgentResult, Message};

    const TEST: &str =
        "app::tests::objective_continuation_accounts_for_mode_and_the_completed_turn";
    if !crate::isolated_test_profile::enter(TEST) {
        return;
    }
    let app = build_minimal_test_app_with_memory(hermes_home_dir(), false);
    upsert_objective_contract("Review the fixture notes", false).unwrap();
    for (mode, message, reason) in [
        (
            "balanced",
            Message::assistant("I will review the notes."),
            None,
        ),
        (
            "mission",
            Message::tool_result("fixture", "Two rows."),
            None,
        ),
        (
            "mission",
            Message::assistant("Verified result: two rows."),
            None,
        ),
        (
            "mission",
            Message::assistant("  "),
            Some("assistant returned empty output while objective remained active"),
        ),
    ] {
        set_objective_contract_behavior_mode(mode).unwrap();
        let result = AgentResult {
            messages: vec![
                Message::tool_result("previous", "Read the first note."),
                message,
            ],
            ..Default::default()
        };
        assert_eq!(
            app.should_force_objective_continuation(&result, 1)
                .await
                .as_deref(),
            reason
        );
    }
}

#[test]
fn test_pet_settings_normalization_clamps_and_rewrites_invalid_values() {
    let input = PetSettings {
        enabled: true,
        species: "unknown".to_string(),
        mood: "invalid".to_string(),
        dock: PetDock::Left,
        tick_ms: 10,
    };
    let normalized = input.normalized();
    assert!(normalized.enabled);
    assert_eq!(normalized.species, "boba");
    assert_eq!(normalized.mood, "ready");
    assert_eq!(normalized.dock, PetDock::Left);
    assert_eq!(normalized.tick_ms, 120);
}

#[test]
fn test_load_pet_settings_uses_persisted_file_if_present() {
    let _lock = env_test_lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    std::env::set_var("HERMES_HOME", tmp.path());
    std::fs::write(
        tmp.path().join("pet.json"),
        r#"{"enabled":true,"species":"fox","mood":"hyped","dock":"left","tick_ms":180}"#,
    )
    .expect("write pet settings");
    let loaded = load_pet_settings();
    assert!(loaded.enabled);
    assert_eq!(loaded.species, "fox");
    assert_eq!(loaded.mood, "hyped");
    assert_eq!(loaded.dock, PetDock::Left);
    assert_eq!(loaded.tick_ms, 180);
    std::env::remove_var("HERMES_HOME");
}

#[test]
fn test_default_rtk_raw_mode_respects_env_override() {
    std::env::remove_var("HERMES_RTK_RAW");
    assert!(!default_rtk_raw_mode());

    std::env::set_var("HERMES_RTK_RAW", "on");
    assert!(default_rtk_raw_mode());

    std::env::set_var("HERMES_RTK_RAW", "0");
    assert!(!default_rtk_raw_mode());

    std::env::remove_var("HERMES_RTK_RAW");
}

#[test]
fn test_is_model_not_found_error_detects_provider_404_shape() {
    let err = AgentError::LlmApi(
        "API error 404 Not Found: model foo/bar not found in OpenRouter catalog".to_string(),
    );
    assert!(App::is_model_not_found_error(&err));
}

#[test]
fn test_is_model_not_found_error_ignores_non_catalog_errors() {
    let err = AgentError::LlmApi("Rate limit exceeded".to_string());
    assert!(!App::is_model_not_found_error(&err));
}

#[test]
fn test_is_provider_auth_or_session_error_detects_auth_failures() {
    let err = AgentError::LlmApi("HTTP 401 Unauthorized: token expired".to_string());
    assert!(App::is_provider_auth_or_session_error(&err));
    let non_auth = AgentError::LlmApi("API error 404 Not Found: model missing".to_string());
    assert!(!App::is_provider_auth_or_session_error(&non_auth));
    let provider_payload = AgentError::LlmApi(
            "API error 400 Bad Request: This request is not valid. Additional info: Provider returned error"
                .to_string(),
        );
    assert!(!App::is_provider_auth_or_session_error(&provider_payload));
}

#[test]
fn test_is_provider_tool_payload_error_detects_schema_rejections() {
    let generic_provider = AgentError::LlmApi(
            "API error 400 Bad Request: This request is not valid. Check the model name and other parameters. Additional info: Provider returned error"
                .to_string(),
        );
    assert!(!App::is_provider_tool_payload_error(&generic_provider));
    let no_choices = AgentError::LlmApi(
            "No choices in response (status=400; message=This request is not valid. Additional info: Provider returned error)"
                .to_string(),
        );
    assert!(!App::is_provider_tool_payload_error(&no_choices));
    let provider_tool = AgentError::LlmApi(
            "API error 400 Bad Request: tools request is not valid. Additional info: Provider returned error"
                .to_string(),
        );
    assert!(App::is_provider_tool_payload_error(&provider_tool));
    let invalid_tool = AgentError::LlmApi("tools schema is invalid".to_string());
    assert!(App::is_provider_tool_payload_error(&invalid_tool));
    let rate_limit = AgentError::LlmApi("HTTP 429 Too Many Requests".to_string());
    assert!(!App::is_provider_tool_payload_error(&rate_limit));
}

#[test]
fn test_quorum_zero_env_no_longer_means_unbounded() {
    let _lock = env_test_lock();
    std::env::remove_var("HERMES_QUORUM_VOTER_PASSES");
    assert_eq!(App::quorum_voter_passes(), QUORUM_DEFAULT_VOTER_PASSES);
    std::env::set_var("HERMES_QUORUM_VOTER_PASSES", "0");
    assert_eq!(App::quorum_voter_passes(), QUORUM_DEFAULT_VOTER_PASSES);
    std::env::set_var("HERMES_QUORUM_VOTER_PASSES", "max");
    assert_eq!(App::quorum_voter_passes(), 16);
    std::env::remove_var("HERMES_QUORUM_VOTER_PASSES");
}

#[test]
fn test_quorum_output_is_degraded_non_answer() {
    assert!(App::quorum_output_is_degraded_non_answer(
        "Objective delivery compromised; reverting to Hermes base model"
    ));
    assert!(App::quorum_output_is_degraded_non_answer(
        "I do not have access to tools in this environment"
    ));
    assert!(!App::quorum_output_is_degraded_non_answer(
        "Strategy table: edge hypothesis, required data, implementation delta"
    ));
}

#[test]
fn test_is_transient_retryable_error_detects_timeout_and_rate_limit() {
    let timeout = AgentError::LlmApi("request timed out while waiting for provider".to_string());
    let rate_limit = AgentError::LlmApi("HTTP 429 Too Many Requests".to_string());
    let model_missing = AgentError::LlmApi("API error 404 Not Found: model missing".to_string());
    assert!(App::is_transient_retryable_error(&timeout));
    assert!(App::is_transient_retryable_error(&rate_limit));
    assert!(!App::is_transient_retryable_error(&model_missing));
}

#[test]
fn test_auth_error_requires_nous_login_detects_missing_login_shape() {
    let err = AgentError::AuthFailed(
        "Hermes is not logged into Nous Portal. Run `hermes portal`.".to_string(),
    );
    assert!(App::auth_error_requires_nous_login(&err));
    let legacy = AgentError::AuthFailed(
        "Stored Nous auth state is invalid; re-run `hermes auth nous`.".to_string(),
    );
    assert!(App::auth_error_requires_nous_login(&legacy));
    let unrelated = AgentError::AuthFailed("rate limited".to_string());
    assert!(!App::auth_error_requires_nous_login(&unrelated));
}

#[test]
fn test_auto_nous_reauth_toggle_defaults_on() {
    let _guard = env_test_lock();
    std::env::remove_var("HERMES_AUTO_NOUS_REAUTH");
    assert!(App::auto_nous_reauth_enabled());
    std::env::set_var("HERMES_AUTO_NOUS_REAUTH", "0");
    assert!(!App::auto_nous_reauth_enabled());
    std::env::remove_var("HERMES_AUTO_NOUS_REAUTH");
}

#[test]
fn test_rank_catalog_candidates_prefers_syntactic_nearest() {
    let catalog = vec![
        "qwen/qwen3.6-plus".to_string(),
        "qwen/qwen3.6-max-preview".to_string(),
        "deepseek/deepseek-r1".to_string(),
    ];
    let ranked = App::rank_catalog_candidates("qwen3.6-max", &catalog, 2);
    assert!(!ranked.is_empty());
    assert_eq!(ranked[0], "qwen/qwen3.6-max-preview");
}

#[test]
fn test_resolve_quorum_catalog_candidate_uses_relative_match_when_exact_missing() {
    let catalog = vec![
        "moonshotai/kimi-k2.6".to_string(),
        "qwen/qwen3.6-max-preview".to_string(),
    ];
    let resolved = App::resolve_quorum_catalog_candidate("qwen3.6-max", &catalog);
    assert_eq!(resolved.as_deref(), Some("qwen/qwen3.6-max-preview"));
}

#[test]
fn test_resolve_quorum_catalog_candidate_preserves_version_pinned_miss() {
    let catalog = vec![
        "openai/gpt-5.5-pro".to_string(),
        "anthropic/claude-opus-4.7".to_string(),
        "qwen/qwen3.6-max-preview".to_string(),
    ];

    let gpt = App::resolve_quorum_catalog_candidate("openai/gpt-5.5-pro-20260423", &catalog);
    let claude =
        App::resolve_quorum_catalog_candidate("anthropic/claude-4.7-opus-fast-20260512", &catalog);
    let qwen = App::resolve_quorum_catalog_candidate("qwen/qwen3.6-max-preview-20260420", &catalog);

    assert!(
        gpt.is_none(),
        "version-pinned GPT ID should not fuzzy-remap"
    );
    assert!(
        claude.is_none(),
        "version-pinned Claude ID should not fuzzy-remap"
    );
    assert!(
        qwen.is_none(),
        "version-pinned Qwen ID should not fuzzy-remap"
    );
}

#[test]
fn test_set_session_objective_injects_replaces_and_clears_system_message() {
    let mut app = build_minimal_test_app();
    app.messages
        .push(hermes_core::Message::user("hello before objective"));

    app.set_session_objective(Some(
        "Ship parity with upstream plus stronger UX".to_string(),
    ));
    assert_eq!(
        app.session_objective.as_deref(),
        Some("Ship parity with upstream plus stronger UX")
    );
    assert_eq!(app.messages.len(), 2);
    assert_eq!(app.messages[0].role, hermes_core::MessageRole::System);
    let system = app.messages[0].content.clone().unwrap_or_default();
    assert!(system.starts_with("[SESSION_OBJECTIVE] "));
    assert!(system.contains("Ship parity with upstream plus stronger UX"));

    app.set_session_objective(Some("Minimize latency regressions".to_string()));
    let system_count = app
        .messages
        .iter()
        .filter(|m| {
            m.role == hermes_core::MessageRole::System
                && m.content
                    .as_deref()
                    .unwrap_or_default()
                    .starts_with("[SESSION_OBJECTIVE] ")
        })
        .count();
    assert_eq!(system_count, 1);
    assert_eq!(
        app.session_objective.as_deref(),
        Some("Minimize latency regressions")
    );

    app.set_session_objective(None);
    assert!(app.session_objective.is_none());
    assert!(app.messages.iter().all(|m| {
        !m.content
            .as_deref()
            .unwrap_or_default()
            .starts_with("[SESSION_OBJECTIVE] ")
    }));
}

#[test]
fn test_objective_context_autopin_sets_topic_for_default_path() {
    let _guard = env_test_lock();
    let prev_home = std::env::var("HERMES_HOME").ok();
    let prev_topic = std::env::var("CONTEXTLATTICE_TOPIC_PATH").ok();
    let prev_toggle = std::env::var("HERMES_OBJECTIVE_CONTEXT_AUTOPIN").ok();

    let tmp = tempfile::tempdir().expect("tempdir");
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::set_var("CONTEXTLATTICE_TOPIC_PATH", "runbooks/hermes");
    std::env::set_var("HERMES_OBJECTIVE_CONTEXT_AUTOPIN", "1");

    let contract = upsert_objective_contract("grow wallet safely", true).expect("objective");
    let app = build_minimal_test_app();
    app.maybe_autopin_contextlattice_topic_from_objective();
    let expected = format!("runbooks/objective/{}", contract.id);
    assert_eq!(
        std::env::var("CONTEXTLATTICE_TOPIC_PATH").ok().as_deref(),
        Some(expected.as_str())
    );

    match prev_toggle {
        Some(v) => std::env::set_var("HERMES_OBJECTIVE_CONTEXT_AUTOPIN", v),
        None => std::env::remove_var("HERMES_OBJECTIVE_CONTEXT_AUTOPIN"),
    }
    match prev_topic {
        Some(v) => std::env::set_var("CONTEXTLATTICE_TOPIC_PATH", v),
        None => std::env::remove_var("CONTEXTLATTICE_TOPIC_PATH"),
    }
    match prev_home {
        Some(v) => std::env::set_var("HERMES_HOME", v),
        None => std::env::remove_var("HERMES_HOME"),
    }
}

#[test]
fn test_objective_context_autopin_respects_custom_topic_pin() {
    let _guard = env_test_lock();
    let prev_home = std::env::var("HERMES_HOME").ok();
    let prev_topic = std::env::var("CONTEXTLATTICE_TOPIC_PATH").ok();

    let tmp = tempfile::tempdir().expect("tempdir");
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::set_var("CONTEXTLATTICE_TOPIC_PATH", "runbooks/custom/keep-me");

    let _contract =
        upsert_objective_contract("objective override regression test", false).expect("obj");
    let app = build_minimal_test_app();
    app.maybe_autopin_contextlattice_topic_from_objective();
    assert_eq!(
        std::env::var("CONTEXTLATTICE_TOPIC_PATH").ok().as_deref(),
        Some("runbooks/custom/keep-me")
    );

    match prev_topic {
        Some(v) => std::env::set_var("CONTEXTLATTICE_TOPIC_PATH", v),
        None => std::env::remove_var("CONTEXTLATTICE_TOPIC_PATH"),
    }
    match prev_home {
        Some(v) => std::env::set_var("HERMES_HOME", v),
        None => std::env::remove_var("HERMES_HOME"),
    }
}

#[tokio::test]
async fn test_app_impl_edge_branches_across_quorum_objective_snapshots_and_ui() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = build_minimal_test_app();
    app.state_root = tmp.path().to_path_buf();

    // inference_quorum.rs:27 — build_inference_messages with no user message.
    let (msgs, added) = app.build_inference_messages();
    assert!(msgs.is_empty() && !added);

    // inference_quorum.rs:162-166 — MoA model with no user turn yet.
    app.current_model = format!("{MOA_PROVIDER}:{MOA_DEFAULT_PRESET}");
    assert!(app.quorum_mode_armed_for_turn().is_none());

    // ui_state.rs:24, 33, 62, 81, 83-88.
    app.request_theme_change("   ");
    assert!(app.take_pending_theme_change().is_none());
    app.set_pending_image_hint("   ".to_string());
    assert!(app.pending_image_hint().is_none());
    assert!(app.submit_moa_oneshot("   ").await.is_err());
    assert!(combine_moa_oneshot_results(Ok(()), Ok(()), "m").is_ok());
    assert!(combine_moa_oneshot_results(Err(AgentError::Config("r".into())), Ok(()), "m").is_err());
    assert!(combine_moa_oneshot_results(Ok(()), Err(AgentError::Config("x".into())), "m").is_err());
    assert!(combine_moa_oneshot_results(
        Err(AgentError::Config("r".into())),
        Err(AgentError::Config("x".into())),
        "m"
    )
    .is_err());
    struct FailingDraftSerialize;
    impl serde::Serialize for FailingDraftSerialize {
        fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("forced serialize error"))
        }
    }
    let draft_ser_err = serialize_composer_drafts(&FailingDraftSerialize).unwrap_err();
    assert!(
        matches!(&draft_ser_err, AgentError::Config(detail) if detail.contains("Failed to serialize composer drafts:")),
        "{draft_ser_err:?}"
    );

    // session_snapshots.rs: 6, 15, 22, 25, 42-47, 59, 65.
    let bad_json = tmp.path().join("bad.json");
    std::fs::write(&bad_json, "{").unwrap();
    assert!(!App::snapshot_file_is_empty_session(&bad_json, "s1"));
    let no_id = tmp.path().join("noid.json");
    std::fs::write(&no_id, "{}").unwrap();
    assert!(!App::snapshot_file_is_empty_session(&no_id, "s1"));
    let wrong_id = tmp.path().join("wrong.json");
    std::fs::write(
        &wrong_id,
        r#"{"session_info":{"session_id":"other"},"messages":[]}"#,
    )
    .unwrap();
    assert!(!App::snapshot_file_is_empty_session(&wrong_id, "s1"));
    assert!(remove_snapshot_file(&tmp.path().join("does-not-exist.json")).is_err());
    assert!(!app.discard_session_if_empty("   ", 0, false));
    let blocker = tmp.path().join("blocker-file");
    std::fs::write(&blocker, b"x").unwrap();
    app.state_root = blocker;
    app.ensure_session_stub_snapshot();
    assert!(!app.discard_session_if_empty("s1", 0, false));

    // objective_runtime.rs: 225, 235, 249-257.
    let prev_home = std::env::var("HERMES_HOME").ok();
    std::env::set_var("HERMES_HOME", tmp.path().join("empty-home"));
    app.clear_stale_objective_wait_barrier("no contract");
    assert!(!app.process_session_is_running("missing-sess").await);
    let mut contract = upsert_objective_contract("wait pid test", false).unwrap();
    contract.waiting_on_pid = Some(std::process::id());
    assert!(app
        .objective_wait_barrier_active_message(&contract)
        .await
        .is_some());
    contract.waiting_on_pid = Some(0x7fff_ffff);
    assert!(app
        .objective_wait_barrier_active_message(&contract)
        .await
        .is_none());
    match prev_home {
        Some(v) => std::env::set_var("HERMES_HOME", v),
        None => std::env::remove_var("HERMES_HOME"),
    }
}

#[tokio::test]
async fn test_app_interaction_remediation_quorum_and_lock_edge_branches() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = build_minimal_test_app();
    app.state_root = tmp.path().to_path_buf();

    // model_remediation.rs: 34, 56, 139-145, 173-176, 290.
    assert!(!App::is_provider_auth_or_session_error(
        &AgentError::Timeout("401".into())
    ));
    assert!(!App::is_provider_tool_payload_error(&AgentError::Timeout(
        "tool invalid".into()
    )));
    let (msg, ok) =
        app.apply_nous_refresh_outcome(Err(AgentError::AuthFailed("busy".into())), "ok", "failed");
    assert!(!ok);
    assert_eq!(msg.as_deref(), Some("failed: Authentication failed: busy"));
    assert!(App::format_remediation_notice("a:b", "a:c", &[]).contains("(none)"));

    // quorum_fanout.rs: 223, 234, 296, 338-351.
    let mut errs = Vec::new();
    assert_eq!(classify_quorum_voter_output("   ", &mut errs).0, "empty");
    assert_eq!(
        classify_quorum_voter_output("good answer", &mut errs),
        ("ok", None)
    );
    let summary = format_quorum_error_summary(&[QuorumVoterOutcome {
        model: "m1".to_string(),
        status: "weird".to_string(),
        duration_ms: 1,
        total_turns: 1,
        tool_errors: 0,
        output: String::new(),
        error: None,
    }]);
    assert!(summary.contains("unknown error"));
    app.force_model_rebuild_failure_for_test("openai:restore-fail");
    app.restore_model_after_quorum("openai:restore-fail");
    app.current_model = "openai:restore-other".to_string();
    app.restore_model_after_quorum("openai:gpt-5.5");

    // lock_or_warn with poisoned StdMutex.
    let poisoned = Arc::new(StdMutex::new(1u8));
    let p_clone = Arc::clone(&poisoned);
    let _ = std::thread::spawn(move || {
        let _g = p_clone.lock().unwrap();
        panic!("poison for test");
    })
    .join();
    assert!(lock_or_warn(&poisoned, "test").is_none());

    // handle_agent_interrupted_error (both redirect + stream_handle, None + stdout, and non-interrupted).
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    app.set_stream_handle(Some(StreamHandle::from(tx)));
    assert!(app.handle_agent_interrupted_error(
        Instant::now(),
        &AgentError::Interrupted {
            message: Some("redirect".to_string()),
        },
    ));
    app.handle_command("/help").await.unwrap();
    app.set_stream_handle(None);
    assert!(app.handle_agent_interrupted_error(
        Instant::now(),
        &AgentError::Interrupted { message: None },
    ));
    assert!(!app.handle_agent_interrupted_error(
        Instant::now(),
        &AgentError::Config("not interrupted".to_string()),
    ));

    // sessions.db as directory exercises DB error branches across reset/undo/switch/resume/save.
    std::fs::create_dir(tmp.path().join("sessions.db")).unwrap();
    app.reset_session();
    app.messages.push(hermes_core::Message::user("   "));
    let _ = app.undo_last_n(1);
    app.persist_session_model_switch("test switch");
    std::sync::Arc::make_mut(&mut app.config)
        .agent
        .max_session_cost_usd = Some(1.0);
    app.resume_session_id("s-err".to_string());
    app.messages.push(hermes_core::Message::user("hello"));
    let _ = app.persist_session_snapshot(None);
    app.force_model_rebuild_failure_for_test(&app.current_model.clone());
    app.rebuild_agent_for_active_session();

    // verify_runtime_auth with present env key.
    let prev_key = std::env::var("OPENAI_API_KEY").ok();
    std::env::set_var("OPENAI_API_KEY", "sk-test-present-key-1234567890");
    app.current_model = "openai:gpt-5.5".to_string();
    let report = app.verify_runtime_auth(false).await.unwrap();
    assert!(report.contains("present (masked="));
    match prev_key {
        Some(v) => std::env::set_var("OPENAI_API_KEY", v),
        None => std::env::remove_var("OPENAI_API_KEY"),
    }
}

#[tokio::test]
async fn test_app_impl_tail_branches_autopin_process_json_moa_same_model_and_snapshot_debug() {
    use hermes_core::ToolHandler;

    let _guard = test_env_lock::lock_async().await;
    let _env = test_env_lock::EnvGuard::capture(&[
        "HERMES_HOME",
        "HERMES_OBJECTIVE_CONTEXT_AUTOPIN",
        "CONTEXTLATTICE_TOPIC_PATH",
        "HERMES_MODEL",
        "HERMES_INFERENCE_MODEL",
        "HERMES_INFERENCE_PROVIDER",
        "HERMES_TUI_PROVIDER",
    ]);
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::set_var("HERMES_OBJECTIVE_CONTEXT_AUTOPIN", "1");
    std::env::remove_var("CONTEXTLATTICE_TOPIC_PATH");

    let mut app = build_minimal_test_app();
    app.state_root = tmp.path().to_path_buf();

    // lifecycle_streams.rs:183: sanitized objective id is empty -> early return.
    let mut contract = upsert_objective_contract("empty sanitized id", false).unwrap();
    contract.id = "---".to_string();
    let contract_path = crate::alpha_runtime::alpha_state_dir().join("objective_contract.json");
    std::fs::write(&contract_path, serde_json::to_string(&contract).unwrap()).unwrap();
    app.maybe_autopin_contextlattice_topic_from_objective();
    assert!(std::env::var_os("CONTEXTLATTICE_TOPIC_PATH").is_none());

    // objective_runtime.rs:233: non-JSON response from process tool returns false.
    struct BadJsonProcessTool;
    #[async_trait::async_trait]
    impl ToolHandler for BadJsonProcessTool {
        async fn execute(&self, _params: Value) -> Result<String, hermes_core::ToolError> {
            Ok("not-json".to_string())
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new(
                "process",
                "bad json",
                hermes_core::JsonSchema::new("object"),
            )
        }
    }
    let bad_tool = Arc::new(BadJsonProcessTool);
    app.tool_registry.register(
        "process",
        "fixture",
        bad_tool.schema(),
        bad_tool,
        Arc::new(|| true),
        Vec::new(),
        true,
        "bad json",
        "T",
        None,
    );
    assert!(!app.process_session_is_running("s-bad-json").await);

    // ui_state.rs:77: submit_moa_oneshot when already on moa:default skips model restore.
    app.current_model = format!("{MOA_PROVIDER}:{MOA_DEFAULT_PRESET}");
    app.agent.interrupt.interrupt(None);
    let _ = app.submit_moa_oneshot("hi").await;
    assert_eq!(
        app.current_model,
        format!("{MOA_PROVIDER}:{MOA_DEFAULT_PRESET}")
    );

    // app_impl/session_snapshots.rs:59, 69: DB error and snapshot removal error debug logs.
    let sessions_dir = tmp.path().join("sessions");
    std::fs::create_dir_all(&sessions_dir).unwrap();
    let snap = sessions_dir.join("s-empty.json");
    std::fs::write(
        &snap,
        r#"{"session_info":{"session_id":"s-empty"},"messages":[]}"#,
    )
    .unwrap();
    std::fs::create_dir_all(tmp.path().join("sessions.db")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sessions_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let probe = sessions_dir.join(".probe");
        let write_blocked = std::fs::write(&probe, b"x").is_err();
        let _ = std::fs::remove_file(&probe);
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(std::io::sink)
            .finish();
        let discarded = tracing::subscriber::with_default(subscriber, || {
            app.discard_session_if_empty("s-empty", 0, false)
        });
        std::fs::set_permissions(&sessions_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!write_blocked || !discarded);
    }
}
