use super::dispatch::Waiters;
use super::*;

#[test]
fn trailing_disconnect_does_not_clobber_restarting_or_stopped_and_run_zero_is_ignored() {
    let mut s = BridgeState::new(Status::Starting, 4);
    assert_eq!(
        s.apply_event(Event::Connected {
            run: 0,
            version: "0.22.0".into(),
            replay_epoch: "ep1".into(),
        })
        .lost_run,
        None
    );
    assert_eq!(s.status, Status::Starting);

    s.select_run(1);
    s.status = Status::Restarting {
        retry_in: Duration::from_secs(2),
        reason: "exited".into(),
    };
    assert_eq!(
        s.apply_event(Event::Disconnected {
            run: 1,
            error: client::Error::Closed,
        })
        .lost_run,
        None
    );
    assert!(matches!(s.status, Status::Restarting { .. }));

    s.status = Status::Stopped {
        reason: "stopped".into(),
    };
    assert_eq!(
        s.apply_event(Event::Disconnected {
            run: 1,
            error: client::Error::Closed,
        })
        .lost_run,
        None
    );
    assert!(matches!(s.status, Status::Stopped { .. }));
}

#[test]
fn dispatcher_ignores_effects_when_shutting_down_or_without_client() {
    let state = Arc::new(Mutex::new(BridgeState::new(Status::Starting, 4)));
    let waiters: Waiters = Arc::new(Mutex::new(Vec::new()));
    let dispatcher = Dispatcher {
        state: Arc::clone(&state),
        client: Arc::new(Mutex::new(None)),
        wake: Arc::new(|| {}),
        waiters: Arc::clone(&waiters),
    };
    let effect = ChatEffect::CreateSession {
        run: 1,
        epoch: "ep-1".into(),
        request_id: "req-1".into(),
    };

    state.lock().unwrap().shutting_down = true;
    dispatcher.dispatch(effect.clone());
    assert!(waiters.lock().unwrap().is_empty());

    state.lock().unwrap().shutting_down = false;
    state.lock().unwrap().active_run = 2;
    // Mismatched run (effect.run() == 1 != active_run == 2) returns early before client lookup.
    dispatcher.dispatch(effect.clone());
    assert!(waiters.lock().unwrap().is_empty());

    state.lock().unwrap().active_run = 1;
    dispatcher.dispatch(effect);
    assert!(waiters.lock().unwrap().is_empty());
}

#[test]
fn dropping_bridge_closes_state_and_joins_waiters() {
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&finished);
    let bridge = Bridge::new(BridgeState::new(Status::Starting, 4), None, Arc::new(|| {}));
    let state = Arc::clone(&bridge.state);
    let waiters = Arc::clone(&bridge.dispatcher.waiters);
    waiters.lock().unwrap().push(std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    }));
    drop(bridge);
    assert!(state.lock().unwrap().shutting_down);
    assert!(finished.load(std::sync::atomic::Ordering::SeqCst));
    assert!(waiters.lock().unwrap().is_empty());
}
