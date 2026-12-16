//! Coordination between independent CLI, app and gateway schedulers.
//! Lock the local map before the store. Never wait for a run lease under either.
use super::{is_valid_context_job_ref, CronError, CronJob, JobPersistence};
use hermes_core::sync::MutexExt;
use std::collections::{HashMap, HashSet};
use std::fs::{File, TryLockError};
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard};

pub(super) type Running = Arc<StdMutex<HashSet<String>>>;
type Jobs = HashMap<String, CronJob>;

pub(super) struct Snapshot<'a> {
    jobs: MutexGuard<'a, Jobs>,
    _store: Option<File>,
}

impl Deref for Snapshot<'_> {
    type Target = Jobs;
    fn deref(&self) -> &Jobs {
        &self.jobs
    }
}
impl DerefMut for Snapshot<'_> {
    fn deref_mut(&mut self) -> &mut Jobs {
        &mut self.jobs
    }
}

fn storage_error(e: impl std::fmt::Display) -> CronError {
    CronError::Persistence(e.to_string())
}

async fn open_lock(path: &Path) -> Result<File, CronError> {
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .await
        .map_err(storage_error)?;
    Ok(file.into_std().await)
}

// Contention is expected. Any other OS error must stop the operation.
fn lock_acquired(result: Result<(), TryLockError>) -> Result<bool, CronError> {
    match result {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(err)) => Err(storage_error(err)),
    }
}

async fn lock_file(dir: &Path, name: &str) -> Result<File, CronError> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(storage_error)?;
    let file = open_lock(&dir.join(name)).await?;
    while !lock_acquired(file.try_lock())? {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(file)
}

pub(super) async fn store_lock(
    store: &dyn JobPersistence,
    name: &str,
) -> Result<Option<File>, CronError> {
    let Some(dir) = store.coordination_dir() else {
        return Ok(None);
    };
    lock_file(&dir, name).await.map(Some)
}

pub(super) async fn save_revision(
    store: &dyn JobPersistence,
    job: &mut CronJob,
) -> Result<(), CronError> {
    job.revision = job
        .revision
        .checked_add(1)
        .ok_or_else(|| storage_error("job revision overflow"))?;
    store.save_job(job).await.map_err(storage_error)
}

pub(super) async fn snapshot<'a>(
    jobs: &'a Mutex<Jobs>,
    store: &dyn JobPersistence,
    load: bool,
) -> Result<Snapshot<'a>, CronError> {
    let mut jobs = jobs.lock().await;
    // Only the short storage transaction has a deadline. A provider waiting
    // behind a slow reconcile must still apply the latest durable snapshot.
    let lock = tokio::time::timeout(Duration::from_secs(10), store_lock(store, "store.lock"))
        .await
        .map_err(|_| storage_error("timed out waiting for cron store.lock"))??;
    if load || lock.is_some() {
        let records = store.load_jobs().await.map_err(storage_error)?;
        *jobs = records.into_iter().map(|j| (j.id.clone(), j)).collect();
    }
    Ok(Snapshot { jobs, _store: lock })
}

/// Both the local reservation and the OS lock follow the execution future, even on cancellation.
pub(super) struct RunLease {
    running: Running,
    id: String,
    _file: Option<File>,
}

impl Drop for RunLease {
    fn drop(&mut self) {
        self.running.lock_or_recover().remove(&self.id);
    }
}

impl RunLease {
    pub(super) async fn claim(
        running: &Running,
        store: &dyn JobPersistence,
        id: &str,
    ) -> Result<Option<Self>, CronError> {
        let file = if let Some(dir) = store.coordination_dir() {
            if !is_valid_context_job_ref(id) {
                return Err(CronError::InvalidJob("invalid cron job identifier".into()));
            }
            let file = open_lock(&dir.join(format!("job-{id}.lock"))).await?;
            if !lock_acquired(file.try_lock())? {
                return Ok(None);
            }
            Some(file)
        } else {
            None
        };
        if !running.lock_or_recover().insert(id.to_owned()) {
            return Ok(None);
        }
        Ok(Some(Self {
            running: running.clone(),
            id: id.to_owned(),
            _file: file,
        }))
    }

    pub(super) async fn scheduled(
        running: &Running,
        store: &dyn JobPersistence,
        job: &mut CronJob,
    ) -> Result<Option<Self>, CronError> {
        let Some(lease) = Self::claim(running, store, &job.id).await? else {
            return Ok(None);
        };
        if lease._file.is_some() {
            // A free lease plus a persisted claim means the last process stopped
            // before recording the result. Do not repeat a possible external effect.
            let mut next = job.clone();
            let interrupted = next
                .scheduled_claim
                .is_some_and(|due| Some(due) == next.next_run);
            if interrupted {
                // Recovery needs this claim to distinguish a later edit from the failed run.
                next.mark_failed();
            } else {
                // A changed next_run denotes a separately scheduled occurrence.
                next.scheduled_claim = Some(next.next_run.ok_or_else(|| {
                    CronError::InvalidJob("scheduled job has no next run".into())
                })?);
            }
            save_revision(store, &mut next).await?;
            *job = next;
            if interrupted {
                tracing::warn!(job_id=%job.id, "interrupted scheduled run needs manual review");
                return Ok(None);
            }
        }
        Ok(Some(lease))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filesystem_failure_is_not_reported_as_a_busy_lease() {
        let err = std::io::Error::other("lock unavailable");
        assert!(matches!(
            lock_acquired(Err(TryLockError::Error(err))),
            Err(CronError::Persistence(message)) if message == "lock unavailable"
        ));
    }

    #[test]
    fn run_lease_drop_releases_running_reservation() {
        let running: Running = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        running.lock().unwrap().insert("job-drop".into());
        {
            let _lease = RunLease {
                running: Arc::clone(&running),
                id: "job-drop".into(),
                _file: None,
            };
        }
        assert!(!running.lock().unwrap().contains("job-drop"));
    }
}
