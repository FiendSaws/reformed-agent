//! Durable subagent continuation records, independent resource budgets and
//! monotonic execution-authority revalidation on resume (`V1-3B`).

use std::path::{Path, PathBuf};

use hermes_core::authority::{ExecutionAuthority, ExecutionOrigin};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::DEFAULT_SUB_AGENT_TIMEOUT_SECS;

#[path = "continuation_cancel.rs"]
mod continuation_cancel;
pub use continuation_cancel::{
    supersede_continuations_for_session, supersede_continuations_for_session_report,
    SessionCancellationReport,
};

#[cfg(test)]
#[path = "continuation_tests.rs"]
mod tests;

/// Schema version for persisted subagent continuation records.
pub const CONTINUATION_SCHEMA_VERSION: u32 = 1;

/// Iteration policy for delegated subagents.
///
/// `Unlimited` is the default iteration policy, NOT unlimited resource authority:
/// wall-clock, token, spend, concurrency, depth, cancellation and execution
/// authority controls remain independently enforced.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IterationPolicy {
    #[default]
    Unlimited,
    Bounded(u32),
}

impl IterationPolicy {
    pub fn try_bounded(max_iterations: u32) -> Result<Self, SubAgentResumeError> {
        if max_iterations == 0 {
            return Err(SubAgentResumeError::InvalidBudget(
                "bounded iteration limit must be >= 1".into(),
            ));
        }
        Ok(Self::Bounded(max_iterations))
    }
}

/// Independent resource containment controls enforced alongside iteration policy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubAgentExecutionBudget {
    #[serde(default)]
    pub iteration_policy: IterationPolicy,
    pub max_wall_clock_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_spend_usd: Option<f64>,
    pub max_concurrency: usize,
    pub max_depth: u32,
}

impl Default for SubAgentExecutionBudget {
    fn default() -> Self {
        Self {
            iteration_policy: IterationPolicy::Unlimited,
            max_wall_clock_secs: DEFAULT_SUB_AGENT_TIMEOUT_SECS,
            max_total_tokens: None,
            max_spend_usd: None,
            max_concurrency: 4,
            max_depth: 4,
        }
    }
}

/// Observed resource consumption for a subagent task.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SubAgentBudgetUsage {
    pub iterations_completed: u32,
    pub elapsed_secs: u64,
    pub total_tokens: u64,
    pub spend_usd: f64,
    pub active_children: usize,
    pub depth: u32,
}

impl SubAgentBudgetUsage {
    /// Rejects negative, NaN or infinite observed spend regardless of whether a spend cap is set.
    pub fn validate(&self) -> Result<(), SubAgentResumeError> {
        if !self.spend_usd.is_finite() || self.spend_usd < 0.0 {
            return Err(SubAgentResumeError::InvalidBudget(
                "observed spend_usd must be finite and >= 0.0".into(),
            ));
        }
        Ok(())
    }
}

/// Typed budget exhaustion reasons.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum SubAgentBudgetViolation {
    #[error("subagent iteration limit reached ({completed}/{limit})")]
    IterationsExhausted { completed: u32, limit: u32 },
    #[error("subagent wall-clock limit reached ({elapsed_secs}s/{limit_secs}s)")]
    WallClockExhausted { elapsed_secs: u64, limit_secs: u64 },
    #[error("subagent token budget reached ({used}/{limit})")]
    TokensExhausted { used: u64, limit: u64 },
    #[error("invalid observed subagent spend (${used})")]
    InvalidSpend { used: f64 },
    #[error("subagent spend budget reached (${used:.4}/${limit:.4})")]
    SpendExhausted { used: f64, limit: f64 },
    #[error("subagent concurrency limit reached ({active}/{limit})")]
    ConcurrencyExhausted { active: usize, limit: usize },
    #[error("subagent depth limit reached ({depth}/{limit})")]
    DepthExceeded { depth: u32, limit: u32 },
}

impl SubAgentExecutionBudget {
    /// Validates budget invariants before persisting or enforcing.
    pub fn validate(&self) -> Result<(), SubAgentResumeError> {
        if let IterationPolicy::Bounded(0) = self.iteration_policy {
            return Err(SubAgentResumeError::InvalidBudget(
                "bounded iteration limit must be >= 1".into(),
            ));
        }
        if self.max_wall_clock_secs == 0 {
            return Err(SubAgentResumeError::InvalidBudget(
                "max_wall_clock_secs must be >= 1".into(),
            ));
        }
        if self.max_concurrency == 0 || self.max_depth == 0 {
            return Err(SubAgentResumeError::InvalidBudget(
                "max_concurrency and max_depth must be >= 1".into(),
            ));
        }
        if let Some(usd) = self.max_spend_usd {
            if !usd.is_finite() || usd < 0.0 {
                return Err(SubAgentResumeError::InvalidBudget(
                    "max_spend_usd must be finite and >= 0.0".into(),
                ));
            }
        }
        Ok(())
    }

