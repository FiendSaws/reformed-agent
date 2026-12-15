/// A profile in a temporary home with no managed overlay and no attendance, session or yolo
/// markers; `write` replaces its config.yaml.
struct SavedModeProfile {
    home: tempfile::TempDir,
    _managed: tempfile::TempDir,
    _env: Vec<EnvGuard>,
}

impl SavedModeProfile {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let managed = tempfile::tempdir().unwrap();
        let mut env = vec![
            EnvGuard::set("HERMES_HOME", home.path().to_str().unwrap()),
            EnvGuard::set("HERMES_MANAGED_DIR", managed.path().to_str().unwrap()),
        ];
        for key in [
            "HERMES_IGNORE_USER_CONFIG",
            "HERMES_YOLO_MODE",
            "HERMES_INTERACTIVE",
            "HERMES_EXEC_ASK",
            "HERMES_UNATTENDED",
            "HERMES_GATEWAY_SESSION",
            "HERMES_CRON_SESSION",
            "HERMES_WEBHOOK_SESSION",
            "HERMES_CRON_APPROVAL_MODE",
            "HERMES_SESSION_KEY",
        ] {
            env.push(EnvGuard::remove(key));
        }
        Self {
            home,
            _managed: managed,
            _env: env,
        }
    }

    fn write(&self, yaml: &str) {
        std::fs::write(self.home.path().join("config.yaml"), yaml).unwrap();
    }
}

fn saved_mode_policy() -> hermes_core::authority::ApprovalPolicy {
    resolve_authority_from_env(false, false).approval_policy()
}

fn saved_mode_cli_authority(
    attendance: hermes_core::authority::ExecutionAttendance,
) -> hermes_core::authority::ExecutionAuthority {
    use hermes_core::authority::{ApprovalPolicy, ExecutionOrigin, NetworkPolicy, PrincipalId};
    hermes_core::authority::ExecutionAuthority::new(
        ExecutionOrigin::Cli,
        PrincipalId::opaque(ExecutionOrigin::Cli.principal_kind(), "saved-mode"),
        hermes_core::authority::ProfileId::default_profile(),
        attendance,
        ApprovalPolicy::Yolo,
        NetworkPolicy::Full,
    )
}

/// `/approvals` saves `approvals.mode`; the guard reads it at each check. It never feeds
/// `HERMES_YOLO_MODE`'s flag, which stays the environment alone.
#[test]
fn the_saved_approval_mode_is_read_at_each_check() {
    let _lock = lock_test_state();
    let _env_lock = crate::test_env::lock_env();
    let profile = SavedModeProfile::new();

    assert_eq!(persistent_approval_mode(), "manual");
    for (yaml, mode) in [
        ("approvals:\n  mode: \" Off \"\n", "off"),
        ("approvals:\n  mode: off\n", "off"),
        ("approvals:\n  mode: false\n", "off"),
        ("approvals:\n  mode: smart\n", "smart"),
        ("approvals:\n  mode: manual\n", "manual"),
        ("approvals:\n  mode: on\n", "manual"),
        ("approvals:\n  mode: true\n", "manual"),
        ("approvals:\n  mode: 3\n", "manual"),
        ("model: x\n", "manual"),
    ] {
        profile.write(yaml);
        assert_eq!(persistent_approval_mode(), mode, "{yaml}");
        assert!(!yolo_mode_from_env(), "{yaml}");
    }
    let _on = EnvGuard::set("HERMES_YOLO_MODE", "on");
    assert!(yolo_mode_from_env());
}

