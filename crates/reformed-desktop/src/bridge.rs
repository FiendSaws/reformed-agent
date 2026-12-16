//! Connects the engine supervisor to the gateway client on a dedicated off-paint FIFO consumer
//! thread, so gateway events drain continuously even when the window is hidden or minimised.

use hermes_core::sync::MutexExt;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::chat::{ChatEffect, ChatSnapshot, ChatState, SessionLifecycle, SubmitRejected};
use crate::client::{self, Client, Event, Events, Notification, Options, Reply};
use crate::engine::{self, AttachLoop, GatewayOwnership, SharedProvider, Supervisor};
use crate::session_controls::SessionDefaultsPatch;

mod dispatch;
mod owned;
mod recovery;
mod shared;
use dispatch::{random_prefix, to_chat_event, Dispatcher, OnLost};

/// Maximum gateway notifications retained in memory before the oldest entry is evicted.
pub const MAX_NOTIFICATIONS: usize = 256;

/// Plain-English engine status for the minimal status strip on `ui::Home`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Starting,
    Connected { run: u64, version: String },
    Restarting { retry_in: Duration, reason: String },
    Stopped { reason: String },
}

impl Status {
    pub fn label(&self) -> &'static str {
        match self {
            Status::Starting => "Starting",
            Status::Connected { .. } => "Connected",
            Status::Restarting { .. } => "Restarting",
            Status::Stopped { .. } => "Stopped",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Status::Starting => "Starting the engine".to_owned(),
            Status::Connected { version, .. } => format!("Engine v{version} ready"),
            Status::Restarting { retry_in, reason } => {
                let seconds = retry_in.as_secs();
                let unit = if seconds == 1 { "second" } else { "seconds" };
                format!("{reason}. Starting it again in {seconds} {unit}.")
            }
            Status::Stopped { reason } => reason.clone(),
        }
    }
}

/// Bounded snapshot of the bridge state, safe for the UI thread to read on any frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub status: Status,
    pub ownership: GatewayOwnership,
    pub active_run: u64,
    pub notifications: Vec<Notification>,
    pub dropped_notifications: u64,
}

#[derive(Default)]
struct EventOutcome {
    lost_run: Option<u64>,
    effect: Option<ChatEffect>,
    wake: bool,
}

struct BridgeState {
    status: Status,
    ownership: GatewayOwnership,
    active_run: u64,
    notifications: VecDeque<Notification>,
    max_notifications: usize,
    dropped_notifications: u64,
    shutting_down: bool,
    chat: ChatState,
    recovery_path: Option<std::path::PathBuf>,
    record: Option<recovery::Record>,
    last_endpoint: Option<(SocketAddr, engine::Token)>,
    last_replay_epoch: Option<String>,
}

impl BridgeState {
    fn new(status: Status, max_notifications: usize) -> Self {
        Self::new_with_ownership(status, max_notifications, GatewayOwnership::OwnedEphemeral)
    }

    fn new_with_ownership(
        status: Status,
        max_notifications: usize,
        ownership: GatewayOwnership,
    ) -> Self {
        Self {
            status,
            ownership,
            active_run: 0,
            notifications: VecDeque::new(),
            max_notifications: max_notifications.max(1),
            dropped_notifications: 0,
            shutting_down: false,
            chat: ChatState::new().with_id_prefix(random_prefix()),
            recovery_path: None,
            record: None,
            last_endpoint: None,
            last_replay_epoch: None,
        }
    }