    /// Evaluates all independent containment controls against `usage`.
    pub fn check_usage(&self, usage: &SubAgentBudgetUsage) -> Result<(), SubAgentBudgetViolation> {
        if let IterationPolicy::Bounded(limit) = self.iteration_policy {
            if usage.iterations_completed >= limit {
                return Err(SubAgentBudgetViolation::IterationsExhausted {
                    completed: usage.iterations_completed,
                    limit,
                });
            }
        }
        if usage.elapsed_secs >= self.max_wall_clock_secs {
            return Err(SubAgentBudgetViolation::WallClockExhausted {
                elapsed_secs: usage.elapsed_secs,
                limit_secs: self.max_wall_clock_secs,
            });
        }
        if let Some(limit) = self.max_total_tokens {
            if usage.total_tokens >= limit {
                return Err(SubAgentBudgetViolation::TokensExhausted {
                    used: usage.total_tokens,
                    limit,
                });
            }
        }
        if !usage.spend_usd.is_finite() || usage.spend_usd < 0.0 {
            return Err(SubAgentBudgetViolation::InvalidSpend {
                used: usage.spend_usd,
            });
        }
        if let Some(limit) = self.max_spend_usd {
            if usage.spend_usd >= limit {
                return Err(SubAgentBudgetViolation::SpendExhausted {
                    used: usage.spend_usd,
                    limit,
                });
            }
        }
        if usage.active_children > self.max_concurrency {
            return Err(SubAgentBudgetViolation::ConcurrencyExhausted {
                active: usage.active_children,
                limit: self.max_concurrency,
            });
        }
        if usage.depth > self.max_depth {
            return Err(SubAgentBudgetViolation::DepthExceeded {
                depth: usage.depth,
                limit: self.max_depth,
            });
        }
        Ok(())
    }

    /// Admission check before spawning another child subagent (`>= max_concurrency` denied).
    pub fn check_child_admission(
        &self,
        current_active_children: usize,
    ) -> Result<(), SubAgentBudgetViolation> {
        if current_active_children >= self.max_concurrency {
            return Err(SubAgentBudgetViolation::ConcurrencyExhausted {
                active: current_active_children,
                limit: self.max_concurrency,
            });
        }
        Ok(())
    }
}

/// Durable continuation state persisted for a paused or interrupted subagent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubAgentContinuationRecord {
    pub schema_version: u32,
    pub sub_agent_id: String,
    pub parent_session_id: String,
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_root: Option<PathBuf>,
    pub origin_authority: ExecutionAuthority,
    pub budget: SubAgentExecutionBudget,
    pub usage: SubAgentBudgetUsage,
    pub awaiting_approval: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_non_idempotent_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled_reason: Option<String>,
    #[serde(with = "hermes_core::time::serde_utc")]
    pub paused_at: Timestamp,
}

/// Validated resume plan with monotonically intersected execution authority
/// and the updated continuation record carrying the narrowed authority ceiling.
#[derive(Debug, Clone, PartialEq)]
pub struct ResumedSubAgentPlan {
    pub sub_agent_id: String,
    pub effective_authority: ExecutionAuthority,
    pub updated_usage: SubAgentBudgetUsage,
    pub remaining_wall_clock_secs: u64,
    pub updated_record: SubAgentContinuationRecord,
}

