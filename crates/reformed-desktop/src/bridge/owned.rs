//! Start the desktop's private child and remember its endpoint for reconnects.

use hermes_core::sync::MutexExt;
use std::sync::Arc;

use crate::client;
use crate::engine::{self, EngineState, Supervisor};

use super::dispatch::Dispatcher;
use super::{Bridge, BridgeState, Status, MAX_NOTIFICATIONS};

impl Bridge {
    /// Starts the supervisor, gateway client and off-paint consumer for `config`.
    pub fn start(config: engine::Config, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let mut state = BridgeState::new(Status::Starting, MAX_NOTIFICATIONS);
        state.recovery_path = Some(config.home.join("desktop-interrupted.json"));
        let (mut bridge, events) = Self::for_gateway(state, wake);
        let dispatcher = bridge.dispatcher.clone();
        let supervisor = Supervisor::start(
            config,
            Arc::new(move |state| dispatcher.on_engine_state(state)),
        );
        let on_lost = supervisor.lost_notifier();
        bridge.supervisor = Some(supervisor);
        bridge.with_consumer(events, on_lost)
    }
}

impl Dispatcher {
    fn on_engine_state(&self, state: &EngineState) {
        let target = {
            let mut guard = self.state.lock_or_recover();
            if guard.shutting_down {
                return;
            }
            match state {
                EngineState::Starting => {
                    guard.status = Status::Starting;
                    None
                }
                EngineState::Running(endpoint) => {
                    guard.select_run(endpoint.run);
                    guard.last_endpoint = Some((endpoint.addr, endpoint.token.clone()));
                    client::Token::new(endpoint.token.expose().to_owned())
                        .ok()
                        .map(|token| (endpoint.addr, token, endpoint.run))
                }
                EngineState::Restarting { retry_in, reason } => {
                    guard.status = Status::Restarting {
                        retry_in: *retry_in,
                        reason: reason.clone(),
                    };
                    None
                }
                EngineState::Stopped { reason } => {
                    guard.status = Status::Stopped {
                        reason: reason.clone(),
                    };
                    None
                }
            }
        };
        self.connect_and_wake(target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_and_stop_reach_the_window_but_late_callbacks_do_not() {
        use std::sync::mpsc;
        use std::time::Duration;

        let state = BridgeState::new(Status::Starting, MAX_NOTIFICATIONS);
        let (tx, rx) = mpsc::channel();
        let bridge = Bridge::new(state, None, Arc::new(move || tx.send(()).unwrap()));
        let retry_in = Duration::from_millis(80);
        let reason = String::from("temporary failure");
        bridge.dispatcher.on_engine_state(&EngineState::Restarting {
            retry_in,
            reason: reason.clone(),
        });
        rx.try_recv().unwrap();
        assert_eq!(bridge.status(), Status::Restarting { retry_in, reason });
        let reason = String::from("failed to restart");
        bridge.dispatcher.on_engine_state(&EngineState::Stopped {
            reason: reason.clone(),
        });
        rx.try_recv().unwrap();
        assert_eq!(
            bridge.status(),
            Status::Stopped {
                reason: reason.clone()
            }
        );
        bridge.prepare_close().unwrap();
        bridge.dispatcher.on_engine_state(&EngineState::Starting);
        assert!(rx.try_recv().is_err());
        assert_eq!(bridge.status(), Status::Stopped { reason });
    }
}
