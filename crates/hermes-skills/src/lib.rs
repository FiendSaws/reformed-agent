//! Hermes Skills Crate
//!
//! Implements the skills system (Requirement 12) for Hermes Agent.
//! Provides skill management, local file storage, hub client, security
//! validation, and versioning.

pub mod admission;
mod guard;
mod hub;
pub mod index_desc;
pub mod proposals;
mod provenance;
mod skill;
mod store;
mod sync;
mod usage;
mod version;

pub use admission::{
    canonicalize_commit_sha, canonicalize_repo_url, canonicalize_sha256, canonicalize_skill_id,
    canonicalize_subdir, default_skill_admission_policy_path, evaluate_admission,
    list_anchored_dir_entries, load_skill_admission_policy, load_skill_admission_policy_with,
    parse_skill_admission_policy, read_anchored_regular_file, read_and_fingerprint_skill_dir,
    read_and_fingerprint_skill_under_root, sign_provenance_attestation, AdmissionCache,
    AdmissionDecision, AdmissionError, AnchoredDir, GitEntry, SkillAdmissionPolicy,
    SkillProvenanceAttestation, SkillProvenancePin, SkillRevocation, VerifiedSkillBundle,
    VerifiedSkillProvenance, MAX_SKILL_DIR_COUNT, MAX_SKILL_DIR_DEPTH, MAX_SKILL_TOTAL_ENTRIES,
    SKILL_ADMISSION_SCHEMA_VERSION,
};
pub use guard::{
    check_skill_structure, content_hash, determine_verdict, resolve_trust_level, scan_skill_dir,
    scan_skill_file, should_allow_install, validate_skill, validate_skill_url, SkillGuard,
    SkillScanFinding, SkillScanReport, SkillScanVerdict, SkillTrustLevel,
    MAX_SINGLE_SKILL_FILE_BYTES, MAX_SKILL_FILE_COUNT,
};
pub use hub::{
    clawhub_file_refs, clawhub_finalize_search_results, clawhub_latest_version,
    clawhub_meta_from_payload, clawhub_metas_from_listing, ClawHubBundle, ClawHubFileRef,
    RegistrySkillMeta, SkillsHubClient,
};
pub use index_desc::{
    clamp_index_desc_limit, effective_index_desc_limit, truncate_skill_description,
    SkillIndexCache, SkillIndexCacheKey, DEFAULT_INDEX_DESC_LIMIT, MAX_INDEX_DESC_LIMIT,
    MIN_INDEX_DESC_LIMIT,
};
pub use proposals::{
    build_unified_diff, compute_proposal_revision_sha256, PromotionResult, ProposalApproval,
    ProposalDetail, ProposalError, ProposalPage, ProposalStatus, ProposalSummary, RollbackResult,
    SkillProposal, SkillProposalStore, SkillRevisionSummary, DEFAULT_PROPOSAL_DIFF_MAX_BYTES,
    DEFAULT_PROPOSAL_PAGE_LIMIT, MAX_PROPOSAL_DIFF_MAX_BYTES, MAX_PROPOSAL_PAGE_LIMIT,
};
pub use provenance::{
    get_current_write_origin, is_background_review, normalize_write_origin,
    set_current_write_origin, WriteOriginGuard, ASSISTANT_TOOL, BACKGROUND_REVIEW, FOREGROUND,
};
pub use skill::{SkillError, SkillManager, MAX_SKILL_CONTENT_CHARS};
pub use store::{FileSkillStore, SkillStore, MAX_SKILL_NAME_LENGTH};
pub use sync::{
    bundled_skills_opt_out_marker, compute_relative_dest, dir_hash, discover_bundled_skills,
    is_bundled_skills_opt_out, read_manifest, read_skill_name, remove_pristine_bundled_skills,
    reset_bundled_skill, restore_official_optional_skill, set_bundled_skills_opt_out, sync_skills,
    write_manifest, BundledSkill, BundledSkillsOptOutResult, OfficialOptionalRestoreResult,
    PristineBundledSkillSkip, RemovePristineBundledSkillsResult, SkillResetResult, SkillSyncConfig,
    SkillSyncResult, NO_BUNDLED_SKILLS_MARKER,
};
pub use usage::{
    agent_created_report, archive_skill, bump_patch, bump_use, bump_view, forget, get_record,
    is_agent_created, is_protected_skill, list_agent_created_skill_names, load_usage,
    mark_agent_created, restore_skill, save_usage, set_pinned, set_state, usage_file,
    SkillUsageRecord, SkillUsageReportRow, STATE_ACTIVE, STATE_ARCHIVED, STATE_STALE,
};
pub use version::{compare_versions, compute_version, track_change, SkillChange, SkillVersion};
