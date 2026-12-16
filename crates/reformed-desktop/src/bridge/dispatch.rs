//! Off-paint JSON-RPC effect dispatcher and gateway notification translation for [`super::Bridge`].

use hermes_core::sync::MutexExt;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use serde::Deserialize;
use serde_json::json;

use crate::chat::{
    ChatEffect, GatewayEvent, GatewayEventKind, ReplayBatch, SessionLifecycle, SubmitError,
    SubmitReceipt,
};
use crate::client::{self, Client, Notification};
use crate::session_controls::{SessionDefaultsPatch, SessionDefaultsReply};

use super::recovery::Found;
use super::BridgeState;

pub(super) type OnLost = Arc<dyn Fn(u64) + Send + Sync>;
pub(super) type Waiters = Arc<Mutex<Vec<JoinHandle<()>>>>;

#[derive(Clone)]
pub(super) struct Dispatcher {
    pub(super) state: Arc<Mutex<BridgeState>>,
    pub(super) client: Arc<Mutex<Option<Client>>>,
    pub(super) wake: Arc<dyn Fn() + Send + Sync>,
    pub(super) waiters: Waiters,
}

enum Open {
    Created(String, Option<super::recovery::Record>),
    Resumed(Box<super::recovery::Recovery>),
}

impl BridgeState {
    fn finish_open(
        &mut self,
        opened: Result<Open, String>,
        run: u64,
        epoch: String,
        request: &str,
    ) -> Option<ChatEffect> {
        match opened {
            Ok(Open::Resumed(saved)) => {
                self.record = saved.apply(&mut self.chat, run, &epoch, request);
            }
            Ok(Open::Created(id, lost)) => {
                self.chat.on_session_created(run, &epoch, request, Ok(id));
                // With no record, a handle kept from before was retired elsewhere.
                self.hold_unresumable(lost);
            }
            Err(reason) => {
                self.chat
                    .on_session_created(run, &epoch, request, Err(reason));
                return None;
            }
        }
        let SessionLifecycle::Ready { session_id, .. } = self.chat.lifecycle() else {
            return None;
        };
        let session_id = session_id.clone();
        // A completion can arrive between taking the snapshot and applying it.
        Some(
            if matches!(
                self.chat.submit_state(),
                crate::chat::SubmitState::Streaming { .. }
            ) {
                self.chat.begin_replay(run, session_id, epoch)
            } else {
                ChatEffect::LoadSessionDefaults { run, session_id }
            },
        )
    }
}

impl Dispatcher {
    pub(super) fn dispatch(&self, effect: ChatEffect) {
        {
            let guard = self.state.lock_or_recover();
            if guard.shutting_down || effect.run() != guard.active_run {
                return;
            }
        }
        let Some(client) = self.client.lock_or_recover().clone() else {
            return;
        };
        let handle = match effect {
            ChatEffect::CreateSession {
                run,
                epoch,
                request_id,
            } => self.spawn_create_session(client, run, epoch, request_id),
            ChatEffect::ReplayEvents {
                run,
                session_id,
                epoch,
                last_seen,
                request_id,
            } => self.spawn_replay(client, run, session_id, epoch, last_seen, request_id),
            ChatEffect::SubmitPrompt {
                run,
                session_id,
                epoch,
                op_id,
                text,
            } => self.spawn_submit(client, run, session_id, epoch, op_id, text),
            ChatEffect::LoadSessionDefaults { run, session_id } => {
                self.spawn_load_defaults(client, run, session_id)
            }
            ChatEffect::UpdateSessionDefaults {
                run,
                session_id,
                expected_revision,
                patch,
            } => self.spawn_update_defaults(client, run, session_id, expected_revision, patch),
        };

        let mut waiters = self.waiters.lock_or_recover();
        waiters.retain(|h| !h.is_finished());
        waiters.push(handle);
    }

    fn spawn_create_session(
        &self,
        client: Client,
        run: u64,
        epoch: String,
        request_id: String,
    ) -> JoinHandle<()> {
        let dispatcher = self.clone();
        let recovery_path = self.state.lock_or_recover().recovery_path.clone();
        std::thread::Builder::new()
            .name("desktop-create".into())
            .spawn(move || {
                let recovery = recovery_path.map_or(Ok(Found::New(None)), |path| {
                    super::recovery::Recovery::fetch(path, &client)
                });
                let opened = match recovery {
                    Ok(Found::Resume(saved)) => Ok(Open::Resumed(saved)),
                    Ok(Found::New(lost)) => client
                        .request::<CreateReply>(
                            "session.create",
                            json!({"request_id": request_id, "source": "gui"}),
                        )
                        .wait()
                        .map(|r| Open::Created(r.session_id, lost))
                        .map_err(|e| e.to_string()),
                    Err(reason) => Err(reason.to_owned()),
                };
                let next = {
                    let mut guard = dispatcher.state.lock_or_recover();
                    if guard.shutting_down
                        || guard.active_run != run
                        || !guard.chat.owns_open(run, &epoch, &request_id)
                    {
                        return;
                    }
                    guard.finish_open(opened, run, epoch, &request_id)
                };
                if let Some(effect) = next {
                    dispatcher.dispatch(effect);
                }
                (dispatcher.wake)();
            })
            .expect("desktop-create waiter starts")
    }

