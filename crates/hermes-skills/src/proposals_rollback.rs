//! Revision archiving and atomic rollback for approved managed skills.
//!
//! Every `approve_and_promote` archives the superseded live `SKILL.md` (when
//! present) and the newly promoted content under `<staging_root>/revisions/<skill_id>/<sha256>.md`
//! using handle-anchored, symlink-safe I/O. Operators can list recorded
//! revisions and roll a managed skill back to an earlier verified revision
//! under the same exclusive skill mutation lock and `SkillGuard` gate.

use std::path::PathBuf;

use hermes_core::types::Skill;

use crate::guard::{SkillGuard, MAX_SINGLE_SKILL_FILE_BYTES};

use super::fs_ops::{
    acquire_skill_mutation_lock_at, list_dir_entries_at, open_or_create_subdir, open_subdir_at,
    read_optional_bounded_utf8_at, write_atomic_replace_contained_at,
};
use super::types::{sha256_hex, validate_id, ProposalError};
use super::SkillProposalStore;

const REVISIONS_DIR: &str = "revisions";

/// Summary of an archived revision recorded for a managed skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRevisionSummary {
    pub sha256: String,
    pub byte_len: usize,
}

/// Outcome of rolling a managed skill back to a verified archived revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackResult {
    pub target_skill_id: String,
    pub restored_path: PathBuf,
    pub previous_sha256: String,
    pub restored_sha256: String,
}

fn validate_sha256_hex(raw: &str) -> Result<String, ProposalError> {
    let trimmed = raw.trim();
    if trimmed.len() == 64
        && trimmed
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(trimmed.to_string())
    } else {
        Err(ProposalError::InvalidIdentifier(format!(
            "revision sha256 must be 64 lowercase hex characters, got '{trimmed}'"
        )))
    }
}

impl SkillProposalStore {
    /// Archive `content` under `<staging_root>/revisions/<skill_id>/<sha256>.md`.
    pub(super) fn archive_skill_revision(
        &self,
        target_skill_id: &str,
        sha256: &str,
        content: &str,
    ) -> Result<(), ProposalError> {
        let rev_root = open_or_create_subdir(&self.staging_root_dir, REVISIONS_DIR)?;
        let skill_revs = open_or_create_subdir(&rev_root, target_skill_id)?;
        let file_name = format!("{sha256}.md");
        let display = PathBuf::from(REVISIONS_DIR).join(target_skill_id);
        let _ = write_atomic_replace_contained_at(
            &skill_revs,
            &display,
            None,
            &file_name,
            content.as_bytes(),
        )?;
        Ok(())
    }

    /// List verified archived revisions for `target_skill_id`, sorted by SHA-256.
    pub fn list_skill_revisions(
        &self,
        target_skill_id: &str,
    ) -> Result<Vec<SkillRevisionSummary>, ProposalError> {
        let target_skill_id = validate_id(target_skill_id)?;
        let Some(rev_root) = open_subdir_at(&self.staging_root_dir, REVISIONS_DIR, false)? else {
            return Ok(Vec::new());
        };
        let Some(skill_revs) = open_subdir_at(&rev_root, &target_skill_id, false)? else {
            return Ok(Vec::new());
        };
        let mut entries = list_dir_entries_at(&skill_revs)?;
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let mut out = Vec::new();
        for (name, is_dir) in entries {
            if is_dir {
                continue;
            }
            let Some(stem) = name.strip_suffix(".md") else {
                continue;
            };
            if validate_sha256_hex(stem).is_err() {
                continue;
            }
            if let Some(content) =
                read_optional_bounded_utf8_at(&skill_revs, &[&name], MAX_SINGLE_SKILL_FILE_BYTES)?
            {
                if sha256_hex(content.as_bytes()) == stem {
                    out.push(SkillRevisionSummary {
                        sha256: stem.to_string(),
                        byte_len: content.len(),
                    });
                }
            }
        }
        Ok(out)
    }

