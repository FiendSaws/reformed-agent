use super::*;
use hermes_core::authority::{
    ApprovalPolicy, AuthorityConstraint, ExecutionAttendance, NetworkPolicy, PermissionMode,
    PrincipalId, PrincipalKind, ProfileId,
};

fn base_authority(
    attendance: ExecutionAttendance,
    approval: ApprovalPolicy,
    network: NetworkPolicy,
    profile: &str,
    subject: &str,
) -> ExecutionAuthority {
    ExecutionAuthority::try_new(
        ExecutionOrigin::Cli,
        PrincipalId::opaque(PrincipalKind::Cli, subject),
        ProfileId::try_new(profile).expect("profile"),
        attendance,
        approval,
        network,
    )
    .expect("authority")
}

fn sample_record(auth: ExecutionAuthority, paused_at: Timestamp) -> SubAgentContinuationRecord {
    SubAgentContinuationRecord {
        schema_version: CONTINUATION_SCHEMA_VERSION,
        sub_agent_id: "subagent-123".into(),
        parent_session_id: "sess-1".into(),
        task: "inspect crate".into(),
        worktree_root: Some(PathBuf::from("/workspace")),
        origin_authority: auth,
        budget: SubAgentExecutionBudget::default(),
        usage: SubAgentBudgetUsage {
            iterations_completed: 5,
            elapsed_secs: 10,
            total_tokens: 1_000,
            spend_usd: 0.05,
            active_children: 1,
            depth: 1,
        },
        awaiting_approval: false,
        pending_non_idempotent_tool: None,
        cancelled_reason: None,
        paused_at,
    }
}

#[test]
fn unlimited_iteration_policy_still_enforces_independent_resource_budgets() {
    assert!(matches!(
        IterationPolicy::try_bounded(0),
        Err(SubAgentResumeError::InvalidBudget(_))
    ));
    let bounded = IterationPolicy::try_bounded(3).expect("bounded");
    let mut b = SubAgentExecutionBudget {
        iteration_policy: bounded,
        max_wall_clock_secs: 60,
        max_total_tokens: Some(1_000),
        max_spend_usd: Some(0.50),
        max_concurrency: 2,
        max_depth: 2,
    };
    b.validate().expect("valid");
    assert!(b
        .check_usage(&SubAgentBudgetUsage {
            iterations_completed: 2,
            ..Default::default()
        })
        .is_ok());
    assert!(matches!(
        b.check_usage(&SubAgentBudgetUsage {
            iterations_completed: 3,
            ..Default::default()
        }),
        Err(SubAgentBudgetViolation::IterationsExhausted { .. })
    ));

    // Unlimited iterations still enforces wall-clock, tokens, spend, concurrency and depth.
    b.iteration_policy = IterationPolicy::Unlimited;
    assert!(matches!(
        b.check_usage(&SubAgentBudgetUsage {
            iterations_completed: 9_999,
            elapsed_secs: 60,
            ..Default::default()
        }),
        Err(SubAgentBudgetViolation::WallClockExhausted { .. })
    ));
    assert!(matches!(
        b.check_usage(&SubAgentBudgetUsage {
            total_tokens: 1_000,
            ..Default::default()
        }),
        Err(SubAgentBudgetViolation::TokensExhausted { .. })
    ));
    assert!(matches!(
        b.check_usage(&SubAgentBudgetUsage {
            spend_usd: 0.50,
            ..Default::default()
        }),
        Err(SubAgentBudgetViolation::SpendExhausted { .. })
    ));
    assert!(matches!(
        b.check_usage(&SubAgentBudgetUsage {
            active_children: 3,
            ..Default::default()
        }),
        Err(SubAgentBudgetViolation::ConcurrencyExhausted { .. })
    ));
    assert!(matches!(
        b.check_usage(&SubAgentBudgetUsage {
            depth: 3,
            ..Default::default()
        }),
        Err(SubAgentBudgetViolation::DepthExceeded { .. })
    ));

    // Invalid budget configurations rejected.
    let mut bad = SubAgentExecutionBudget {
        iteration_policy: IterationPolicy::Bounded(0),
        ..SubAgentExecutionBudget::default()
    };
    assert!(bad.validate().is_err());
    bad.iteration_policy = IterationPolicy::Unlimited;
    bad.max_wall_clock_secs = 0;
    assert!(bad.validate().is_err());
    bad.max_wall_clock_secs = 60;
    bad.max_concurrency = 0;
    assert!(bad.validate().is_err());
    bad.max_concurrency = 1;
    bad.max_spend_usd = Some(f64::NAN);
    assert!(bad.validate().is_err());
}

