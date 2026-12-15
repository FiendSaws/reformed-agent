use super::*;

#[derive(Default)]
pub(super) struct RecoverPassOutcome {
    sent: usize,
    pub(super) write_failed: bool,
}

pub(super) fn should_send_after_attempt(
    attempt: crate::reply_recovery::AttemptOutcome,
    session_key: &str,
    out: &mut RecoverPassOutcome,
) -> bool {
    match attempt {
        crate::reply_recovery::AttemptOutcome::Reserved => true,
        crate::reply_recovery::AttemptOutcome::Exhausted => {
            warn!(
                session = %session_key,
                "dropping a recovered reply after {} recorded attempts",
                crate::reply_recovery::MAX_SEND_ATTEMPTS
            );
            false
        }
        crate::reply_recovery::AttemptOutcome::Missing => false,
        crate::reply_recovery::AttemptOutcome::WriteFailed => {
            warn!(
                session = %session_key,
                "skipping recovered reply: could not persist attempt count"
            );
            out.write_failed = true;
            false
        }
    }
}

impl Gateway {
    fn reply_records_dir(&self) -> Option<PathBuf> {
        self.reply_records.get().map(|(dir, _)| dir.clone())
    }

    pub(super) async fn has_unresolved_reply_recovery(&self, session_key: &str) -> bool {
        let Some(dir) = self.reply_records_dir() else {
            return false;
        };
        let key = session_key.to_string();
        tokio::task::spawn_blocking(move || {
            crate::reply_recovery::has_pending_for_session(&dir, &key)
        })
        .await
        .unwrap_or(true)
    }

    /// Keep a record of each turn in flight under `hermes_home`, so a
    /// restart can send what it would otherwise lose (see
    /// [`crate::reply_recovery`]). Off until called; the first call wins.
    /// Call before any adapter routes a turn: it takes over the records
    /// that stopped processes left; `process_alive` tells which writers
    /// still run.
    pub fn enable_reply_recovery(
        &self,
        hermes_home: &std::path::Path,
        process_alive: fn(u32) -> bool,
    ) {
        let dir = crate::reply_recovery::records_dir(hermes_home);
        if self.reply_records.set((dir.clone(), process_alive)).is_ok() {
            let moved = crate::reply_recovery::take_over(&dir, process_alive);
            if moved > 0 {
                tracing::info!(moved, "taking over replies a gateway restart cut off");
            }
        }
    }

    pub(super) async fn reply_begin(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
        fence: Option<SessionFenceLease>,
    ) -> Result<Option<PathBuf>, GatewayError> {
        let Some(dir) = self.reply_records_dir() else {
            return Ok(None);
        };
        let record = crate::reply_recovery::PendingReply {
            session_key: session_key.to_string(),
            platform: incoming.platform.clone(),
            chat_id: incoming.chat_id.clone(),
            thread_id: Self::reply_thread_id(incoming).map(str::to_string),
            process: crate::reply_recovery::this_process(),
            reply: None,
            attempts: 0,
        };
        let path = tokio::task::spawn_blocking(move || {
            let _fence = fence;
            crate::reply_recovery::write(&dir, &record)
        })
        .await
        .map_err(|e| GatewayError::Platform(format!("reply recovery task failed: {e}")))?;
        path.map(Some)
            .ok_or_else(|| GatewayError::Platform("failed to persist reply recovery record".into()))
    }

    #[cfg(test)]
    pub(super) async fn reply_begin_send(
        &self,
        pending: Option<&PathBuf>,
        reply: &str,
    ) -> Result<(), GatewayError> {
        self.reply_begin_send_fenced(pending, reply, None).await
    }

    pub(super) async fn reply_begin_send_fenced(
        &self,
        pending: Option<&PathBuf>,
        reply: &str,
        fence: Option<SessionFenceLease>,
    ) -> Result<(), GatewayError> {
        let Some(dir) = self.reply_records_dir() else {
            return Ok(());
        };
        let Some(path) = pending.cloned() else {
            return Err(GatewayError::Platform(
                "missing reply recovery record for enabled gateway turn".into(),
            ));
        };
        let reply = reply.to_string();
        let reserved = tokio::task::spawn_blocking(move || {
            let _fence = fence;
            crate::reply_recovery::begin_send(&dir, &path, &reply)
        })
        .await
        .map_err(|e| GatewayError::Platform(format!("reply recovery task failed: {e}")))?;
        if !reserved {
            return Err(GatewayError::Platform(
                "failed to reserve reply recovery send attempt".into(),
            ));
        }
        Ok(())
    }

