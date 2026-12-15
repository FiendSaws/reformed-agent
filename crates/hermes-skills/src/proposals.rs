//! Exact-revision reviewable skill proposals staged outside live discovery.
//!
//! V1 targets root-level skills (`<skills_root>/<skill_id>/SKILL.md`) and fails closed
//! if a categorised skill with the same ID (`<skills_root>/<category>/<skill_id>/SKILL.md`)
//! already exists. Pending proposals live in a separate staging directory (never inside the
//! live skills root), carry a byte-faithful unified diff regenerated and verified against
//! exact original and proposed bytes, and require a single-use [`ProposalApproval`]
//! bound to `(proposal_id, target_skill_id, original_sha256, proposed_sha256)`.
//! Promotion holds a globally exclusive OS-kernel mutation lock under
//! `<skills_root>/.skill-locks/<target_skill_id>.lock` (shared with `FileSkillStore`
//! `save`/`delete`), transitions the proposal durably to `Applying`, claims a globally
//! shared single-use consumption marker under `<skills_root>/.skill-locks/` before touching
//! the live skill, scans exact bytes with `SkillGuard`, atomically replaces the live
//! `SKILL.md` with handle-relative containment, and marks `Applied`.
//!
//! Trust-boundary assumption: `skills_root` and `staging_root` are owner-only directories
//! operated within a single owner's mount/PID namespace without untrusted same-UID writers.
//! On Unix, both directories (`uid == geteuid()`, `mode & 0o022 == 0`) and existing regular
//! files (`uid == geteuid()`, `mode & 0o022 == 0`, `nlink <= 1` to reject hard-linked aliases)
//! are actively verified on open and before atomic replacement. On Windows, directory and file
//! ownership/ACL protection are deployment assumptions rather than enforced invariants in this
//! implementation. If a crash occurs after the consumption marker is published but before the
//! `applied` marker is written, recovery transitions the proposal to
//! [`ProposalStatus::Indeterminate`] rather than guessing whether live `SKILL.md` was published.

use std::fs::File;
use std::path::PathBuf;

use hermes_core::types::Skill;

use crate::guard::{SkillGuard, MAX_SINGLE_SKILL_FILE_BYTES};

#[cfg(test)]
#[path = "proposals_edge_tests.rs"]
mod edge_tests;
#[path = "proposals_fs.rs"]
mod fs_ops;
#[path = "proposals_review.rs"]
mod review;
#[path = "proposals_rollback.rs"]
mod rollback;
#[cfg(test)]
#[path = "proposals_tests.rs"]
mod tests;
#[path = "proposals_types.rs"]
mod types;

pub use rollback::{RollbackResult, SkillRevisionSummary};

pub use review::{
    compute_proposal_revision_sha256, ProposalDetail, ProposalPage, ProposalSummary,
    DEFAULT_PROPOSAL_DIFF_MAX_BYTES, DEFAULT_PROPOSAL_PAGE_LIMIT, MAX_PROPOSAL_DIFF_MAX_BYTES,
    MAX_PROPOSAL_PAGE_LIMIT,
};

pub(crate) use fs_ops::acquire_skill_mutation_lock;
use fs_ops::{
    acquire_skill_mutation_lock_at, ensure_dir_durable, list_dir_entries_at, open_or_create_subdir,
    open_subdir_at, open_verified_dir_handle, read_optional_bounded_utf8_at,
    regular_file_exists_contained_at, write_atomic_no_replace_at,
    write_atomic_replace_contained_at, LOCKS_SUBDIR, MAX_PROPOSAL_RECORD_BYTES,
    MAX_STAGED_PROPOSAL_RECORD_BYTES,
};
pub(crate) use types::validate_id;
use types::{approval_consumption_key, sha256_hex};
pub use types::{
    build_unified_diff, PromotionResult, ProposalApproval, ProposalError, ProposalStatus,
    SkillProposal,
};

pub(crate) fn consumption_status(
    locks_dir: &File,
    proposal: &SkillProposal,
) -> Result<Option<ProposalStatus>, ProposalError> {
    let key = approval_consumption_key(
        &proposal.proposal_id,
        &proposal.target_skill_id,
        proposal.original_sha256.as_deref(),
        &proposal.proposed_sha256,
    );
    let marker_name = format!("consumed-{key}.used");
    if !regular_file_exists_contained_at(locks_dir, &[&marker_name])? {
        return Ok(None);
    }
    // Re-establish directory durability before relying on an observed consumption/applied marker
    // (covers single-link O_TMPFILE markers or a prior publish whose trailing sync_all failed).
    locks_dir.sync_all()?;
    let applied_name = format!("applied-{key}.done");
    if regular_file_exists_contained_at(locks_dir, &[&applied_name])? {
        Ok(Some(ProposalStatus::Applied))
    } else {
        Ok(Some(ProposalStatus::Indeterminate))
    }
}

