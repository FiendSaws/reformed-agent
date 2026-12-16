//! The loop that keeps an engine running: start, wait for its address, hand it over, notice its
//! end, back off, start again; and stop for good when asked, when the engine cannot be used, or
//! when it keeps failing.

use hermes_core::sync::MutexExt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::launch::{probe_version, start, Probe, Running};
use super::words::span;
use super::{Config, Endpoint, EngineState, Token};

/// The first restart delay; each quick failure doubles it, up to [`CAP`].
const BASE: Duration = Duration::from_secs(1);
const CAP: Duration = Duration::from_secs(30);
/// A run at least this long is not a quick failure, and ends the streak.
const STABLE: Duration = Duration::from_secs(30);
/// This many quick failures in a row stop the restarts.
const MAX_QUICK: u32 = 7;
/// How often a running engine is checked for having ended, for when its output stays open after
/// it (a process it started holds the pipe) and its end is not seen there.
const POLL: Duration = Duration::from_millis(250);

/// What the supervisor's thread is told, by the app and by the engine's output threads.
#[derive(Debug)]
pub enum Event {
    /// The app is closing.
    Stop,
    /// The app's connection to run `n` ended.
    Lost(u64),
    /// Run `n` printed its address: this port.
    Ready(u64, u16),
    /// Run `n`'s standard output ended, which it does when the process does.
    Closed(u64),
}

/// Time as the supervisor sees it, so tests need not sleep.
pub trait Clock: Send + Sync + 'static {
    /// Time since some fixed start.
    fn now(&self) -> Duration;
    /// Waits up to `delay` for an event; the supervisor looks only for [`Event::Stop`].
    fn wait(&self, events: &Receiver<Event>, delay: Duration) -> Option<Event>;
}