/// Typed failures when persisting, loading or revalidating subagent continuation.
#[derive(Debug, Error)]
pub enum SubAgentResumeError {
    #[error("invalid subagent identifier: {0}")]
    InvalidSubAgentId(String),
    #[error("continuation record identity mismatch (expected '{expected}', found '{found}')")]
    IdentityMismatch { expected: String, found: String },
    #[error("unsupported continuation schema version: {0}")]
    UnsupportedSchemaVersion(u32),
    #[error("invalid subagent budget: {0}")]
    InvalidBudget(String),
    #[error("subagent was awaiting explicit approval before shutdown and cannot auto-resume")]
    AwaitingApproval,
    #[error("subagent was interrupted mid non-idempotent tool '{tool}'; explicit operator acknowledgement required")]
    NonIdempotentInterrupted { tool: String },
    #[error("resume profile does not match originating subagent profile")]
    ProfileMismatch,
    #[error("resume principal does not match originating subagent principal")]
    PrincipalMismatch,
    #[error("clock moved backward relative to continuation pause timestamp")]
    ClockRollback,
    #[error("subagent budget exhausted: {0}")]
    BudgetExhausted(#[from] SubAgentBudgetViolation),
    #[error("continuation storage error: {0}")]
    Storage(String),
    #[error("continuation '{0}' is currently locked by another resume operation")]
    Busy(String),
    #[error("subagent continuation was cancelled: {reason}")]
    Cancelled { reason: String },
}

/// Validates a safe single-segment continuation identifier (`[A-Za-z0-9._-]{1,64}`).
pub fn validate_sub_agent_id(raw: &str) -> Result<&str, SubAgentResumeError> {
    if raw.is_empty()
        || raw.len() > 64
        || raw.starts_with('.')
        || raw.contains("..")
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(SubAgentResumeError::InvalidSubAgentId(raw.to_owned()));
    }
    Ok(raw)
}

fn continuation_dir(hermes_home: &Path) -> PathBuf {
    hermes_home.join("subagents").join("continuations")
}

fn continuation_path(
    hermes_home: &Path,
    sub_agent_id: &str,
) -> Result<PathBuf, SubAgentResumeError> {
    let valid = validate_sub_agent_id(sub_agent_id)?;
    Ok(continuation_dir(hermes_home).join(format!("{valid}.json")))
}

/// Atomically writes `record` into an owner-only continuation directory.
pub fn save_continuation(
    hermes_home: &Path,
    record: &SubAgentContinuationRecord,
) -> Result<PathBuf, SubAgentResumeError> {
    if record.schema_version != CONTINUATION_SCHEMA_VERSION {
        return Err(SubAgentResumeError::UnsupportedSchemaVersion(
            record.schema_version,
        ));
    }
    record.budget.validate()?;
    record.usage.validate()?;
    let path = continuation_path(hermes_home, &record.sub_agent_id)?;
    let record = continuation_cancel::preserve_existing_cancellation(&path, record);
    hermes_config::create_dir_owner_only(&continuation_dir(hermes_home))
        .map_err(|e| SubAgentResumeError::Storage(e.to_string()))?;
    let body = serde_json::to_vec_pretty(record.as_ref())
        .map_err(|e| SubAgentResumeError::Storage(e.to_string()))?;
    hermes_config::atomic_write_owner_only(&path, &body)
        .map_err(|e| SubAgentResumeError::Storage(e.to_string()))?;
    Ok(path)
}

/// Loads, identity-binds and validates a persisted continuation record.
pub fn load_continuation(
    hermes_home: &Path,
    sub_agent_id: &str,
) -> Result<SubAgentContinuationRecord, SubAgentResumeError> {
    let path = continuation_path(hermes_home, sub_agent_id)?;
    let body = std::fs::read(&path).map_err(|e| SubAgentResumeError::Storage(e.to_string()))?;
    let record: SubAgentContinuationRecord =
        serde_json::from_slice(&body).map_err(|e| SubAgentResumeError::Storage(e.to_string()))?;
    if record.schema_version != CONTINUATION_SCHEMA_VERSION {
        return Err(SubAgentResumeError::UnsupportedSchemaVersion(
            record.schema_version,
        ));
    }
    validate_sub_agent_id(&record.sub_agent_id)?;
    if record.sub_agent_id != sub_agent_id {
        return Err(SubAgentResumeError::IdentityMismatch {
            expected: sub_agent_id.to_owned(),
            found: record.sub_agent_id,
        });
    }
    record.budget.validate()?;
    record.usage.validate()?;
    Ok(record)
}

/// Removes a persisted continuation record if present.
pub fn remove_continuation(
    hermes_home: &Path,
    sub_agent_id: &str,
) -> Result<(), SubAgentResumeError> {
    let path = continuation_path(hermes_home, sub_agent_id)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(SubAgentResumeError::Storage(e.to_string())),
    }
}

