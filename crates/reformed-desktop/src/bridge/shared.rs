//! Shared persistent gateway attachment wiring for [`super::Bridge`].

use hermes_core::sync::MutexExt;
use std::sync::Arc;

use crate::engine::{AttachLoop, AttachState, GatewayOwnership, SharedProvider, SharedTarget};

use super::dispatch::Dispatcher;
use super::{Bridge, BridgeState, Status, MAX_NOTIFICATIONS};

pub(super) fn attach_shared_bridge(
    provider: Arc<dyn SharedProvider>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> Bridge {
    let mut state = BridgeState::new_with_ownership(
        Status::Starting,
        MAX_NOTIFICATIONS,
        GatewayOwnership::SharedPersistent,
    );
    state.recovery_path = provider
        .profile_home()
        .map(|home| home.join("desktop-detached.json"));
    let (mut bridge, events) = Bridge::for_gateway(state, wake);
    let dispatcher = bridge.dispatcher.clone();
    let attach = AttachLoop::start(
        provider,
        Arc::new(move |state, target| dispatcher.on_attach_state(state, target)),
    );
    let on_lost = attach.lost_notifier();
    bridge.attach = Some(attach);
    bridge.with_consumer(events, on_lost)
}

impl Dispatcher {
    fn on_attach_state(&self, state: &AttachState, target: Option<SharedTarget>) {
        let connect = {
            let mut guard = self.state.lock_or_recover();
            if guard.shutting_down {
                return;
            }
            match state {
                AttachState::Starting => {
                    guard.status = Status::Starting;
                    None
                }
                AttachState::Ready { run, .. } => {
                    guard.select_run(*run);
                    target.map(|t| (t.addr, t.token, *run))
                }
                AttachState::Reconnecting { retry_in, reason } => {
                    guard.status = Status::Restarting {
                        retry_in: *retry_in,
                        reason: reason.clone(),
                    };
                    None
                }
                AttachState::Stopped { reason } => {
                    guard.status = Status::Stopped {
                        reason: reason.clone(),
                    };
                    None
                }
            }
        };
        self.connect_and_wake(connect);
    }
}
