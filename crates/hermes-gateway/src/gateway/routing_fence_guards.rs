use super::*;

pub(super) struct ApprovalGrantCleanup {
    pub(super) session_manager: Arc<SessionManager>,
    pub(super) generation: SessionGeneration,
    pub(super) grant_cutoff: std::time::Instant,
}

pub(super) struct CancelledTurnCleanup {
    pub(super) busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
    pub(super) session_key: String,
    pub(super) active_cleared: bool,
    pub(super) approval: Option<ApprovalGrantCleanup>,
    pub(super) permit: Option<SessionFencePermit>,
}

impl CancelledTurnCleanup {
    pub(super) async fn run(self) {
        if !self.active_cleared {
            let mut busy = self.busy_sessions.write().await;
            busy.complete_active(&self.session_key, ProcessingOutcome::Cancelled);
        }
        if let Some(cleanup) = self.approval {
            cleanup
                .session_manager
                .with_current_generation(&self.session_key, Some(cleanup.generation), || {
                    hermes_tools::gateway_approval::end_turn(
                        &self.session_key,
                        cleanup.grant_cutoff,
                    );
                })
                .await;
        }
        drop(self.permit);
    }
}

/// RAII guard that clears active turn state, revokes any unused approval grant,
/// and releases the fence permit if a caller cancels `route_message` mid-turn.
pub(super) struct ActiveTurnGuard {
    busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
    session_key: String,
    permit: Option<SessionFencePermit>,
    approval_cleanup: Option<ApprovalGrantCleanup>,
    active: bool,
}

impl ActiveTurnGuard {
    pub(super) fn new(
        busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
        session_key: String,
        permit: SessionFencePermit,
    ) -> Self {
        Self {
            busy_sessions,
            session_key,
            permit: Some(permit),
            approval_cleanup: None,
            active: true,
        }
    }

    pub(super) fn permit_lease(&self) -> SessionFenceLease {
        self.permit
            .as_ref()
            .expect("active turn guard holds permit until completion")
            .lease()
    }

    pub(super) fn mark_approval_granted(
        &mut self,
        session_manager: Arc<SessionManager>,
        generation: SessionGeneration,
    ) {
        self.approval_cleanup = Some(ApprovalGrantCleanup {
            session_manager,
            generation,
            grant_cutoff: std::time::Instant::now(),
        });
    }

    pub(super) fn clear_approval_grant(&mut self) {
        self.approval_cleanup = None;
    }

    pub(super) async fn complete(mut self, outcome: ProcessingOutcome) -> SessionFencePermit {
        let mut busy = self.busy_sessions.write().await;
        busy.complete_active(&self.session_key, outcome);
        self.active = false;
        self.approval_cleanup = None;
        self.permit
            .take()
            .expect("active turn guard holds permit until completion")
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let permit = self.permit.take();
        let approval = self.approval_cleanup.take();
        let (active_cleared, pending_approval) =
            if let Ok(mut busy) = self.busy_sessions.try_write() {
                busy.complete_active(&self.session_key, ProcessingOutcome::Cancelled);
                let pending = approval.filter(|cleanup| {
                    cleanup
                        .session_manager
                        .try_with_current_generation(&self.session_key, &cleanup.generation, || {
                            hermes_tools::gateway_approval::end_turn(
                                &self.session_key,
                                cleanup.grant_cutoff,
                            );
                        })
                        .is_err()
                });
                (true, pending)
            } else {
                (false, approval)
            };
        if active_cleared && pending_approval.is_none() {
            drop(permit);
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let cleanup = CancelledTurnCleanup {
                busy_sessions: Arc::clone(&self.busy_sessions),
                session_key: self.session_key.clone(),
                active_cleared,
                approval: pending_approval,
                permit,
            };
            handle.spawn(cleanup.run());
        }
    }
}

/// RAII guard that releases an uncommitted replay-head reservation on task
/// cancellation without popping the message from `pending`.
pub(super) struct PendingHeadGuard {
    busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
    session_key: String,
    token: u64,
    origin_generation: Option<SessionGeneration>,
    armed: bool,
}

impl PendingHeadGuard {
    pub(super) fn new(
        busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
        session_key: String,
        token: u64,
        origin_generation: Option<SessionGeneration>,
    ) -> Self {
        Self {
            busy_sessions,
            session_key,
            token,
            origin_generation,
            armed: true,
        }
    }

    pub(super) fn token(&self) -> u64 {
        self.token
    }

    pub(super) fn origin_generation(&self) -> Option<&SessionGeneration> {
        self.origin_generation.as_ref()
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }

    pub(super) async fn consume(mut self) {
        let mut busy = self.busy_sessions.write().await;
        let _ = busy.consume_reserved_head(&self.session_key, self.token);
        self.armed = false;
    }
}

impl Drop for PendingHeadGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(mut busy) = self.busy_sessions.try_write() {
            let _ = busy.release_reserved_head(&self.session_key, self.token);
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let busy_sessions = Arc::clone(&self.busy_sessions);
            let session_key = self.session_key.clone();
            let token = self.token;
            handle.spawn(async move {
                let mut busy = busy_sessions.write().await;
                let _ = busy.release_reserved_head(&session_key, token);
            });
        }
    }
}

/// Per-task drain state; field order ensures `active_reservation` releases before
/// `owned_permit` drops on task cancellation.
pub(super) struct DrainState {
    pub(super) active_reservation: Option<PendingHeadGuard>,
    pub(super) owned_permit: Option<SessionFencePermit>,
}

pub(super) struct ReservedReplay {
    pub(super) incoming: IncomingMessage,
    pub(super) sender: IncomingSender,
    pub(super) guard: PendingHeadGuard,
}

pub(super) enum RouteStep {
    Done,
    SwapReplay(ReservedReplay),
    CompletedTurn { error: Option<GatewayError> },
}

pub(super) enum ClaimedTurn {
    Handled,
    SwapReplay(ReservedReplay),
    Active(ActiveTurnGuard),
}

#[derive(Clone, Copy)]
pub(super) struct TurnClaimRequest<'a> {
    pub(super) incoming: &'a IncomingMessage,
    pub(super) session_key: &'a str,
    pub(super) turn_text: &'a str,
    pub(super) sender: IncomingSender,
    pub(super) approval_request_id: Option<u64>,
}

#[derive(Clone, Copy)]
pub(super) struct ApprovalTurnRequest<'a> {
    pub(super) incoming: &'a IncomingMessage,
    pub(super) session_key: &'a str,
    pub(super) generation: &'a SessionGeneration,
    pub(super) expected_request_id: u64,
}