#[test]
fn resume_revalidation_intersects_authority_monotonically_and_blocks_unsafe_states() {
    let t0 = Timestamp::from_second(1_700_000_000).expect("t0");
    let t1 = Timestamp::from_second(1_700_000_030).expect("t1");
    let origin = base_authority(
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Yolo,
        NetworkPolicy::Full,
        "default",
        "op-1",
    );
    let current_narrower = base_authority(
        ExecutionAttendance::Unattended,
        ApprovalPolicy::Strict,
        NetworkPolicy::LocalOnly,
        "default",
        "op-1",
    )
    .narrow_permissions(&AuthorityConstraint {
        max_mode: PermissionMode::Supervised,
        ..AuthorityConstraint::default()
    });

    let mut rec = sample_record(origin.clone(), t0);
    let plan = revalidate_subagent_resume(&rec, &current_narrower, false, t1).expect("resumed");
    assert_eq!(plan.effective_authority.origin(), ExecutionOrigin::Subagent);
    assert_eq!(
        plan.effective_authority.attendance(),
        ExecutionAttendance::Unattended
    );
    assert_eq!(
        plan.effective_authority.approval_policy(),
        ApprovalPolicy::Strict
    );
    assert_eq!(
        plan.effective_authority.network_policy(),
        NetworkPolicy::LocalOnly
    );
    assert_eq!(
        plan.effective_authority
            .permission_envelope()
            .effective_mode(),
        PermissionMode::Supervised
    );
    assert_eq!(plan.updated_usage.elapsed_secs, 40);
    assert_eq!(plan.remaining_wall_clock_secs, 560);

    // Awaiting approval MUST NOT auto-resume.
    rec.awaiting_approval = true;
    assert!(matches!(
        revalidate_subagent_resume(&rec, &origin, false, t1),
        Err(SubAgentResumeError::AwaitingApproval)
    ));
    rec.awaiting_approval = false;

    // Non-idempotent interrupted tool requires explicit operator acknowledgement.
    rec.pending_non_idempotent_tool = Some("git_push".into());
    assert!(matches!(
        revalidate_subagent_resume(&rec, &origin, false, t1),
        Err(SubAgentResumeError::NonIdempotentInterrupted { .. })
    ));
    assert!(revalidate_subagent_resume(&rec, &origin, true, t1).is_ok());
    rec.pending_non_idempotent_tool = None;

    // Profile, principal, schema version and clock rollback mismatches fail closed.
    let other_profile = base_authority(
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Strict,
        NetworkPolicy::LocalOnly,
        "other",
        "op-1",
    );
    assert!(matches!(
        revalidate_subagent_resume(&rec, &other_profile, false, t1),
        Err(SubAgentResumeError::ProfileMismatch)
    ));
    let other_principal = base_authority(
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Strict,
        NetworkPolicy::LocalOnly,
        "default",
        "op-2",
    );
    assert!(matches!(
        revalidate_subagent_resume(&rec, &other_principal, false, t1),
        Err(SubAgentResumeError::PrincipalMismatch)
    ));
    assert!(matches!(
        revalidate_subagent_resume(
            &rec,
            &origin,
            false,
            Timestamp::from_second(1_699_999_999).expect("past"),
        ),
        Err(SubAgentResumeError::ClockRollback)
    ));
    rec.schema_version = 99;
    assert!(matches!(
        revalidate_subagent_resume(&rec, &origin, false, t1),
        Err(SubAgentResumeError::UnsupportedSchemaVersion(99))
    ));
}