fn verify_proposal_integrity(
    proposal: &SkillProposal,
    expected_id: &str,
) -> Result<(), ProposalError> {
    if proposal.proposal_id != expected_id || validate_id(&proposal.proposal_id)? != expected_id {
        return Err(ProposalError::ApprovalMismatch(format!(
            "persisted proposal_id '{}' does not exactly match canonical '{expected_id}'",
            proposal.proposal_id
        )));
    }
    let canon_target = validate_id(&proposal.target_skill_id)?;
    if proposal.target_skill_id != canon_target {
        return Err(ProposalError::ApprovalMismatch(format!(
            "persisted target_skill_id '{}' is not canonical",
            proposal.target_skill_id
        )));
    }
    if proposal.proposed_content.len() > MAX_SINGLE_SKILL_FILE_BYTES
        || proposal
            .original_content
            .as_ref()
            .is_some_and(|s| s.len() > MAX_SINGLE_SKILL_FILE_BYTES)
    {
        return Err(ProposalError::BudgetExceeded(
            "persisted SKILL.md content exceeds maximum byte size".into(),
        ));
    }
    let orig_sha = proposal
        .original_content
        .as_deref()
        .map(|s| sha256_hex(s.as_bytes()));
    if orig_sha != proposal.original_sha256 {
        return Err(ProposalError::ApprovalMismatch(
            "persisted original_content digest does not match original_sha256".into(),
        ));
    }
    let actual_sha = sha256_hex(proposal.proposed_content.as_bytes());
    if actual_sha != proposal.proposed_sha256 {
        return Err(ProposalError::ApprovalMismatch(
            "staged proposal content digest does not match proposed_sha256".into(),
        ));
    }
    let expected_diff = build_unified_diff(
        &canon_target,
        proposal.original_content.as_deref(),
        &proposal.proposed_content,
    );
    if proposal.unified_diff != expected_diff {
        return Err(ProposalError::ApprovalMismatch(
            "persisted unified_diff does not exactly match regenerated byte-faithful diff".into(),
        ));
    }
    Ok(())
}

pub(super) fn verify_loaded_identity(
    proposal: &SkillProposal,
    proposal_id: &str,
    target_skill_id: &str,
) -> Result<(), ProposalError> {
    if proposal.proposal_id != proposal_id || proposal.target_skill_id != target_skill_id {
        return Err(ProposalError::ApprovalMismatch(
            "persisted proposal identity is not canonical or mismatches lock target".into(),
        ));
    }
    Ok(())
}

/// Manages staged skill proposals outside live skill discovery and atomic exact-revision promotion.
pub struct SkillProposalStore {
    skills_root: PathBuf,
    skills_root_dir: File,
    staging_root_dir: File,
}

impl SkillProposalStore {
    /// Creates a store after verifying `staging_root` is completely outside `skills_root`
    /// and retaining verified open directory handles for the lifetime of the store.
    pub fn new(skills_root: PathBuf, staging_root: PathBuf) -> Result<Self, ProposalError> {
        ensure_dir_durable(Some(&skills_root))?;
        ensure_dir_durable(Some(&staging_root))?;
        let (skills_root_dir, skills_real) = open_verified_dir_handle(&skills_root)?;
        let (staging_root_dir, staging_real) = open_verified_dir_handle(&staging_root)?;
        if staging_real.starts_with(&skills_real) || skills_real.starts_with(&staging_real) {
            return Err(ProposalError::UnsafeStagingRoot(
                "staging_root must not overlap skills_root".into(),
            ));
        }
        Ok(Self {
            skills_root: skills_real,
            skills_root_dir,
            staging_root_dir,
        })
    }

    fn proposal_file_name(proposal_id: &str) -> String {
        format!("{proposal_id}.json")
    }

    fn load_proposal(&self, proposal_id: &str) -> Result<SkillProposal, ProposalError> {
        let file_name = Self::proposal_file_name(proposal_id);
        let Some(raw) = read_optional_bounded_utf8_at(
            &self.staging_root_dir,
            &[&file_name],
            MAX_PROPOSAL_RECORD_BYTES,
        )?
        else {
            return Err(ProposalError::NotFound(proposal_id.to_owned()));
        };
        serde_json::from_str(&raw).map_err(|e| ProposalError::Io(e.to_string()))
    }