    fn spawn_replay(
        &self,
        client: Client,
        run: u64,
        session_id: String,
        epoch: String,
        last_seen: u64,
        request_id: String,
    ) -> JoinHandle<()> {
        let dispatcher = self.clone();
        let reply = client.request::<ReplayReply>(
            "session.events.since",
            json!({"session_id": session_id, "last_seen": last_seen}),
        );
        std::thread::Builder::new()
            .name("desktop-replay".into())
            .spawn(move || {
                let res = reply
                    .wait()
                    .map(|r| ReplayBatch {
                        events: r.events.iter().map(|n| to_chat_event(run, n)).collect(),
                        latest_seq: r.latest_seq,
                        truncated: r.truncated,
                        epoch: r.epoch,
                    })
                    .map_err(|e| e.to_string());
                let (follow_up, ready_session) = {
                    let mut guard = dispatcher.state.lock_or_recover();
                    if guard.shutting_down || guard.active_run != run {
                        return;
                    }
                    let next =
                        guard
                            .chat
                            .on_replay_result(run, &session_id, &epoch, &request_id, res);
                    let ready = match guard.chat.lifecycle() {
                        SessionLifecycle::Ready { session_id, .. } => Some(session_id.clone()),
                        _ => None,
                    };
                    (next, ready)
                };
                if let Some(next) = follow_up {
                    dispatcher.dispatch(next);
                } else if let Some(session_id) = ready_session {
                    dispatcher.dispatch(ChatEffect::LoadSessionDefaults { run, session_id });
                }
                (dispatcher.wake)();
            })
            .expect("desktop-replay waiter starts")
    }

    fn spawn_submit(
        &self,
        client: Client,
        run: u64,
        session_id: String,
        epoch: String,
        op_id: String,
        text: String,
    ) -> JoinHandle<()> {
        let dispatcher = self.clone();
        let reply = client.request::<SubmitReply>(
            "prompt.submit",
            json!({
                "session_id": session_id,
                "text": text,
                "submission_id": op_id,
            }),
        );
        std::thread::Builder::new()
            .name("desktop-submit".into())
            .spawn(move || {
                let res = match reply.wait() {
                    Ok(r) => Ok(SubmitReceipt {
                        admission_id: r.admission_id,
                        terminal: r.status == "terminal",
                        failed: r.outcome.as_deref() == Some("failed"),
                        error: r.error,
                    }),
                    Err(client::Error::Timeout) => {
                        Err(SubmitError::Timeout(client::Error::Timeout.to_string()))
                    }
                    Err(client::Error::Rpc { message, .. }) => Err(SubmitError::Rejected(message)),
                    Err(err) => Err(SubmitError::Transport(err.to_string())),
                };
                let mut guard = dispatcher.state.lock_or_recover();
                if guard.shutting_down || guard.active_run != run {
                    return;
                }
                guard
                    .chat
                    .on_submit_result(run, &session_id, &epoch, &op_id, res);
                drop(guard);
                (dispatcher.wake)();
            })
            .expect("desktop-submit waiter starts")
    }

    fn spawn_load_defaults(&self, client: Client, run: u64, session_id: String) -> JoinHandle<()> {
        let dispatcher = self.clone();
        let defaults_reply = client.request::<DefaultsRpcReply>(
            "session.defaults.get",
            json!({ "session_id": session_id }),
        );
        let options_reply = client.request::<serde_json::Value>(
            "model.options",
            json!({ "include_unconfigured": false }),
        );
        std::thread::Builder::new()
            .name("desktop-defaults-load".into())
            .spawn(move || {
                let defaults_res = defaults_reply
                    .wait()
                    .map(|r| r.into_reply())
                    .map_err(|e| e.to_string());
                let models = options_reply
                    .wait()
                    .ok()
                    .map(|v| extract_model_options(&v))
                    .unwrap_or_default();
                let mut guard = dispatcher.state.lock_or_recover();
                if guard.shutting_down || guard.active_run != run {
                    return;
                }
                if !models.is_empty() {
                    guard.chat.on_model_options_loaded(run, models);
                }
                guard
                    .chat
                    .on_session_defaults_loaded(run, &session_id, defaults_res);
                drop(guard);
                (dispatcher.wake)();
            })
            .expect("desktop-defaults-load waiter starts")
    }