/// The saved `off` lifts approval in an attended local session only.
#[test]
fn the_saved_off_applies_only_to_an_attended_local_session() {
    use hermes_core::authority::{ApprovalPolicy, ExecutionOrigin};
    let _lock = lock_test_state();
    let _env_lock = crate::test_env::lock_env();
    let profile = SavedModeProfile::new();

    profile.write("approvals:\n  mode: off\n");
    assert_eq!(
        saved_mode_policy(),
        ApprovalPolicy::Strict,
        "unattended CLI"
    );
    let _interactive = EnvGuard::set("HERMES_INTERACTIVE", "1");
    let attended = resolve_authority_from_env(false, false);
    assert_eq!(attended.origin(), ExecutionOrigin::Cli);
    assert_eq!(attended.approval_policy(), ApprovalPolicy::Yolo);
    profile.write("approvals:\n  mode: false\n");
    assert_eq!(saved_mode_policy(), ApprovalPolicy::Yolo, "YAML false");
    profile.write("approvals:\n  mode: manual\n");
    assert_eq!(saved_mode_policy(), ApprovalPolicy::Strict, "manual");
    profile.write("approvals:\n  mode: smart\n");
    assert_eq!(saved_mode_policy(), ApprovalPolicy::Strict, "smart");

    profile.write("approvals:\n  mode: off\n");
    let managed = tempfile::tempdir().unwrap();
    std::fs::write(
        managed.path().join("config.yaml"),
        "approvals:\n  mode: manual\n",
    )
    .unwrap();
    let _managed = EnvGuard::set("HERMES_MANAGED_DIR", managed.path().to_str().unwrap());
    assert_eq!(persistent_approval_mode(), "manual");
    assert_eq!(
        saved_mode_policy(),
        ApprovalPolicy::Strict,
        "managed manual"
    );
}

/// The terminal guard's bypass request for a local command: session `/yolo`,
/// `HERMES_YOLO_MODE`, or the saved `off` in an attended local session.
#[test]
fn the_local_bypass_request_needs_an_attended_session_for_the_saved_off() {
    use hermes_core::authority::{ExecutionAttendance, ExecutionOrigin};
    let _lock = lock_test_state();
    let _env_lock = crate::test_env::lock_env();
    let profile = SavedModeProfile::new();
    let attended = saved_mode_cli_authority(ExecutionAttendance::Interactive);
    let unattended = saved_mode_cli_authority(ExecutionAttendance::Unattended);

    profile.write("approvals:\n  mode: manual\n");
    assert!(!local_yolo_requested(false, &attended));
    assert!(local_yolo_requested(true, &unattended));
    profile.write("approvals:\n  mode: off\n");
    assert!(!local_yolo_requested(false, &attended));
    let _interactive = EnvGuard::set("HERMES_INTERACTIVE", "1");
    assert!(local_yolo_requested(false, &attended));
    assert!(!local_yolo_requested(false, &unattended));
    let applies = saved_mode::saved_off_applies;
    assert!(applies(
        ExecutionOrigin::Cli,
        ExecutionAttendance::Interactive
    ));
    assert!(!applies(
        ExecutionOrigin::Cli,
        ExecutionAttendance::Unattended
    ));
    assert!(!applies(
        ExecutionOrigin::Gateway,
        ExecutionAttendance::Interactive
    ));
    profile.write("approvals:\n  mode: manual\n");
    let _yolo = EnvGuard::set("HERMES_YOLO_MODE", "1");
    assert!(local_yolo_requested(false, &unattended));
}

/// Gateway, cron, webhook and unattended runs keep approval under a saved `off`; gateway
/// `/yolo` and `HERMES_YOLO_MODE` work as before.
#[test]
fn the_saved_off_never_relaxes_gateway_cron_webhook_or_unattended_runs() {
    use hermes_core::authority::ApprovalPolicy;
    let _lock = lock_test_state();
    let _env_lock = crate::test_env::lock_env();
    let profile = SavedModeProfile::new();
    profile.write("approvals:\n  mode: off\n");
    let _interactive = EnvGuard::set("HERMES_INTERACTIVE", "1");

    let gateway = |session_yolo| resolve_authority_from_env(session_yolo, true).approval_policy();
    assert_eq!(gateway(false), ApprovalPolicy::Strict, "gateway");
    assert_eq!(gateway(true), ApprovalPolicy::Yolo, "gateway /yolo");
    for marker in [
        "HERMES_GATEWAY_SESSION",
        "HERMES_CRON_SESSION",
        "HERMES_WEBHOOK_SESSION",
        "HERMES_UNATTENDED",
    ] {
        let _marker = EnvGuard::set(marker, "1");
        assert_eq!(saved_mode_policy(), ApprovalPolicy::Strict, "{marker}");
        assert!(!approval_state_from_env().bypass_active, "{marker}");
    }

    profile.write("approvals:\n  mode: manual\n");
    let _yolo = EnvGuard::set("HERMES_YOLO_MODE", "1");
    assert_eq!(
        saved_mode_policy(),
        ApprovalPolicy::Yolo,
        "HERMES_YOLO_MODE"
    );
}