    /// Atomically roll a live managed skill back to a previously archived revision.
    ///
    /// Enforces `expected_live_sha256` optimistic concurrency fencing, verifies
    /// archived content integrity against `target_sha256`, scans the restored
    /// content with `SkillGuard`, and archives the superseded live revision so
    /// the rollback itself remains reversible.
    pub fn rollback_skill_revision(
        &self,
        target_skill_id: &str,
        target_sha256: &str,
        expected_live_sha256: &str,
    ) -> Result<RollbackResult, ProposalError> {
        let target_skill_id = validate_id(target_skill_id)?;
        let target_sha256 = validate_sha256_hex(target_sha256)?;
        let expected_live_sha256 = validate_sha256_hex(expected_live_sha256)?;

        let _lock = acquire_skill_mutation_lock_at(
            &self.skills_root_dir,
            &self.skills_root,
            &target_skill_id,
        )?;
        let target_skill_dir = open_subdir_at(&self.skills_root_dir, &target_skill_id, false)?
            .ok_or_else(|| ProposalError::NotFound(target_skill_id.clone()))?;
        let current_live = read_optional_bounded_utf8_at(
            &target_skill_dir,
            &["SKILL.md"],
            MAX_SINGLE_SKILL_FILE_BYTES,
        )?;
        let current_sha = current_live.as_deref().map(|s| sha256_hex(s.as_bytes()));
        if current_sha.as_deref() != Some(expected_live_sha256.as_str()) {
            return Err(ProposalError::StaleRevision {
                expected: Some(expected_live_sha256),
                actual: current_sha,
            });
        }

        let archived = self.load_verified_revision(&target_skill_id, &target_sha256)?;
        let candidate = Skill {
            name: target_skill_id.clone(),
            content: archived.clone(),
            category: None,
            description: None,
        };
        SkillGuard::for_loaded_skills()
            .scan_security_only(&candidate)
            .map_err(|e| ProposalError::GuardRejected(e.to_string()))?;

        if let Some(prev) = current_live.as_deref() {
            self.archive_skill_revision(&target_skill_id, &expected_live_sha256, prev)?;
        }

        let target_display = self.skills_root.join(&target_skill_id);
        let restored_path = write_atomic_replace_contained_at(
            &target_skill_dir,
            &target_display,
            None,
            "SKILL.md",
            archived.as_bytes(),
        )?;

        Ok(RollbackResult {
            target_skill_id,
            restored_path,
            previous_sha256: expected_live_sha256,
            restored_sha256: target_sha256,
        })
    }

