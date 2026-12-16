//! A model change ordered with a send, the store when it has no table or cannot be read, and
//! what a restart does with a store it cannot recover from or whose turns have settled.

use std::path::Path;

use rusqlite::Connection;

use super::admissions_restart_tests::{choose, crash_with_a_prompt_waiting, runtime};
use super::admissions_tests::{
    canonical, create, eventually, gateway, rows, silent_model, sql, submit, unclaimed_gateway,
    CLOSED,
};
use super::*;

/// Tells [`a_model_chosen_whilst_a_send_is_being_recorded_is_recorded_for_it`] a send is at its
/// write.
static AT_WRITE: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>> =
    std::sync::Mutex::new(None);
/// Lets that send's write go on.
static LET_GO: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>> =
    std::sync::Mutex::new(None);

/// The store's clock, read as a write starts: the first read after the test arms it holds the
/// write until the test lets it go.
fn hold_the_write() -> i64 {
    let at_write = AT_WRITE.lock().unwrap().take();
    if let Some(at_write) = at_write {
        let _ = at_write.send(());
        let let_go = LET_GO.lock().unwrap().take().unwrap();
        let _ = let_go.recv_timeout(Duration::from_secs(10));
    }
    1_800_000_000
}

/// The model recorded for submission `input_id`.
fn recorded_model(home: &Path, input_id: &str) -> Option<String> {
    Connection::open(home.join("desktop_admissions.db"))
        .unwrap()
        .query_row(
            "SELECT model FROM desktop_admissions WHERE input_id = ?1",
            [input_id],
            |row| row.get(0),
        )
        .unwrap()
}

/// A `config.set model` that arrives whilst a send is at its write is ordered with it: the
/// prompt is recorded on the model the session then has, so a restart runs it there.
#[test]
fn a_model_chosen_whilst_a_send_is_being_recorded_is_recorded_for_it() {
    let home = tempfile::tempdir().unwrap();
    let (silent, api) = silent_model();
    let multi = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    multi.block_on(async {
        let chat = unclaimed_gateway(home.path(), &api);
        let mut store = Admissions::claim(home.path()).unwrap();
        store.now = hold_the_write;
        let _ = chat.admissions.set(Arc::new(store));
        let (conn, _events) = canonical(1);
        let session = create(&chat, &conn).await;
        choose(&chat, &conn, &session, "local:first").await;
        submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
        let (at_write, reached) = std::sync::mpsc::channel();
        let (let_go, held) = std::sync::mpsc::channel();
        *AT_WRITE.lock().unwrap() = Some(at_write);
        *LET_GO.lock().unwrap() = Some(held);
        let send = {
            let (chat, session) = (Arc::clone(&chat), session.clone());
            tokio::spawn(async move {
                let (conn, _events) = canonical(2);
                submit(&chat, &conn, &session, "U2", "s-2").await
            })
        };
        tokio::task::spawn_blocking(move || reached.recv_timeout(Duration::from_secs(10)))
            .await
            .unwrap()
            .unwrap();
        let mut change = {
            let (chat, session) = (Arc::clone(&chat), session.clone());
            tokio::spawn(async move {
                let (conn, _events) = canonical(3);
                choose(&chat, &conn, &session, "local:chosen").await;
            })
        };
        // Ordered after the send, the change waits for it; unordered, it ends at once. The
        // outcome does not depend on this wait's length: it only gives the change its chance.
        let ended = tokio::time::timeout(Duration::from_millis(300), &mut change).await;
        let_go.send(()).unwrap();
        assert_eq!(send.await.unwrap().unwrap()["status"], "queued");
        match ended {
            Ok(result) => result.unwrap(),
            Err(_) => change.await.unwrap(),
        }
    });
    drop(silent);
    assert_eq!(
        recorded_model(home.path(), "s-2").as_deref(),
        Some("local:chosen")
    );
}

/// `hermes sessions delete` when the store's file exists without its table (a gateway stopped
/// between creating the file and its first statement) has nothing to remove.
#[test]
fn a_session_is_forgotten_when_the_store_has_no_table() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("desktop_admissions.db"), b"").unwrap();
    assert_eq!(admissions::forget(home.path(), "s"), Ok(()));
}