/// Under an active saved `off`, hardline blocks still deny and the Windows floor still asks.
#[test]
fn the_saved_off_keeps_the_hardline_and_windows_floors() {
    let _lock = lock_test_state();
    let _env_lock = crate::test_env::lock_env();
    let profile = SavedModeProfile::new();
    profile.write("approvals:\n  mode: off\n");
    let _interactive = EnvGuard::set("HERMES_INTERACTIVE", "1");
    let manager = ApprovalManager::new();
    let authority = manager.resolve_execution_authority(false, false);
    let check = |command| {
        let yolo = local_yolo_requested(false, &authority);
        manager.check_approval_with_authority(command, "local", yolo, false, &authority)
    };

    assert_eq!(
        check("rm -rf /tmp/hermes-saved-off"),
        ApprovalDecision::Approved
    );
    assert_eq!(check("rm -rf /"), ApprovalDecision::Denied);
    assert!(detect_windows_dangerous_command("diskpart").is_some());
    assert_eq!(check("diskpart"), ApprovalDecision::RequiresConfirmation);
}

/// What `/approvals` reports, from the resolver the guard uses.
#[test]
fn the_approval_state_separates_the_saved_mode_from_this_session() {
    let _lock = lock_test_state();
    let _env_lock = crate::test_env::lock_env();
    let profile = SavedModeProfile::new();
    let state = |saved, env_override, bypass_active| ApprovalState {
        saved,
        env_override,
        bypass_active,
    };

    profile.write("approvals:\n  mode: off\n");
    assert_eq!(approval_state_from_env(), state("off", false, false));
    let _interactive = EnvGuard::set("HERMES_INTERACTIVE", "1");
    assert_eq!(approval_state_from_env(), state("off", false, true));
    {
        let _gateway = EnvGuard::set("HERMES_GATEWAY_SESSION", "1");
        assert_eq!(approval_state_from_env(), state("off", false, false));
    }
    profile.write("approvals:\n  mode: manual\n");
    assert_eq!(approval_state_from_env(), state("manual", false, false));
    let _yolo = EnvGuard::set("HERMES_YOLO_MODE", "1");
    assert_eq!(approval_state_from_env(), state("manual", true, true));
    let _unattended = EnvGuard::set("HERMES_UNATTENDED", "1");
    assert_eq!(approval_state_from_env(), state("manual", true, false));
}

/// `HERMES_EXEC_ASK=1` without `HERMES_INTERACTIVE` must never activate a saved `off`.
#[test]
fn exec_ask_alone_does_not_activate_saved_off() {
    use hermes_core::authority::ApprovalPolicy;
    let _lock = lock_test_state();
    let _env_lock = crate::test_env::lock_env();
    let profile = SavedModeProfile::new();
    profile.write("approvals:\n  mode: off\n");
    let _ask = EnvGuard::set("HERMES_EXEC_ASK", "1");
    assert_eq!(saved_mode_policy(), ApprovalPolicy::Strict);
    let manager = ApprovalManager::new();
    let authority = manager.resolve_execution_authority(false, false);
    let yolo = local_yolo_requested(false, &authority);
    assert_eq!(
        manager.check_approval_with_authority(
            "rm -rf /tmp/hermes-saved-off",
            "local",
            yolo,
            false,
            &authority,
        ),
        ApprovalDecision::RequiresConfirmation
    );
}