    fn select_run(&mut self, run: u64) {
        self.active_run = run;
        self.status = Status::Starting;
        self.notifications.clear();
        self.last_replay_epoch = None;
        self.chat.on_run_selected(run);
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            status: self.status.clone(),
            ownership: self.ownership,
            active_run: self.active_run,
            notifications: self.notifications.iter().cloned().collect(),
            dropped_notifications: self.dropped_notifications,
        }
    }

    fn push_notification(&mut self, notification: Notification) {
        if self.notifications.len() >= self.max_notifications {
            self.notifications.pop_front();
            self.dropped_notifications += 1;
        }
        self.notifications.push_back(notification);
    }

    fn apply_event(&mut self, event: Event) -> EventOutcome {
        if self.shutting_down || self.active_run == 0 {
            return EventOutcome::default();
        }
        match event {
            Event::Connected {
                run,
                version,
                replay_epoch,
            } if run == self.active_run => {
                self.status = Status::Connected { run, version };
                self.last_replay_epoch = Some(replay_epoch.clone());
                EventOutcome {
                    lost_run: None,
                    effect: self.chat.on_connected(run, replay_epoch),
                    wake: true,
                }
            }
            Event::Gateway { run, notification } if run == self.active_run => {
                let chat_event = to_chat_event(run, &notification);
                self.push_notification(notification);
                let effect = self.chat.on_event(chat_event);
                EventOutcome {
                    lost_run: None,
                    effect,
                    wake: true,
                }
            }
            Event::Disconnected { run, error } if run == self.active_run => {
                self.last_replay_epoch = None;
                self.chat.on_disconnected(run, error.to_string());
                let notify_lost = !matches!(
                    self.status,
                    Status::Restarting { .. } | Status::Stopped { .. }
                );
                if notify_lost {
                    self.status = Status::Starting;
                }
                EventOutcome {
                    lost_run: notify_lost.then_some(run),
                    effect: None,
                    wake: true,
                }
            }
            _ => EventOutcome {
                wake: true,
                ..EventOutcome::default()
            },
        }
    }
}

/// Owns the engine supervisor, gateway client and off-paint FIFO event consumer.
///
/// Shutdown order in [`Drop`] is fixed:
/// 1. Mark `shutting_down` (then release the state mutex).
/// 2. Stop and join the supervisor so no further engine callbacks can submit `connect`.
/// 3. Close and drop the sole `Client` handle so the I/O thread exits, closes `Events` and
///    settles every pending `Reply`.
/// 4. Join the off-paint consumer thread and drain-join every in-flight reply waiter.
pub struct Bridge {
    state: Arc<Mutex<BridgeState>>,
    supervisor: Option<Supervisor>,
    attach: Option<AttachLoop>,
    client: Arc<Mutex<Option<Client>>>,
    consumer: Option<JoinHandle<()>>,
    dispatcher: Dispatcher,
    on_lost: Option<OnLost>,
}

impl Bridge {
    /// Attaches to an existing shared persistent gateway resolved by `provider`. Dropping this
    /// bridge closes only the desktop's WebSocket and reconnect loop; it never stops the gateway.
    pub fn attach_shared(
        provider: Arc<dyn SharedProvider>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        shared::attach_shared_bridge(provider, wake)
    }

    /// Starts from a resolved [`engine::Config`] result, turning a discovery error into a
    /// recoverable [`Status::Stopped`] state without panicking.
    pub fn start_from(
        config: Result<engine::Config, String>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        match config {
            Ok(config) => Self::start(config, wake),
            Err(reason) => Self::stopped(reason),
        }
    }

    /// A stopped bridge with no threads or child process, used when engine discovery fails.
    pub fn stopped(reason: String) -> Self {
        let state = BridgeState::new(Status::Stopped { reason }, MAX_NOTIFICATIONS);
        Self::new(state, None, Arc::new(|| {}))
    }

    /// Headless constructor taking sole ownership of `(Client, Events)` for deterministic tests
    /// of run attribution, stale-reply filtering, backpressure, chat lifecycle and reconnect.
    pub fn from_client(
        client: Client,
        events: Events,
        max_notifications: usize,
        on_lost: OnLost,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let state = BridgeState::new(Status::Starting, max_notifications);
        Self::new(state, Some(client), wake).with_consumer(events, on_lost)
    }

    fn for_gateway(state: BridgeState, wake: Arc<dyn Fn() + Send + Sync>) -> (Self, Events) {
        let (client, events) = Client::with_options(Options::default(), || {});
        (Self::new(state, Some(client), wake), events)
    }

    fn new(state: BridgeState, client: Option<Client>, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let state = Arc::new(Mutex::new(state));
        let client = Arc::new(Mutex::new(client));
        let dispatcher = Dispatcher {
            state: Arc::clone(&state),
            client: Arc::clone(&client),
            wake,
            waiters: Arc::new(Mutex::new(Vec::new())),
        };
        Self {
            state,
            supervisor: None,
            attach: None,
            client,
            consumer: None,
            dispatcher,
            on_lost: None,
        }
    }

    fn with_consumer(mut self, events: Events, on_lost: OnLost) -> Self {
        self.consumer = Some(spawn_consumer(
            events,
            Arc::clone(&self.state),
            Arc::clone(&on_lost),
            self.dispatcher.clone(),
            Arc::clone(&self.dispatcher.wake),
        ));
        self.on_lost = Some(on_lost);
        self
    }