    fn load_verified_revision(
        &self,
        target_skill_id: &str,
        target_sha256: &str,
    ) -> Result<String, ProposalError> {
        let rev_root = open_subdir_at(&self.staging_root_dir, REVISIONS_DIR, false)?
            .ok_or_else(|| ProposalError::NotFound(target_sha256.to_string()))?;
        let skill_revs = open_subdir_at(&rev_root, target_skill_id, false)?
            .ok_or_else(|| ProposalError::NotFound(target_sha256.to_string()))?;
        let file_name = format!("{target_sha256}.md");
        let content =
            read_optional_bounded_utf8_at(&skill_revs, &[&file_name], MAX_SINGLE_SKILL_FILE_BYTES)?
                .ok_or_else(|| ProposalError::NotFound(target_sha256.to_string()))?;
        if sha256_hex(content.as_bytes()) != target_sha256 {
            return Err(ProposalError::ApprovalMismatch(format!(
                "archived revision '{target_sha256}' failed integrity check"
            )));
        }
        Ok(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proposals::ProposalApproval;
    use std::fs;
    use tempfile::TempDir;

    fn mk_store() -> (TempDir, PathBuf, PathBuf, SkillProposalStore) {
        let tmp = TempDir::new().unwrap();
        let skills = tmp.path().join("skills");
        let staging = tmp.path().join("staging");
        let store = SkillProposalStore::new(skills.clone(), staging.clone()).unwrap();
        (tmp, skills, staging, store)
    }

    #[test]
    fn promotes_archives_revisions_and_rolls_back_atomically() {
        let (_tmp, _skills, _staging, store) = mk_store();
        assert!(store.list_skill_revisions("alpha").unwrap().is_empty());

        let v1 = "---\nname: alpha\ndescription: v1\n---\n# Alpha v1\n";
        let p1 = store.stage_proposal("p-1", "alpha", v1).unwrap();
        let r1 = store
            .approve_and_promote(&ProposalApproval {
                proposal_id: p1.proposal_id,
                target_skill_id: p1.target_skill_id,
                original_sha256: p1.original_sha256,
                proposed_sha256: p1.proposed_sha256.clone(),
            })
            .unwrap();

        let v2 = "---\nname: alpha\ndescription: v2\n---\n# Alpha v2\n";
        let p2 = store.stage_proposal("p-2", "alpha", v2).unwrap();
        let r2 = store
            .approve_and_promote(&ProposalApproval {
                proposal_id: p2.proposal_id,
                target_skill_id: p2.target_skill_id,
                original_sha256: p2.original_sha256,
                proposed_sha256: p2.proposed_sha256.clone(),
            })
            .unwrap();

        let revs = store.list_skill_revisions("alpha").unwrap();
        assert_eq!(revs.len(), 2);
        assert!(revs.iter().any(|r| r.sha256 == r1.promoted_sha256));
        assert!(revs.iter().any(|r| r.sha256 == r2.promoted_sha256));

        // Stale live hash is rejected.
        let stale = store
            .rollback_skill_revision("alpha", &r1.promoted_sha256, &r1.promoted_sha256)
            .unwrap_err();
        assert!(matches!(stale, ProposalError::StaleRevision { .. }));

        // Valid rollback restores v1.
        let rolled = store
            .rollback_skill_revision("alpha", &r1.promoted_sha256, &r2.promoted_sha256)
            .unwrap();
        assert_eq!(rolled.restored_sha256, r1.promoted_sha256);
        assert_eq!(rolled.previous_sha256, r2.promoted_sha256);
        assert_eq!(fs::read_to_string(&rolled.restored_path).unwrap(), v1);

        // Rollback is reversible back to v2.
        let forward = store
            .rollback_skill_revision("alpha", &r2.promoted_sha256, &r1.promoted_sha256)
            .unwrap();
        assert_eq!(fs::read_to_string(&forward.restored_path).unwrap(), v2);
    }

    #[test]
    fn rollback_rejects_invalid_hashes_missing_or_tampered_archives() {
        let (_tmp, _skills, staging, store) = mk_store();
        let v1 = "---\nname: beta\ndescription: v1\n---\n# Beta v1\n";
        let p1 = store.stage_proposal("p-b1", "beta", v1).unwrap();
        let r1 = store
            .approve_and_promote(&ProposalApproval {
                proposal_id: p1.proposal_id,
                target_skill_id: p1.target_skill_id,
                original_sha256: p1.original_sha256,
                proposed_sha256: p1.proposed_sha256,
            })
            .unwrap();

        // Invalid sha256 rejected (wrong length, 64-char non-hex, and short valid hex).
        let non_hex_64 = "g".repeat(64);
        for bad_hash in ["not-a-hash", non_hex_64.as_str(), "abcdef"] {
            assert!(matches!(
                store.rollback_skill_revision("beta", bad_hash, &r1.promoted_sha256),
                Err(ProposalError::InvalidIdentifier(_))
            ));
        }

        // Missing skill rejected.
        assert!(matches!(
            store.rollback_skill_revision(
                "missing-skill",
                &r1.promoted_sha256,
                &r1.promoted_sha256
            ),
            Err(ProposalError::NotFound(_))
        ));

        // Missing revision rejected.
        let missing_sha = "0".repeat(64);
        assert!(matches!(
            store.rollback_skill_revision("beta", &missing_sha, &r1.promoted_sha256),
            Err(ProposalError::NotFound(_))
        ));

        // Tampered archive file fails integrity check and is omitted from listing.
        let rev_dir = staging.join("revisions").join("beta");
        fs::create_dir_all(rev_dir.join("ignored-subdir")).unwrap();
        fs::write(rev_dir.join("readme.txt"), "ignored").unwrap();
        fs::write(rev_dir.join("short.md"), "ignored").unwrap();
        fs::write(
            rev_dir.join(format!("{}.md", r1.promoted_sha256)),
            "TAMPERED",
        )
        .unwrap();
        assert!(store.list_skill_revisions("beta").unwrap().is_empty());
        assert!(matches!(
            store.rollback_skill_revision("beta", &r1.promoted_sha256, &r1.promoted_sha256),
            Err(ProposalError::ApprovalMismatch(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn rollback_refuses_symlinked_revision_archive() {
        use std::os::unix::fs::symlink;
        let (tmp, _skills, staging, store) = mk_store();
        let v1 = "---\nname: gamma\ndescription: v1\n---\n# Gamma v1\n";
        let p1 = store.stage_proposal("p-g1", "gamma", v1).unwrap();
        let r1 = store
            .approve_and_promote(&ProposalApproval {
                proposal_id: p1.proposal_id,
                target_skill_id: p1.target_skill_id,
                original_sha256: p1.original_sha256,
                proposed_sha256: p1.proposed_sha256,
            })
            .unwrap();

        let outside = tmp.path().join("outside-v1.md");
        fs::write(&outside, v1).unwrap();
        let archive_path = staging
            .join("revisions")
            .join("gamma")
            .join(format!("{}.md", r1.promoted_sha256));
        fs::remove_file(&archive_path).unwrap();
        symlink(&outside, &archive_path).unwrap();

        let err = store
            .rollback_skill_revision("gamma", &r1.promoted_sha256, &r1.promoted_sha256)
            .unwrap_err();
        assert!(
            matches!(err, ProposalError::UnsafeFile(_) | ProposalError::Io(_)),
            "symlinked archive must be rejected: {err:?}"
        );
    }
}