    pub(super) async fn reply_finish(
        &self,
        pending: Option<PathBuf>,
        fence: Option<SessionFenceLease>,
    ) {
        let (Some(dir), Some(path)) = (self.reply_records_dir(), pending) else {
            return;
        };
        let _ = tokio::task::spawn_blocking(move || {
            let _fence = fence;
            crate::reply_recovery::finish(&dir, &path);
        })
        .await;
    }

    async fn recover_pending_replies_outcome(&self) -> RecoverPassOutcome {
        let Some(dir) = self.reply_records_dir() else {
            return RecoverPassOutcome::default();
        };
        let dir_list = dir.clone();
        let records =
            tokio::task::spawn_blocking(move || crate::reply_recovery::recovering(&dir_list))
                .await
                .unwrap_or_default();
        let mut out = RecoverPassOutcome::default();
        for (path, record) in records {
            let dir_count = dir.clone();
            let path_count = path.clone();
            let fallback = record.clone();
            let mut record_for_attempt = record;
            let (attempt, updated) = tokio::task::spawn_blocking(move || {
                let attempt = crate::reply_recovery::count_attempt(
                    &dir_count,
                    &path_count,
                    &mut record_for_attempt,
                );
                (attempt, record_for_attempt)
            })
            .await
            .unwrap_or((crate::reply_recovery::AttemptOutcome::WriteFailed, fallback));
            if !should_send_after_attempt(attempt, &updated.session_key, &mut out) {
                continue;
            }
            match self
                .send_notify_message_threaded(
                    &updated.platform,
                    &updated.chat_id,
                    &updated.recovery_text(),
                    None,
                    updated.thread_id.as_deref(),
                )
                .await
            {
                Ok(()) => {
                    let dir_done = dir.clone();
                    let path_done = path.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        crate::reply_recovery::mark_delivered(&dir_done, &path_done);
                    })
                    .await;
                    out.sent += 1;
                }
                Err(e) => warn!(
                    session = %updated.session_key,
                    attempt = updated.attempts,
                    "recovered reply not sent: {e}"
                ),
            }
        }
        out
    }

    /// After a restart: send each taken-over reply an earlier process
    /// answered but did not send, and a notice for each turn it cut off.
    /// One pass; returns the number sent. Call once the adapters have
    /// started.
    pub async fn recover_pending_replies(&self) -> usize {
        self.recover_pending_replies_outcome().await.sent
    }

    /// [`Self::recover_pending_replies`], then again every `retry_after`
    /// whilst taken-over records or records held by another running process
    /// remain; each record stops at its own attempt cap. Stops cleanly on
    /// unrecoverable storage errors.
    pub async fn recover_pending_replies_with_retries(
        &self,
        retry_after: std::time::Duration,
    ) -> usize {
        let Some((dir, alive)) = self.reply_records.get().cloned() else {
            return 0;
        };
        let mut sent = 0;
        loop {
            let dir_take = dir.clone();
            let takeover = tokio::task::spawn_blocking(move || {
                crate::reply_recovery::take_over_report(&dir_take, alive)
            })
            .await
            .unwrap_or(crate::reply_recovery::TakeOverReport {
                moved: 0,
                unmovable_stopped: true,
            });
            let pass = self.recover_pending_replies_outcome().await;
            sent += pass.sent;
            let io_blocked = pass.write_failed || takeover.unmovable_stopped;
            if io_blocked && pass.sent == 0 && takeover.moved == 0 {
                warn!("stopping reply recovery retries after unrecoverable storage error");
                break;
            }
            let dir_left = dir.clone();
            let left = tokio::task::spawn_blocking(move || {
                crate::reply_recovery::pending_count(&dir_left)
            })
            .await
            .unwrap_or(0);
            if left == 0 {
                break;
            }
            tokio::time::sleep(retry_after).await;
        }
        sent
    }
}