    /// Selects `run` as the active run, resetting status to `Starting` and clearing notifications
    /// from any prior run.
    pub fn select_run(&self, run: u64) {
        self.state.lock_or_recover().select_run(run);
    }

    /// Connects the owned gateway client to `addr` for `run`.
    pub fn connect(&self, addr: SocketAddr, token: client::Token, run: u64) {
        let client = self.client.lock_or_recover().clone();
        if let Some(client) = client {
            client.connect(addr, token, run);
        }
    }

    /// Stores a reconnect target for headless tests or direct connections without exposing the token.
    pub fn set_reconnect_target(&self, addr: SocketAddr, token: engine::Token) {
        self.state.lock_or_recover().last_endpoint = Some((addr, token));
    }

    /// Reconnects the client socket when disconnected, or retries session creation/replay
    /// over an already-connected transport when the chat session is disconnected.
    pub fn reconnect(&self) -> bool {
        let (session_effect, target) = {
            let mut guard = self.state.lock_or_recover();
            if guard.active_run == 0 {
                return false;
            }
            if matches!(guard.status, Status::Connected { .. }) {
                if !matches!(guard.chat.lifecycle(), SessionLifecycle::Disconnected) {
                    return false;
                }
                let run = guard.active_run;
                let effect = guard
                    .last_replay_epoch
                    .clone()
                    .and_then(|epoch| guard.chat.on_connected(run, epoch));
                (effect, None)
            } else {
                let target = guard
                    .last_endpoint
                    .as_ref()
                    .map(|(addr, tok)| (*addr, tok.clone(), guard.active_run));
                (None, target)
            }
        };
        if let Some(effect) = session_effect {
            self.dispatcher.dispatch(effect);
            (self.dispatcher.wake)();
            return true;
        }
        let Some((addr, token, run)) = target else {
            return false;
        };
        let client = self.client.lock_or_recover().clone();
        if let (Some(client), Ok(token)) = (client, client::Token::new(token.expose().to_owned())) {
            client.connect(addr, token, run);
            true
        } else {
            false
        }
    }

    /// Restarts the supervised engine process (distinct from [`Self::reconnect`]).
    pub fn restart_engine(&self) -> bool {
        let run = self.state.lock_or_recover().active_run;
        if run == 0 {
            return false;
        }
        let Some(on_lost) = &self.on_lost else {
            return false;
        };
        self.close();
        on_lost(run);
        true
    }

    /// Sends a JSON-RPC request over the owned gateway client.
    pub fn request<T: DeserializeOwned>(&self, method: &str, params: Value) -> Option<Reply<T>> {
        let client = self.client.lock_or_recover().clone();
        client.map(|c| c.request(method, params))
    }

    /// Submits `text` on the active chat session off-paint, enforcing all [`ChatState`] invariants.
    pub fn submit_prompt(&self, text: &str) -> Result<(), SubmitRejected> {
        let effect = {
            let mut guard = self.state.lock_or_recover();
            if guard.shutting_down {
                return Err(SubmitRejected::NotReady);
            }
            // An explicit subsequent submission also acknowledges a settled turn.
            if !text.trim().is_empty() && guard.chat.can_submit() {
                guard.retire_if_settled();
            }
            guard.chat.set_composer(text);
            let effect = guard.chat.submit()?;
            if guard.ownership == GatewayOwnership::SharedPersistent {
                if let Err(reason) = guard.save_turn() {
                    guard.chat.mark_submit_failed(reason);
                    drop(guard);
                    (self.dispatcher.wake)();
                    return Err(SubmitRejected::NotReady);
                }
            }
            effect
        };
        self.dispatcher.dispatch(effect);
        (self.dispatcher.wake)();
        Ok(())
    }