    fn persist_proposal_update(
        &self,
        expected_proposal_id: &str,
        proposal: &SkillProposal,
    ) -> Result<(), ProposalError> {
        let bytes = serde_json::to_vec_pretty(proposal).expect("SkillProposal JSON is infallible");
        if bytes.len() > MAX_PROPOSAL_RECORD_BYTES {
            return Err(ProposalError::BudgetExceeded(
                "serialised proposal record exceeds maximum byte budget".into(),
            ));
        }
        let file_name = Self::proposal_file_name(expected_proposal_id);
        write_atomic_replace_contained_at(
            &self.staging_root_dir,
            &self.skills_root,
            None,
            &file_name,
            &bytes,
        )?;
        Ok(())
    }

    fn reject_if_categorised_skill_exists(
        &self,
        target_skill_id: &str,
    ) -> Result<(), ProposalError> {
        for (cat, is_dir) in list_dir_entries_at(&self.skills_root_dir)? {
            if !is_dir || cat == LOCKS_SUBDIR || cat.starts_with('.') {
                continue;
            }
            if regular_file_exists_contained_at(
                &self.skills_root_dir,
                &[&cat, target_skill_id, "SKILL.md"],
            )? {
                return Err(ProposalError::UnsafeFile(format!(
                    "categorised skill '{cat}/{target_skill_id}' is unsupported in V1 proposals"
                )));
            }
        }
        Ok(())
    }

    /// Stages a new reviewable proposal targeting `target_skill_id` outside live discovery.
    pub fn stage_proposal(
        &self,
        proposal_id: &str,
        target_skill_id: &str,
        proposed_content: &str,
    ) -> Result<SkillProposal, ProposalError> {
        let proposal_id = validate_id(proposal_id)?;
        let target_skill_id = validate_id(target_skill_id)?;
        if proposed_content.len() > MAX_SINGLE_SKILL_FILE_BYTES {
            return Err(ProposalError::BudgetExceeded(
                "proposed SKILL.md exceeds maximum byte size".into(),
            ));
        }
        self.reject_if_categorised_skill_exists(&target_skill_id)?;

        let original = read_optional_bounded_utf8_at(
            &self.skills_root_dir,
            &[&target_skill_id, "SKILL.md"],
            MAX_SINGLE_SKILL_FILE_BYTES,
        )?;
        let original_sha256 = original.as_deref().map(|s| sha256_hex(s.as_bytes()));
        let proposed_sha256 = sha256_hex(proposed_content.as_bytes());
        let unified_diff =
            build_unified_diff(&target_skill_id, original.as_deref(), proposed_content);

        let proposal = SkillProposal {
            proposal_id: proposal_id.clone(),
            target_skill_id,
            original_content: original,
            original_sha256,
            proposed_sha256,
            proposed_content: proposed_content.to_owned(),
            unified_diff,
            status: ProposalStatus::Pending,
        };
        let bytes = serde_json::to_vec_pretty(&proposal).expect("SkillProposal JSON is infallible");
        if bytes.len() > MAX_STAGED_PROPOSAL_RECORD_BYTES {
            return Err(ProposalError::BudgetExceeded(
                "serialised staged proposal record exceeds maximum byte budget".into(),
            ));
        }
        let file_name = Self::proposal_file_name(&proposal_id);
        write_atomic_no_replace_at(
            &self.staging_root_dir,
            None,
            &file_name,
            &proposal_id,
            &bytes,
        )?;
        Ok(proposal)
    }

    pub(crate) fn observed_consumption_status(
        &self,
        proposal: &SkillProposal,
    ) -> Result<Option<ProposalStatus>, ProposalError> {
        let Some(locks_dir) = open_subdir_at(&self.skills_root_dir, LOCKS_SUBDIR, false)? else {
            return Ok(None);
        };
        consumption_status(&locks_dir, proposal)
    }

    /// Lists all currently pending proposals after verifying complete byte-faithful diff integrity.
    pub fn list_pending(&self) -> Result<Vec<SkillProposal>, ProposalError> {
        let mut out = Vec::new();
        for (name, is_dir) in list_dir_entries_at(&self.staging_root_dir)? {
            if is_dir {
                continue;
            }
            let Some(stem) = name.strip_suffix(".json") else {
                continue;
            };
            let expected_id = validate_id(stem)?;
            let prop = self.load_proposal(&expected_id)?;
            verify_proposal_integrity(&prop, &expected_id)?;
            if prop.status == ProposalStatus::Pending {
                out.push(prop);
            }
        }
        out.sort_by(|a, b| a.proposal_id.cmp(&b.proposal_id));
        Ok(out)
    }