/// Real time, counted from the instant it holds.
pub struct SystemClock(pub Instant);

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    fn wait(&self, events: &Receiver<Event>, delay: Duration) -> Option<Event> {
        let end = Instant::now() + delay;
        loop {
            match events.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(Event::Stop) => return Some(Event::Stop),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Retry(Duration),
    GiveUp { failures: u32 },
}

/// The backoff: how long to wait after an exit, or whether to stop trying.
#[derive(Default)]
pub struct Policy {
    quick: u32,
}

impl Policy {
    /// Says what to do after the engine, having run for `ran_for`, ended without being asked to.
    pub fn after_exit(&mut self, ran_for: Duration) -> Decision {
        if ran_for >= STABLE {
            self.quick = 0;
        }
        self.quick += 1;
        if self.quick >= MAX_QUICK {
            return Decision::GiveUp {
                failures: self.quick,
            };
        }
        Decision::Retry((BASE * 2u32.pow(self.quick - 1)).min(CAP))
    }
}

enum Outcome {
    /// The app asked for the end.
    Stop,
    /// The engine cannot be used and starting again would not help.
    Fatal(String),
    /// The engine ended or never became ready; this says how.
    Exited(String),
}

struct Shared {
    state: Mutex<EngineState>,
    on_change: Arc<dyn Fn(&EngineState) + Send + Sync>,
}

impl Shared {
    fn set(&self, state: EngineState) {
        *self.state.lock_or_recover() = state.clone();
        (self.on_change)(&state);
    }
}

/// Keeps one engine running for as long as it lives; dropping it ends the engine.
pub struct Supervisor {
    events: Sender<Event>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Supervisor {
    /// Starts supervising. `on_change` is called, on the supervisor's own thread, at each change
    /// of state; it must return quickly and not call back into the supervisor.
    pub fn start(config: Config, on_change: Arc<dyn Fn(&EngineState) + Send + Sync>) -> Supervisor {
        Supervisor::start_with_clock(config, Arc::new(SystemClock(Instant::now())), on_change)
    }

    pub fn start_with_clock(
        config: Config,
        clock: Arc<dyn Clock>,
        on_change: Arc<dyn Fn(&EngineState) + Send + Sync>,
    ) -> Supervisor {
        let (events, inbox) = channel();
        let shared = Arc::new(Shared {
            state: Mutex::new(EngineState::Starting),
            on_change,
        });
        let thread = {
            let (shared, events) = (Arc::clone(&shared), events.clone());
            std::thread::spawn(move || supervise(&config, &*clock, &inbox, &events, &shared))
        };
        Supervisor {
            events,
            shared,
            thread: Some(thread),
        }
    }

    pub fn state(&self) -> EngineState {
        self.shared.state.lock_or_recover().clone()
    }

    /// The app's connection to `Running(endpoint)` ended; pass that endpoint's `run`. The engine
    /// serves one connection, so it is ended and started again. A run that is not the current
    /// one is ignored.
    pub fn connection_lost(&self, run: u64) {
        let _ = self.events.send(Event::Lost(run));
    }

    /// Returns a lightweight, non-owning callback that forwards `connection_lost(run)` to this
    /// supervisor without extending its lifetime.
    pub fn lost_notifier(&self) -> Arc<dyn Fn(u64) + Send + Sync> {
        let events = self.events.clone();
        Arc::new(move |run| {
            let _ = events.send(Event::Lost(run));
        })
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        let _ = self.events.send(Event::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn supervise(
    config: &Config,
    clock: &dyn Clock,
    inbox: &Receiver<Event>,
    events: &Sender<Event>,
    shared: &Shared,
) {
    let mut policy = Policy::default();
    for run in 1u64.. {
        shared.set(EngineState::Starting);
        let began = clock.now();
        let outcome = attempt(config, inbox, events, shared, run).unwrap_or_else(|o| o);
        let reason = match outcome {
            Outcome::Stop => {
                return shared.set(stopped(
                    "The engine was stopped because the app is closing.",
                ))
            }
            Outcome::Fatal(reason) => return shared.set(stopped(&reason)),
            Outcome::Exited(reason) => reason,
        };
        match policy.after_exit(clock.now().saturating_sub(began)) {
            Decision::GiveUp { failures } => {
                return shared.set(stopped(&format!(
                    "The engine stopped {failures} times in a row and is not being restarted. Close and reopen the app to try again. Last: {reason}."
                )))
            }
            Decision::Retry(retry_in) => {
                shared.set(EngineState::Restarting { retry_in, reason });
                if matches!(clock.wait(inbox, retry_in), Some(Event::Stop)) {
                    return shared.set(stopped("The engine was stopped because the app is closing."));
                }
            }
        }
    }
}

fn fatal(what: &str, err: impl std::fmt::Display) -> Outcome {
    Outcome::Fatal(format!("{what}: {err}"))
}

fn stopped(reason: &str) -> EngineState {
    EngineState::Stopped {
        reason: reason.to_owned(),
    }
}

/// One start of the engine and everything until it ends. A new token each time.
fn attempt(
    config: &Config,
    inbox: &Receiver<Event>,
    events: &Sender<Event>,
    shared: &Shared,
    run: u64,
) -> Result<Outcome, Outcome> {
    let fail = |err: std::io::Error| fatal("The engine could not be started", err);
    match probe_version(config).map_err(fail)? {
        Probe::Match => {}
        Probe::Refused(reason) => return Err(Outcome::Fatal(reason)),
        Probe::NoAnswer(reason) => return Ok(Outcome::Exited(reason)),
    }
    let token = Token::generate().map_err(fail)?;
    let mut running = start(config, &token, run, events).map_err(fail)?;
    let deadline = Instant::now() + config.ready_deadline;
    let port = loop {
        match inbox.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Event::Ready(from, port)) if from == run => break port,
            Ok(Event::Closed(from)) if from == run => {
                let how = running.reap();
                return Ok(Outcome::Exited(format!(
                    "The engine stopped before it was ready ({how})"
                )));
            }
            Ok(Event::Stop) => {
                running.stop(config.grace);
                return Ok(Outcome::Stop);
            }
            Ok(_) => {}
            Err(_) => {
                running.reap();
                return Ok(Outcome::Exited(format!(
                    "The engine did not report its address within {}",
                    span(config.ready_deadline)
                )));
            }
        }
    };
    shared.set(EngineState::Running(Endpoint {
        addr: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        token,
        run,
    }));
    loop {
        match inbox.recv_timeout(POLL) {
            Ok(Event::Closed(from)) if from == run => return Ok(unexpected(&mut running)),
            Err(_) if running.ended() => return Ok(unexpected(&mut running)),
            Ok(Event::Lost(from)) if from == run => {
                // The engine serves one connection and stops by itself when it ends: let it.
                running.stop(config.grace);
                return Ok(Outcome::Exited(
                    "The connection to the engine was lost".to_owned(),
                ));
            }
            Ok(Event::Stop) => {
                running.stop(config.grace);
                return Ok(Outcome::Stop);
            }
            _ => {}
        }
    }
}

fn unexpected(running: &mut Running) -> Outcome {
    Outcome::Exited(format!(
        "The engine stopped unexpectedly ({})",
        running.reap()
    ))
}
