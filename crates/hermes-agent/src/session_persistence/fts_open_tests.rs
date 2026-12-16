use super::SessionPersistence;
use hermes_core::Message;
use std::time::Duration;

fn store_with(word: &str) -> (tempfile::TempDir, SessionPersistence) {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    store
        .persist_session("kept", &[Message::user(word)], None, None, None, None)
        .unwrap();
    (home, store)
}

fn hits(store: &SessionPersistence, word: &str) -> i64 {
    rusqlite::Connection::open(&store.db_path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
            [word],
            |row| row.get(0),
        )
        .unwrap()
}

/// Runs `call` whilst another connection holds the store's exclusive lock for 11 s: longer
/// than 2 of the 5 s waits rusqlite gives a connection by default, as a save makes 2
/// statements wait before it fails.
fn during_another_write<T>(store: &SessionPersistence, call: impl FnOnce() -> T) -> T {
    let writer = rusqlite::Connection::open(&store.db_path).unwrap();
    writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(11));
        writer.execute_batch("COMMIT").unwrap();
    });
    let result = call();
    release.join().unwrap();
    result
}

/// Another process's commit or index rebuild holds the lock; a save waits for it.
#[test]
fn a_save_waits_for_another_write_instead_of_failing() {
    let (_home, store) = store_with("alpha");
    during_another_write(&store, || {
        store.persist_session("later", &[Message::user("bravo")], None, None, None, None)
    })
    .expect("a save during another write fails at once");
    assert_eq!(hits(&store, "bravo"), 1);
}

/// A store whose index was dropped, or never made because FTS5 was missing, indexes the
/// messages it already holds when an open creates the index.
#[test]
fn messages_saved_before_the_index_existed_are_indexed_when_it_is_made() {
    let (_home, store) = store_with("charlie");
    rusqlite::Connection::open(&store.db_path)
        .unwrap()
        .execute_batch(
            "DROP TRIGGER messages_ai; DROP TRIGGER messages_ad; DROP TRIGGER messages_au;
             DROP TABLE messages_fts;",
        )
        .unwrap();
    store.ensure_db().unwrap();
    assert_eq!(hits(&store, "charlie"), 1);
}

/// A rebuild that keeps failing is tried once a process, not on every open, and the insert
/// trigger is not restored without it.
#[test]
fn a_failed_insert_trigger_repair_is_not_retried_on_every_open() {
    let (_home, store) = store_with("delta");
    let conn = rusqlite::Connection::open(&store.db_path).unwrap();
    conn.execute_batch("DROP TRIGGER messages_ai").unwrap();
    let mut failing = rusqlite::Connection::open(&store.db_path).unwrap();
    failing.commit_hook(Some(|| true)).unwrap();
    assert!(SessionPersistence::ensure_fts_schema(&failing, &store.db_path).is_err());
    drop(failing);

    assert!(!SessionPersistence::ensure_fts_schema(&conn, &store.db_path).unwrap());
    store
        .ensure_db()
        .expect("an open after a failed repair fails");
    let insert_triggers: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name = 'messages_ai'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        insert_triggers, 0,
        "the trigger returned without the rebuild"
    );
}

/// An explicit index check waits for a concurrent save.
#[test]
fn the_index_check_waits_for_another_write() {
    let (_home, store) = store_with("echo");
    let conn = SessionPersistence::connect(&store.db_path).unwrap();
    conn.query_row("SELECT COUNT(*) FROM messages", [], |row| {
        row.get::<_, i64>(0)
    })
    .unwrap();
    let exists = during_another_write(&store, || SessionPersistence::fts_table_exists(&conn));
    assert!(exists.expect("the check fails during another write"));
}

#[test]
fn opening_a_healthy_session_does_not_read_the_search_index() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let (_home, store) = store_with("willow");
    let mut reader = SessionPersistence::connect(&store.db_path).unwrap();
    reader
        .authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Read {
                table_name: "messages_fts",
                ..
            } => Authorization::Deny,
            _ => Authorization::Allow,
        }))
        .unwrap();
    assert!(SessionPersistence::ensure_fts_schema(&reader, &store.db_path).unwrap());
    reader.execute_batch("DROP TRIGGER messages_ai").unwrap();
    let err = SessionPersistence::ensure_fts_schema(&reader, &store.db_path).unwrap_err();
    assert!(err
        .to_string()
        .contains("Failed to inspect messages_fts availability"));
    store.ensure_db().unwrap();
    assert_eq!(hits(&store, "willow"), 1);
}

/// A locked index can report just 'vtable constructor failed'. Keep the SQLite code
/// so a failed resume can be distinguished from a missing index.
#[test]
fn a_locked_index_reports_the_sqlite_code_and_recovers_after_commit() {
    let (_home, store) = store_with("foxtrot");
    let reader = SessionPersistence::connect(&store.db_path).unwrap();
    reader.busy_timeout(Duration::ZERO).unwrap();
    // Load the schema before taking the lock, leaving the index unopened.
    reader
        .execute_batch("SELECT 1 FROM messages LIMIT 0")
        .unwrap();
    let writer = SessionPersistence::connect(&store.db_path).unwrap();
    writer.execute_batch("BEGIN EXCLUSIVE").unwrap();

    let error = SessionPersistence::fts_table_exists(&reader).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("Failed to inspect messages_fts availability"),
        "{message}"
    );
    assert!(
        message.ends_with(&format!(
            "(SQLite extended code {})",
            rusqlite::ffi::SQLITE_BUSY
        )),
        "{message}"
    );
    writer.execute_batch("COMMIT").unwrap();
    assert!(SessionPersistence::fts_table_exists(&reader).unwrap());
    assert_eq!(hits(&store, "foxtrot"), 1);
}