    /// Rejects a pending proposal atomically under the live skill mutation lock.
    pub fn reject_proposal(&self, proposal_id: &str) -> Result<SkillProposal, ProposalError> {
        let proposal_id = validate_id(proposal_id)?;
        let pre = self.load_proposal(&proposal_id)?;
        let target_skill_id = validate_id(&pre.target_skill_id)?;
        verify_loaded_identity(&pre, &proposal_id, &target_skill_id)?;
        let lock = acquire_skill_mutation_lock_at(
            &self.skills_root_dir,
            &self.skills_root,
            &target_skill_id,
        )?;

        let mut proposal = self.load_proposal(&proposal_id)?;
        verify_loaded_identity(&proposal, &proposal_id, &target_skill_id)?;
        if proposal.status != ProposalStatus::Pending {
            return Err(ProposalError::NotPending(proposal.status));
        }
        if let Some(status) = consumption_status(lock.locks_dir(), &proposal)? {
            return Err(ProposalError::NotPending(status));
        }
        proposal.status = ProposalStatus::Rejected;
        self.persist_proposal_update(&proposal_id, &proposal)?;
        Ok(proposal)
    }

    /// Verifies exact 4-field approval binding & live revision, scans exact bytes with
    /// `SkillGuard`, claims a globally shared single-use consumption marker under
    /// `<skills_root>/.skill-locks/`, transitions durably to `Applying`, atomically
    /// promotes live `SKILL.md`, and finalises (`Applied`) under exclusive lock.
    pub fn approve_and_promote(
        &self,
        approval: &ProposalApproval,
    ) -> Result<PromotionResult, ProposalError> {
        let proposal_id = validate_id(&approval.proposal_id)?;
        let target_skill_id = validate_id(&approval.target_skill_id)?;
        let lock = acquire_skill_mutation_lock_at(
            &self.skills_root_dir,
            &self.skills_root,
            &target_skill_id,
        )?;

        let mut proposal = self.load_proposal(&proposal_id)?;
        if proposal.status != ProposalStatus::Pending {
            return Err(ProposalError::NotPending(proposal.status));
        }
        if proposal.proposal_id != proposal_id
            || proposal.target_skill_id != target_skill_id
            || proposal.original_sha256 != approval.original_sha256
            || proposal.proposed_sha256 != approval.proposed_sha256
        {
            return Err(ProposalError::ApprovalMismatch(
                "approval does not match staged proposal identity or revision digests".into(),
            ));
        }
        verify_proposal_integrity(&proposal, &proposal_id)?;
        // Check the shared consumption registry BEFORE stale-revision validation so a proposal
        // already consumed in another staging root never gets misclassified as StaleRevision.
        if let Some(status) = consumption_status(lock.locks_dir(), &proposal)? {
            return Err(ProposalError::NotPending(status));
        }
        self.reject_if_categorised_skill_exists(&target_skill_id)?;

        // Open an existing target skill directory handle ONCE under the lock so validation and
        // publication operate on the exact same handle; create it only after StaleRevision passes.
        let existing_dir = open_subdir_at(&self.skills_root_dir, &target_skill_id, false)?;
        let current_live = match existing_dir.as_ref() {
            Some(dir) => {
                read_optional_bounded_utf8_at(dir, &["SKILL.md"], MAX_SINGLE_SKILL_FILE_BYTES)?
            }
            None => None,
        };
        let current_sha = current_live.as_deref().map(|s| sha256_hex(s.as_bytes()));
        if current_sha != proposal.original_sha256 {
            return Err(ProposalError::StaleRevision {
                expected: proposal.original_sha256.clone(),
                actual: current_sha,
            });
        }
        let target_skill_dir = match existing_dir {
            Some(dir) => {
                self.skills_root_dir.sync_all()?;
                dir
            }
            None => open_or_create_subdir(&self.skills_root_dir, &target_skill_id)?,
        };

        let candidate = Skill {
            name: target_skill_id.clone(),
            content: proposal.proposed_content.clone(),
            category: None,
            description: None,
        };
        SkillGuard::for_loaded_skills()
            .scan_security_only(&candidate)
            .map_err(|e| ProposalError::GuardRejected(e.to_string()))?;

        let key = approval_consumption_key(
            &proposal_id,
            &target_skill_id,
            proposal.original_sha256.as_deref(),
            &proposal.proposed_sha256,
        );
        let marker_name = format!("consumed-{key}.used");
        let applied_name = format!("applied-{key}.done");

        // Persist Applying BEFORE publishing the global consumption marker so a crash never leaves
        // a Pending proposal with an orphaned consumption marker.
        proposal.status = ProposalStatus::Applying;
        self.persist_proposal_update(&proposal_id, &proposal)?;

        self.claim_consumption_marker(
            lock.locks_dir(),
            &proposal_id,
            &mut proposal,
            &marker_name,
            &applied_name,
        )?;

        let target_display = self.skills_root.join(&target_skill_id);
        if let (Some(prev_content), Some(prev_sha)) =
            (current_live.as_deref(), current_sha.as_deref())
        {
            self.archive_skill_revision(&target_skill_id, prev_sha, prev_content)?;
        }
        self.archive_skill_revision(
            &target_skill_id,
            &proposal.proposed_sha256,
            &proposal.proposed_content,
        )?;
        let promoted_path = write_atomic_replace_contained_at(
            &target_skill_dir,
            &target_display,
            None,
            "SKILL.md",
            proposal.proposed_content.as_bytes(),
        )?;

        write_atomic_no_replace_at(
            lock.locks_dir(),
            None,
            &applied_name,
            &proposal_id,
            proposal.proposed_sha256.as_bytes(),
        )?;

        proposal.status = ProposalStatus::Applied;
        self.persist_proposal_update(&proposal_id, &proposal)?;

        Ok(PromotionResult {
            proposal_id,
            target_skill_id,
            promoted_path,
            promoted_sha256: proposal.proposed_sha256,
        })
    }