/// A store that cannot be read is reported, not taken for an empty one.
#[test]
fn a_session_is_not_forgotten_when_the_store_cannot_be_read() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("desktop_admissions.db"), [7u8; 200]).unwrap();
    let error = admissions::forget(home.path(), "s").unwrap_err();
    assert!(
        error.starts_with("the session's desktop prompts were not removed"),
        "{error}"
    );
}

/// A gateway whose start-up recovery fails does not use the store for this run: its prompts are
/// kept in memory, so the recorded ones stay as they are, in order, for the next start.
#[test]
fn a_store_that_cannot_be_recovered_is_left_as_it_is() {
    let home = tempfile::tempdir().unwrap();
    crash_with_a_prompt_waiting(home.path());
    sql(
        home.path(),
        "CREATE TRIGGER frozen BEFORE UPDATE ON desktop_admissions BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    );
    let before = rows(home.path());
    assert_eq!(before.len(), 2);
    let (silent, api) = silent_model();
    runtime().block_on(async {
        let chat = gateway(home.path(), &api);
        assert!(chat.admissions.get().is_none());
        let (conn, _events) = canonical(1);
        let session = create(&chat, &conn).await;
        let sent = submit(&chat, &conn, &session, "U3", "s-3").await.unwrap();
        assert_eq!(sent["status"], "started", "{sent}");
    });
    drop(silent);
    assert_eq!(rows(home.path()), before);
}

/// A session's turns after a restart are numbered after every turn it recorded, settled ones
/// included, so a receipt's generation names one turn.
#[test]
fn a_turn_after_a_restart_is_numbered_after_the_settled_ones() {
    let home = tempfile::tempdir().unwrap();
    crash_with_a_prompt_waiting(home.path());
    // Turn one (generation 1) settled before the gateway stopped; turn two had not started.
    sql(
        home.path(),
        "UPDATE desktop_admissions SET status = 'failed' WHERE input_id = 's-1'",
    );
    runtime().block_on(async {
        let _chat = gateway(home.path(), CLOSED);
        eventually("the second turn settles", || {
            rows(home.path())[1].1 == "failed"
        })
        .await;
    });
    assert_eq!(
        rows(home.path()),
        [
            ("s-1".into(), "failed".into(), Some(1)),
            ("s-2".into(), "failed".into(), Some(2))
        ]
    );
}

/// A submission whose recorded admission cannot be looked up is refused: it is not taken for a
/// new prompt, which would run the recorded one twice.
#[tokio::test]
async fn a_submission_whose_admission_cannot_be_read_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path(), CLOSED);
    let (conn, _events) = canonical(1);
    let session = create(&chat, &conn).await;
    std::fs::write(home.path().join("desktop_admissions.db"), [7u8; 200]).unwrap();
    let refused = submit(&chat, &conn, &session, "U1", "s-1")
        .await
        .unwrap_err();
    assert_eq!(refused.0, 5001, "{}", refused.1);
    assert!(refused.1.contains("was not read"), "{}", refused.1);
}

/// Pruning at start-up that fails is housekeeping: the gateway still takes prompts, and the
/// settled row it could not remove stays.
#[test]
fn a_prune_that_fails_at_start_up_does_not_stop_the_gateway() {
    let home = tempfile::tempdir().unwrap();
    let store = admissions::Admissions::claim(home.path()).unwrap();
    store
        .with(|db| {
            db.execute_batch(
                "INSERT INTO desktop_admissions
                 (admission_id, session_id, input_id, canonical, sequence, text, images,
                  status, generation, updated_at, digest)
                 VALUES ('a0', 'old', 's-0', 1, 1, '', '[]', 'failed', 1, 0, '');
                 CREATE TRIGGER keep BEFORE DELETE ON desktop_admissions
                 BEGIN SELECT RAISE(ABORT, 'injected'); END;",
            )
        })
        .unwrap();
    assert!(store.prune().unwrap_err().contains("injected"));
    drop(store);
    runtime().block_on(async {
        let chat = gateway(home.path(), CLOSED);
        assert!(chat.admissions.get().is_some());
        let (conn, _events) = canonical(2);
        let session = create(&chat, &conn).await;
        submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    });
    assert!(rows(home.path()).iter().any(|row| row.0 == "s-0"));
}