    fn spawn_update_defaults(
        &self,
        client: Client,
        run: u64,
        session_id: String,
        expected_revision: u64,
        patch: SessionDefaultsPatch,
    ) -> JoinHandle<()> {
        let dispatcher = self.clone();
        let mut params = serde_json::Map::new();
        params.insert("session_id".into(), json!(session_id));
        params.insert("expected_revision".into(), json!(expected_revision));
        if let Some(model) = patch.model {
            params.insert(
                "model".into(),
                model.map_or(serde_json::Value::Null, serde_json::Value::String),
            );
        }
        if let Some(effort) = patch.reasoning_effort {
            params.insert(
                "reasoning_effort".into(),
                effort.map_or(serde_json::Value::Null, serde_json::Value::String),
            );
        }
        let reply = client.request::<DefaultsRpcReply>(
            "session.defaults.update",
            serde_json::Value::Object(params),
        );
        std::thread::Builder::new()
            .name("desktop-defaults-update".into())
            .spawn(move || {
                let res = reply
                    .wait()
                    .map(|r| r.into_reply())
                    .map_err(|e| e.to_string());
                let mut guard = dispatcher.state.lock_or_recover();
                if guard.shutting_down || guard.active_run != run {
                    return;
                }
                guard
                    .chat
                    .on_session_defaults_updated(run, &session_id, res);
                drop(guard);
                (dispatcher.wake)();
            })
            .expect("desktop-defaults-update waiter starts")
    }
}

#[derive(Deserialize)]
struct DefaultsEffective {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    reasoning_effort: Option<String>,
}

#[derive(Deserialize)]
struct DefaultsRpcReply {
    #[serde(default)]
    settings_revision: u64,
    effective: DefaultsEffective,
    #[serde(default)]
    supported_efforts: Option<Vec<String>>,
}

impl DefaultsRpcReply {
    fn into_reply(self) -> SessionDefaultsReply {
        SessionDefaultsReply {
            model: self.effective.model,
            reasoning_effort: self.effective.reasoning_effort,
            settings_revision: self.settings_revision,
            supported_efforts: self.supported_efforts,
        }
    }
}

fn extract_model_options(val: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(providers) = val.get("providers").and_then(serde_json::Value::as_array) {
        for provider in providers {
            let slug = provider
                .get("slug")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if let Some(models) = provider.get("models").and_then(serde_json::Value::as_array) {
                for m in models.iter().filter_map(serde_json::Value::as_str) {
                    let entry = if slug.is_empty() || m.contains(':') {
                        m.to_owned()
                    } else {
                        format!("{slug}:{m}")
                    };
                    if !out.contains(&entry) {
                        out.push(entry);
                    }
                }
            }
        }
    }
    out
}

#[derive(Deserialize)]
struct CreateReply {
    session_id: String,
}

#[derive(Deserialize)]
struct ReplayReply {
    #[serde(default)]
    events: Vec<Notification>,
    #[serde(default)]
    latest_seq: u64,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    epoch: Option<String>,
}

#[derive(Deserialize)]
struct SubmitReply {
    #[serde(default)]
    admission_id: Option<String>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

pub(super) fn to_chat_event(run: u64, n: &Notification) -> GatewayEvent {
    let kind = match n.kind.as_str() {
        "message.start" => GatewayEventKind::MessageStart {
            turn_id: n.payload["turn_id"].as_str().map(str::to_owned),
            admission_id: n.admission_id.clone(),
        },
        "message.delta" => GatewayEventKind::MessageDelta {
            turn_id: n.payload["turn_id"].as_str().map(str::to_owned),
            admission_id: n.admission_id.clone(),
            text: n.payload["text"].as_str().unwrap_or_default().to_owned(),
        },
        "message.complete" => GatewayEventKind::MessageComplete {
            turn_id: n.payload["turn_id"].as_str().map(str::to_owned),
            admission_id: n
                .admission_id
                .clone()
                .or_else(|| n.payload["admission_id"].as_str().map(str::to_owned)),
            text: n.payload["text"]
                .as_str()
                .or_else(|| n.payload["content"].as_str())
                .unwrap_or_default()
                .to_owned(),
            status: n.payload["status"]
                .as_str()
                .unwrap_or("complete")
                .to_owned(),
            error: n.payload["error"]
                .as_str()
                .or_else(|| (n.payload["reply_saved"] == false).then_some("reply_not_saved"))
                .map(str::to_owned),
        },
        _ => GatewayEventKind::Other,
    };
    GatewayEvent {
        run,
        session_id: n.session_id.clone(),
        seq: n.seq,
        replay_epoch: n.replay_epoch.clone(),
        kind,
    }
}

pub(super) fn random_prefix() -> String {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests;
