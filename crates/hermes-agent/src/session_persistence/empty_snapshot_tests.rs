use super::*;

#[test]
fn snapshot_pruning_excludes_only_the_first_database_open() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let prune = store.lock_snapshots(true).unwrap();
    let error = store.ensure_db().unwrap_err();
    assert!(
        error.to_string().contains("snapshots are in use"),
        "{error}"
    );
    assert!(!store.db_path().exists());
    drop(prune);

    let interactive = store.lock_snapshots(false).unwrap();
    store.ensure_db().unwrap();
    assert!(store.lock_snapshots(true).is_err());
    drop(interactive);

    // SQLite coordinates existing database access during file cleanup.
    let _prune = store.lock_snapshots(true).unwrap();
    store.ensure_db().unwrap();
}

#[test]
fn deleting_empty_sessions_keeps_unrecognised_snapshots_and_nonempty_transcripts() {
    let home = tempfile::tempdir().unwrap();
    let sessions = home.path().join("sessions");
    let store = SessionPersistence::new(home.path());
    assert!(!store.delete_session_if_empty("unknown").unwrap());
    assert!(!store.db_path().exists());
    std::fs::create_dir(&sessions).unwrap();

    for (id, data) in [
        ("old-format", "legacy snapshot without JSON"),
        ("missing-id", r#"{"session_info":{},"messages":[]}"#),
        (
            "different-id",
            r#"{"session_info":{"session_id":"other"},"messages":[]}"#,
        ),
    ] {
        store
            .persist_session(id, &[], None, None, None, None)
            .unwrap();
        let snapshot = sessions.join(format!("{id}.json"));
        let transcript = sessions.join(format!("{id}.jsonl"));
        let contents = if id == "missing-id" {
            b"".as_slice()
        } else {
            b"old transcript"
        };
        std::fs::write(&snapshot, data).unwrap();
        std::fs::write(&transcript, contents).unwrap();

        assert!(store.delete_session_if_empty(&format!(" {id} ")).unwrap());
        assert_eq!(std::fs::read_to_string(&snapshot).unwrap(), data);
        if contents.is_empty() {
            assert!(!transcript.exists());
        } else {
            assert_eq!(std::fs::read(&transcript).unwrap(), contents);
        }
    }
    assert!(!store.delete_session_if_empty(" ").unwrap());
}

#[cfg(unix)]
#[test]
fn deleting_empty_sessions_reports_unwritable_snapshot_and_transcript_paths() {
    let home = tempfile::tempdir().unwrap();
    let sessions = home.path().join("sessions");
    let store = SessionPersistence::new(home.path());
    std::fs::create_dir(&sessions).unwrap();
    for id in ["snapshot", "transcript"] {
        store
            .persist_session(id, &[], None, None, None, None)
            .unwrap();
    }

    let snapshot = sessions.join("snapshot.json");
    let snapshot_data = r#"{"session_info":{"session_id":"snapshot"},"messages":[]}"#;
    std::fs::write(&snapshot, snapshot_data).unwrap();
    let transcript = sessions.join("transcript.jsonl");
    std::fs::write(&transcript, "").unwrap();

    let original = std::fs::metadata(&sessions).unwrap().permissions();
    let mut read_only = original.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&sessions, read_only).unwrap();
    if std::fs::write(sessions.join("probe"), "").is_ok() {
        std::fs::set_permissions(&sessions, original).unwrap();
        return;
    }

    let snapshot_result = store.delete_session_if_empty("snapshot");
    let transcript_result = store.delete_session_if_empty("transcript");
    std::fs::set_permissions(&sessions, original).unwrap();

    assert!(matches!(
        snapshot_result,
        Err(AgentError::Io(message))
            if message.starts_with("Failed to remove empty session snapshot")
                && message.contains(&snapshot.display().to_string())
    ));
    assert!(matches!(
        transcript_result,
        Err(AgentError::Io(message))
            if message.starts_with("Failed to remove empty session transcript")
                && message.contains(&transcript.display().to_string())
    ));
    assert_eq!(std::fs::read_to_string(snapshot).unwrap(), snapshot_data);
    assert!(std::fs::read(transcript).unwrap().is_empty());
}

#[test]
fn delete_session_reports_an_unwritable_transcript_path() {
    let home = tempfile::tempdir().unwrap();
    let transcript = home.path().join("sessions").join("session.jsonl");
    std::fs::create_dir_all(&transcript).unwrap();
    let sentinel = transcript.join("keep");
    std::fs::write(&sentinel, b"keep the fixture directory").unwrap();
    let store = SessionPersistence::new(home.path());

    let result = store.delete_session("session");
    assert!(matches!(
        result,
        Err(AgentError::Io(message))
            if message.starts_with("Failed to remove session transcript")
                && message.contains(&transcript.display().to_string())
    ));
    assert_eq!(
        std::fs::read(sentinel).unwrap(),
        b"keep the fixture directory"
    );
    assert!(!store.db_path().exists());
}

#[test]
fn refused_session_delete_preserves_messages_child_link_and_transcript() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    store
        .persist_session(
            "parent",
            &[Message::user("Park survey")],
            None,
            None,
            None,
            None,
        )
        .unwrap();
    store
        .persist_session("child", &[], None, None, None, None)
        .unwrap();
    let database = rusqlite::Connection::open(store.db_path()).unwrap();
    database
        .execute_batch(
            "UPDATE sessions SET parent_session_id = 'parent' WHERE id = 'child';
             CREATE TRIGGER refuse_parent_delete BEFORE DELETE ON sessions
             WHEN OLD.id = 'parent' BEGIN SELECT RAISE(ABORT, 'fixture refused deletion'); END;",
        )
        .unwrap();
    let sessions = home.path().join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let transcript = sessions.join("parent.jsonl");
    let contents = b"{\"role\":\"user\",\"content\":\"Park survey\"}\n";
    std::fs::write(&transcript, contents).unwrap();

    assert!(matches!(
        store.delete_session("parent"),
        Err(AgentError::Io(message)) if message.contains("fixture refused deletion")
    ));
    let message: String = database
        .query_row(
            "SELECT content FROM messages WHERE session_id = 'parent'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(message, "Park survey");
    let parent: String = database
        .query_row(
            "SELECT parent_session_id FROM sessions WHERE id = 'child'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(parent, "parent");
    assert_eq!(std::fs::read(&transcript).unwrap(), contents);
}

#[test]
fn maintenance_surfaces_an_unreadable_marker_without_pruning() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    assert!(store.db_health_error().is_none());
    store
        .persist_session(
            "old-record",
            &[Message::user("old survey")],
            None,
            None,
            None,
            None,
        )
        .unwrap();
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    db.execute(
        "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
        rusqlite::params!["2000-01-01T00:00:00Z", "old-record"],
    )
    .unwrap();
    let legacy_value: &[u8] = b"legacy binary marker";
    db.execute(
        "INSERT INTO state_meta (key, value) VALUES (?1, ?2)",
        rusqlite::params!["last_auto_prune", legacy_value],
    )
    .unwrap();

    let outcome = store.maybe_auto_prune_and_vacuum(30, 24, true);
    assert_eq!(outcome.pruned, 0);
    assert!(!outcome.vacuumed);
    assert!(outcome.error.unwrap().contains("Failed to read state_meta"));

    let rows = db
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE id = ?1",
            ["old-record"],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
    let saved_value = db
        .query_row(
            "SELECT value FROM state_meta WHERE key = ?1",
            ["last_auto_prune"],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .unwrap();
    assert_eq!(saved_value, legacy_value);
}