    /// On a normal close, keep the bridge alive if the identifiers cannot be saved.
    pub(crate) fn prepare_close(&self) -> Result<(), &'static str> {
        let mut guard = self.state.lock_or_recover();
        if guard.shutting_down {
            return Ok(());
        }
        // Exclude a late session.resume reply until the close is committed.
        // On failure the window still owns a live, usable bridge.
        guard.save_turn()?;
        guard.shutting_down = true;
        Ok(())
    }

    pub(crate) fn close_without_saving(&self) {
        self.state.lock_or_recover().shutting_down = true;
    }

    /// Explicitly resolves an uncertain submission outcome back to idle.
    pub fn resolve_uncertainty(&self) {
        let mut guard = self.state.lock_or_recover();
        if matches!(
            guard.chat.submit_state(),
            crate::chat::SubmitState::Uncertain { .. }
        ) && guard.retire_record()
        {
            guard.chat.resolve_uncertainty();
        }
        drop(guard);
        (self.dispatcher.wake)();
    }

    /// Updates session model/reasoning defaults off-paint without interrupting a streaming turn.
    pub fn update_session_defaults(&self, patch: SessionDefaultsPatch) -> bool {
        let effect = {
            let mut guard = self.state.lock_or_recover();
            guard.chat.request_defaults_update(patch)
        };
        if let Some(effect) = effect {
            self.dispatcher.dispatch(effect);
            (self.dispatcher.wake)();
            true
        } else {
            false
        }
    }

    /// Closes the current gateway session without stopping the I/O thread.
    pub fn close(&self) {
        let client = self.client.lock_or_recover().clone();
        if let Some(client) = client {
            client.close();
        }
    }

    /// Returns `true` only when `run` matches the currently active run (non-zero), preventing
    /// stale replies from earlier runs from mutating current UI state.
    pub fn accepts_reply(&self, run: u64) -> bool {
        let guard = self.state.lock_or_recover();
        run != 0 && guard.active_run == run
    }

    /// Current plain-English engine status.
    pub fn status(&self) -> Status {
        self.state.lock_or_recover().status.clone()
    }

    /// Whether this bridge owns an ephemeral child gateway or attaches to a shared persistent one.
    pub fn ownership(&self) -> GatewayOwnership {
        self.state.lock_or_recover().ownership
    }

    /// Bounded snapshot of status, active run and retained notifications.
    pub fn snapshot(&self) -> Snapshot {
        self.state.lock_or_recover().snapshot()
    }

    /// A closing frame or another screen cannot acknowledge an unseen answer.
    pub(crate) fn chat_for_frame(&self, showing_chat: bool) -> ChatSnapshot {
        let mut guard = self.state.lock_or_recover();
        if showing_chat && !guard.shutting_down && guard.chat.can_submit() {
            guard.retire_if_settled();
        }
        guard.chat.snapshot()
    }

    /// Read-only snapshot of the chat state for rendering.
    pub fn chat_snapshot(&self) -> ChatSnapshot {
        self.state.lock_or_recover().chat.snapshot()
    }

    /// Drains all currently retained notifications in FIFO order.
    pub fn take_notifications(&self) -> Vec<Notification> {
        self.state
            .lock_or_recover()
            .notifications
            .drain(..)
            .collect()
    }
}

impl Dispatcher {
    fn connect_and_wake(&self, target: Option<(SocketAddr, client::Token, u64)>) {
        if let Some((addr, token, run)) = target {
            let active = self.client.lock_or_recover().clone();
            if let Some(client) = active {
                client.connect(addr, token, run);
            }
        }
        (self.wake)();
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        // 1. A caller can drop an owned bridge without a window.
        if let Err(reason) = self.prepare_close() {
            self.close_without_saving();
            eprintln!("{reason}");
        }
        // 2. Stop and join the supervisor or attach loop first so no callback submits `connect`.
        drop(self.supervisor.take());
        drop(self.attach.take());
        // 3. Close and drop the sole `Client` handle so the I/O thread exits, closes `Events`
        //    and settles all waiting replies.
        let client = self.client.lock_or_recover().take();
        if let Some(client) = client {
            client.close();
            drop(client);
        }
        // 4. Join the off-paint consumer thread and drain-join every waiter thread.
        if let Some(consumer) = self.consumer.take() {
            let _ = consumer.join();
        }
        loop {
            let handles: Vec<JoinHandle<()>> =
                std::mem::take(&mut *self.dispatcher.waiters.lock_or_recover());
            if handles.is_empty() {
                break;
            }
            for handle in handles {
                let _ = handle.join();
            }
        }
    }
}

fn spawn_consumer(
    mut events: Events,
    state: Arc<Mutex<BridgeState>>,
    on_lost: OnLost,
    dispatcher: Dispatcher,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("desktop-bridge".into())
        .spawn(move || {
            while let Some(event) = events.recv() {
                let outcome = state.lock_or_recover().apply_event(event);
                if let Some(effect) = outcome.effect {
                    dispatcher.dispatch(effect);
                }
                if let Some(run) = outcome.lost_run {
                    on_lost(run);
                }
                if outcome.wake {
                    (wake)();
                }
            }
        })
        .expect("the desktop bridge consumer thread starts")
}

#[cfg(test)]
mod tests;