#[test]
fn continuation_persistence_round_trip_and_id_validation() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t0 = Timestamp::from_second(1_700_000_000).expect("t0");
    let auth = base_authority(
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Strict,
        NetworkPolicy::LocalOnly,
        "default",
        "op-1",
    );
    let mut rec = sample_record(auth, t0);
    let saved = save_continuation(tmp.path(), &rec).expect("save");
    assert!(saved.exists());
    let loaded = load_continuation(tmp.path(), &rec.sub_agent_id).expect("load");
    assert_eq!(loaded, rec);

    remove_continuation(tmp.path(), &rec.sub_agent_id).expect("remove");
    remove_continuation(tmp.path(), &rec.sub_agent_id).expect("remove idempotent");
    let dir_as_file = continuation_path(tmp.path(), "dir-entry").expect("dir path");
    std::fs::create_dir_all(&dir_as_file).expect("mkdir dir_as_file");
    assert!(matches!(
        remove_continuation(tmp.path(), "dir-entry"),
        Err(SubAgentResumeError::Storage(_))
    ));
    assert!(matches!(
        load_continuation(tmp.path(), &rec.sub_agent_id),
        Err(SubAgentResumeError::Storage(_))
    ));

    // Path traversal IDs rejected.
    assert!(matches!(
        validate_sub_agent_id("../escape"),
        Err(SubAgentResumeError::InvalidSubAgentId(_))
    ));
    rec.schema_version = 2;
    assert!(matches!(
        save_continuation(tmp.path(), &rec),
        Err(SubAgentResumeError::UnsupportedSchemaVersion(2))
    ));
    let bad_path = continuation_path(tmp.path(), "bad-ver").expect("path");
    std::fs::create_dir_all(bad_path.parent().expect("parent")).expect("mkdir");
    rec.sub_agent_id = "bad-ver".into();
    std::fs::write(&bad_path, serde_json::to_vec(&rec).expect("ser")).expect("write");
    assert!(matches!(
        load_continuation(tmp.path(), "bad-ver"),
        Err(SubAgentResumeError::UnsupportedSchemaVersion(2))
    ));
}