    /// Reconciles an interrupted promotion after a crash using durable consumption and
    /// post-publication markers so recovery never confuses unrelated edits with promotion.
    pub fn recover_interrupted_promotion(
        &self,
        proposal_id: &str,
    ) -> Result<SkillProposal, ProposalError> {
        let proposal_id = validate_id(proposal_id)?;
        let pre = self.load_proposal(&proposal_id)?;
        let target_skill_id = validate_id(&pre.target_skill_id)?;
        verify_loaded_identity(&pre, &proposal_id, &target_skill_id)?;
        let lock = acquire_skill_mutation_lock_at(
            &self.skills_root_dir,
            &self.skills_root,
            &target_skill_id,
        )?;

        let mut proposal = self.load_proposal(&proposal_id)?;
        verify_proposal_integrity(&proposal, &proposal_id)?;
        verify_loaded_identity(&proposal, &proposal_id, &target_skill_id)?;
        let key = approval_consumption_key(
            &proposal_id,
            &target_skill_id,
            proposal.original_sha256.as_deref(),
            &proposal.proposed_sha256,
        );
        let marker_name = format!("consumed-{key}.used");
        let applied_name = format!("applied-{key}.done");
        let marker_exists = regular_file_exists_contained_at(lock.locks_dir(), &[&marker_name])?;
        let applied_exists = regular_file_exists_contained_at(lock.locks_dir(), &[&applied_name])?;
        if marker_exists || applied_exists {
            lock.locks_dir().sync_all()?;
        }
        match proposal.status {
            ProposalStatus::Applying => {}
            ProposalStatus::Pending if marker_exists => {}
            other => return Err(ProposalError::NotPending(other)),
        }
        proposal.status = if marker_exists && applied_exists {
            ProposalStatus::Applied
        } else if marker_exists {
            ProposalStatus::Indeterminate
        } else {
            ProposalStatus::Rejected
        };
        self.persist_proposal_update(&proposal_id, &proposal)?;
        Ok(proposal)
    }

    fn claim_consumption_marker(
        &self,
        locks_dir: &File,
        proposal_id: &str,
        proposal: &mut SkillProposal,
        marker_name: &str,
        applied_name: &str,
    ) -> Result<(), ProposalError> {
        match write_atomic_no_replace_at(
            locks_dir,
            None,
            marker_name,
            proposal_id,
            proposal.proposed_sha256.as_bytes(),
        ) {
            Ok(()) => Ok(()),
            Err(ProposalError::AlreadyExists(_)) => {
                let status = if regular_file_exists_contained_at(locks_dir, &[applied_name])? {
                    ProposalStatus::Applied
                } else {
                    ProposalStatus::Indeterminate
                };
                proposal.status = status;
                let _ = self.persist_proposal_update(proposal_id, proposal);
                Err(ProposalError::NotPending(status))
            }
            Err(err) => Err(err),
        }
    }

    #[cfg(test)]
    pub(crate) fn skills_root(&self) -> &std::path::Path {
        &self.skills_root
    }
}