/// Revalidates a persisted continuation record against `current_authority` and `now`,
/// monotonically intersecting authority so a resumed subagent can never acquire
/// privileges beyond either its originating authority or current permissions.
pub fn revalidate_subagent_resume(
    record: &SubAgentContinuationRecord,
    current_authority: &ExecutionAuthority,
    operator_acknowledged_non_idempotent: bool,
    now: Timestamp,
) -> Result<ResumedSubAgentPlan, SubAgentResumeError> {
    if record.schema_version != CONTINUATION_SCHEMA_VERSION {
        return Err(SubAgentResumeError::UnsupportedSchemaVersion(
            record.schema_version,
        ));
    }
    validate_sub_agent_id(&record.sub_agent_id)?;
    record.budget.validate()?;
    record.usage.validate()?;
    if let Some(ref reason) = record.cancelled_reason {
        return Err(SubAgentResumeError::Cancelled {
            reason: reason.clone(),
        });
    }
    if record.awaiting_approval {
        return Err(SubAgentResumeError::AwaitingApproval);
    }
    if let Some(ref tool) = record.pending_non_idempotent_tool {
        if !operator_acknowledged_non_idempotent {
            return Err(SubAgentResumeError::NonIdempotentInterrupted { tool: tool.clone() });
        }
    }
    if current_authority.profile_id() != record.origin_authority.profile_id() {
        return Err(SubAgentResumeError::ProfileMismatch);
    }
    if current_authority.principal() != record.origin_authority.principal() {
        return Err(SubAgentResumeError::PrincipalMismatch);
    }
    if now < record.paused_at {
        return Err(SubAgentResumeError::ClockRollback);
    }
    let elapsed_nanos = now.as_nanosecond() - record.paused_at.as_nanosecond();
    let delta_secs = ((elapsed_nanos + 999_999_999) / 1_000_000_000) as u64;

    let effective_authority = record
        .origin_authority
        .narrow_for_child(
            ExecutionOrigin::Subagent,
            current_authority.attendance(),
            current_authority.approval_policy(),
            current_authority.network_policy(),
        )
        .intersect_permissions(current_authority.permission_envelope());

    let mut updated_usage = record.usage.clone();
    updated_usage.elapsed_secs = updated_usage.elapsed_secs.saturating_add(delta_secs);
    record.budget.check_usage(&updated_usage)?;
    let remaining_wall_clock_secs = record
        .budget
        .max_wall_clock_secs
        .saturating_sub(updated_usage.elapsed_secs);

    let mut updated_record = record.clone();
    updated_record.origin_authority = effective_authority.clone();
    updated_record.usage = updated_usage.clone();
    updated_record.paused_at = now;
    updated_record.pending_non_idempotent_tool = None;

    Ok(ResumedSubAgentPlan {
        sub_agent_id: record.sub_agent_id.clone(),
        effective_authority,
        updated_usage,
        remaining_wall_clock_secs,
        updated_record,
    })
}

fn map_lock_err(sub_agent_id: &str, err: std::fs::TryLockError) -> SubAgentResumeError {
    match err {
        std::fs::TryLockError::WouldBlock => SubAgentResumeError::Busy(sub_agent_id.to_owned()),
        std::fs::TryLockError::Error(io) => SubAgentResumeError::Storage(io.to_string()),
    }
}

struct ContinuationLock {
    _file: std::fs::File,
}

impl ContinuationLock {
    fn acquire(hermes_home: &Path, sub_agent_id: &str) -> Result<Self, SubAgentResumeError> {
        let valid = validate_sub_agent_id(sub_agent_id)?;
        let dir = continuation_dir(hermes_home);
        hermes_config::create_dir_owner_only(&dir)
            .map_err(|e| SubAgentResumeError::Storage(e.to_string()))?;
        let path = dir.join(format!("{valid}.lock"));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| SubAgentResumeError::Storage(e.to_string()))?;
        file.try_lock().map_err(|e| map_lock_err(valid, e))?;
        Ok(Self { _file: file })
    }
}

/// Acquires an exclusive per-continuation lock file, loads, revalidates and
/// atomically persists the narrowed authority ceiling before releasing the lock
/// so concurrent resumptions cannot overwrite a narrowed ceiling with stale state.
pub fn revalidate_and_persist_resume(
    hermes_home: &Path,
    sub_agent_id: &str,
    current_authority: &ExecutionAuthority,
    operator_acknowledged_non_idempotent: bool,
    now: Timestamp,
) -> Result<ResumedSubAgentPlan, SubAgentResumeError> {
    let _lock = ContinuationLock::acquire(hermes_home, sub_agent_id)?;
    let record = load_continuation(hermes_home, sub_agent_id)?;
    let plan = revalidate_subagent_resume(
        &record,
        current_authority,
        operator_acknowledged_non_idempotent,
        now,
    )?;
    save_continuation(hermes_home, &plan.updated_record)?;
    Ok(plan)
}