#[test]
fn durable_narrowing_spend_validation_identity_binding_and_subsecond_rollback() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t0 = Timestamp::from_nanosecond(1_700_000_000_500_000_000).expect("t0");
    let permissive = base_authority(
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Strict,
        NetworkPolicy::Full,
        "default",
        "op-1",
    );
    let restricted = base_authority(
        ExecutionAttendance::Unattended,
        ApprovalPolicy::Strict,
        NetworkPolicy::LocalOnly,
        "default",
        "op-1",
    );

    // Negative / NaN / infinite spend rejected even when max_spend_usd is None.
    let mut budget = SubAgentExecutionBudget::default();
    assert!(budget.check_child_admission(3).is_ok());
    assert!(matches!(
        budget.check_child_admission(4),
        Err(SubAgentBudgetViolation::ConcurrencyExhausted {
            active: 4,
            limit: 4
        })
    ));
    for bad_spend in [-0.01, f64::NAN, f64::INFINITY] {
        let u = SubAgentBudgetUsage {
            spend_usd: bad_spend,
            ..SubAgentBudgetUsage::default()
        };
        assert!(u.validate().is_err());
        assert!(matches!(
            budget.check_usage(&u),
            Err(SubAgentBudgetViolation::InvalidSpend { .. })
        ));
    }

    // Stored record identity mismatch and invalid embedded ID fail closed.
    let mut rec = sample_record(permissive.clone(), t0);
    rec.sub_agent_id = "agent-b".into();
    let mismatch_path = continuation_path(tmp.path(), "agent-a").expect("path");
    std::fs::create_dir_all(mismatch_path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&mismatch_path, serde_json::to_vec(&rec).expect("ser")).expect("write");
    assert!(matches!(
        load_continuation(tmp.path(), "agent-a"),
        Err(SubAgentResumeError::IdentityMismatch { .. })
    ));
    rec.sub_agent_id = "../bad".into();
    std::fs::write(&mismatch_path, serde_json::to_vec(&rec).expect("ser")).expect("write");
    assert!(matches!(
        load_continuation(tmp.path(), "agent-a"),
        Err(SubAgentResumeError::InvalidSubAgentId(_))
    ));

    // Subsecond rollback (-1ms) rejected; +1ms rounds elapsed up conservatively to +1s.
    let mut good = sample_record(permissive.clone(), t0);
    good.sub_agent_id = "agent-mono".into();
    good.budget = budget.clone();
    save_continuation(tmp.path(), &good).expect("save");
    let t_back = Timestamp::from_nanosecond(1_700_000_000_499_000_000).expect("back");
    assert!(matches!(
        revalidate_subagent_resume(&good, &permissive, false, t_back),
        Err(SubAgentResumeError::ClockRollback)
    ));

    // Successive resumptions: permissive -> restricted -> permissive stays restricted!
    let t1 = Timestamp::from_nanosecond(1_700_000_000_501_000_000).expect("t1");
    let first = revalidate_and_persist_resume(tmp.path(), "agent-mono", &restricted, false, t1)
        .expect("first resume");
    assert_eq!(
        first.updated_usage.elapsed_secs,
        good.usage.elapsed_secs + 1
    );
    assert_eq!(
        first.effective_authority.network_policy(),
        NetworkPolicy::LocalOnly
    );

    let t2 = Timestamp::from_nanosecond(1_700_000_002_501_000_000).expect("t2");
    let second = revalidate_and_persist_resume(tmp.path(), "agent-mono", &permissive, false, t2)
        .expect("second resume");
    assert_eq!(
        second.effective_authority.network_policy(),
        NetworkPolicy::LocalOnly
    );
    assert_eq!(
        second.effective_authority.attendance(),
        ExecutionAttendance::Unattended
    );
    budget.max_spend_usd = Some(1.0);
    assert!(budget
        .check_usage(&SubAgentBudgetUsage {
            spend_usd: 1.5,
            ..SubAgentBudgetUsage::default()
        })
        .is_err());

    // Concurrent resume fails closed with Busy whilst an OS exclusive lock is held;
    // once the lock handle closes (including after abrupt process exit, leaving the
    // .lock file on disk), resumption succeeds without permanent lockout.
    let lock_file = continuation_dir(tmp.path()).join("agent-mono.lock");
    let held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_file)
        .expect("open lock");
    held.try_lock().expect("acquire OS lock");
    assert!(matches!(
        revalidate_and_persist_resume(tmp.path(), "agent-mono", &permissive, false, t2),
        Err(SubAgentResumeError::Busy(_))
    ));
    drop(held);
    assert!(lock_file.exists());

    // Rollback error through revalidate_and_persist_resume propagates and releases lock;
    // subsequent valid resume succeeds despite leftover .lock file on disk.
    assert!(matches!(
        revalidate_and_persist_resume(tmp.path(), "agent-mono", &permissive, false, t_back),
        Err(SubAgentResumeError::ClockRollback)
    ));
    let t3 = Timestamp::from_nanosecond(1_700_000_003_501_000_000).expect("t3");
    assert!(
        revalidate_and_persist_resume(tmp.path(), "agent-mono", &permissive, false, t3).is_ok()
    );

    // Invalid spend is rejected through save, load and resume entry points.
    let mut bad_rec = good.clone();
    bad_rec.usage.spend_usd = -1.0;
    assert!(matches!(
        save_continuation(tmp.path(), &bad_rec),
        Err(SubAgentResumeError::InvalidBudget(_))
    ));
    assert!(matches!(
        revalidate_subagent_resume(&bad_rec, &permissive, false, t1),
        Err(SubAgentResumeError::InvalidBudget(_))
    ));
    let bad_spend_path = continuation_path(tmp.path(), "bad-spend").expect("path");
    bad_rec.sub_agent_id = "bad-spend".into();
    std::fs::write(&bad_spend_path, serde_json::to_vec(&bad_rec).expect("ser")).expect("write");
    assert!(matches!(
        load_continuation(tmp.path(), "bad-spend"),
        Err(SubAgentResumeError::InvalidBudget(_))
    ));
    assert!(matches!(
        map_lock_err(
            "agent-mono",
            std::fs::TryLockError::Error(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "denied",
            )),
        ),
        SubAgentResumeError::Storage(_)
    ));
}
