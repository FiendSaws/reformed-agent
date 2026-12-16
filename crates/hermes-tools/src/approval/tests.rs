use super::*;

static TEST_STATE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

fn lock_test_state() -> std::sync::MutexGuard<'static, ()> {
    TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct EnvGuard {
    key: &'static str,
    old: Option<String>,
}

impl EnvGuard {
    fn remove(key: &'static str) -> Self {
        let old = std::env::var(key).ok();
        std::env::remove_var(key);
        Self { key, old }
    }

    fn set(key: &'static str, value: &str) -> Self {
        let old = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, old }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        if let Some(old) = &self.old {
            std::env::set_var(self.key, old);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

fn reset_approval_state_unlocked() {
    SESSION_APPROVED
        .lock()
        .expect("session approval lock poisoned")
        .clear();
    SESSION_YOLO
        .lock()
        .expect("session yolo lock poisoned")
        .clear();
    PERMANENT_APPROVED
        .lock()
        .expect("permanent approval lock poisoned")
        .clear();
    GATEWAY_QUEUES
        .lock()
        .expect("gateway queue lock poisoned")
        .clear();
    GATEWAY_NOTIFY_CBS
        .lock()
        .expect("gateway notify lock poisoned")
        .clear();
    APPROVAL_OBSERVERS
        .lock()
        .expect("approval observer lock poisoned")
        .clear();
    NEXT_APPROVAL_OBSERVER_ID.store(1, Ordering::SeqCst);
}

fn interactive_context(tirith_result: TirithResult) -> CommandGuardContext {
    CommandGuardContext::interactive_with_tirith(tirith_result)
}

include!("tests/basics.rs");
include!("tests/session_and_gateway.rs");
include!("tests/tirith_guards.rs");
include!("tests/patterns.rs");
include!("tests/command_lines.rs");
include!("tests/expansions.rs");
include!("tests/shell_differential.rs");
include!("tests/approval_mode.rs");

#[test]
fn covers_empty_keys_yolo_toggle_tirith_persist_cron_and_authority_branches() {
    use hermes_core::authority::{
        ApprovalPolicy, ExecutionAttendance, ExecutionAuthority, ExecutionOrigin, NetworkPolicy,
        PrincipalId, PrincipalKind, ProfileId,
    };

    let _guard = lock_test_state();
    reset_approval_state_unlocked();

    approve_session("", "p");
    approve_permanent("");
    assert!(!is_approved("s", ""));
    assert!(!is_approved("", "p"));
    register_gateway_notify("", |_| {});
    unregister_gateway_notify("");
    assert!(!has_blocking_approval(""));
    assert_eq!(pending_gateway_approval_count(""), 0);
    assert_eq!(resolve_gateway_approval("", ApprovalChoice::Deny, false), 0);
    enable_session_yolo("");
    disable_session_yolo("");
    clear_session("");
    assert!(!is_session_yolo_enabled(""));
    assert!(!toggle_session_yolo(""));
    assert!(toggle_session_yolo("s-toggle"));
    assert!(!toggle_session_yolo("s-toggle"));

    // Gateway wait timeout when queue entry was already removed externally.
    register_gateway_notify("s-gone", |_| {
        GATEWAY_QUEUES
            .lock()
            .expect("gateway queue lock poisoned")
            .remove("s-gone");
    });
    let outcome = submit_gateway_approval_and_wait(
        GatewayApprovalRequest {
            request_id: "r1".into(),
            session_key: "s-gone".into(),
            command: "rm -rf /tmp/x".into(),
            description: "d".into(),
            pattern_key: "k".into(),
            pattern_keys: vec!["k".into()],
            allow_permanent: false,
        },
        Duration::ZERO,
    );
    assert!(matches!(outcome, GatewayApprovalWaitOutcome::TimedOut));

    persist_approval_choice(
        "s-tirith",
        &[GuardWarning {
            pattern_key: "tirith:rule".into(),
            description: "tirith".into(),
            is_tirith: true,
        }],
        ApprovalChoice::Always,
    );
    assert!(is_approved("s-tirith", "tirith:rule"));
    assert!(!is_approved("other", "tirith:rule"));

    assert!(
        check_all_command_guards("echo hi", "local")
            .unwrap()
            .approved
    );

    let mut cron_ctx = CommandGuardContext::from_env();
    cron_ctx.authority = None;
    cron_ctx.cron_session = true;
    cron_ctx.cron_approval_deny = true;
    assert!(
        check_all_command_guards_with_context("echo safe", "local", cron_ctx.clone(), None)
            .unwrap()
            .approved
    );
    cron_ctx.cron_approval_deny = false;
    assert!(
        check_all_command_guards_with_context("echo safe", "local", cron_ctx, None)
            .unwrap()
            .approved
    );

    let authority = ExecutionAuthority::new(
        ExecutionOrigin::Cli,
        PrincipalId::opaque(PrincipalKind::Cli, "test"),
        ProfileId::default_profile(),
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Strict,
        NetworkPolicy::Full,
    );
    let mut manager = ApprovalManager::new();
    manager.add_denied_pattern("forbidden_custom_cmd").unwrap();
    assert_eq!(
        manager.check_approval_with_authority("echo hi", "docker", false, false, &authority),
        ApprovalDecision::Approved
    );
    assert_eq!(
        manager.check_approval_with_authority("rm -rf /", "local", false, false, &authority),
        ApprovalDecision::Denied
    );
    assert_eq!(
        manager.check_approval_with_authority(
            "forbidden_custom_cmd",
            "local",
            false,
            false,
            &authority
        ),
        ApprovalDecision::Denied
    );

    reset_approval_state_unlocked();
}

#[test]
fn lock_query_fail_closed_returns_false_on_poisoned_mutex() {
    let set = Arc::new(Mutex::new(HashSet::from(["allow_key".to_string()])));
    assert!(lock_query_fail_closed(&set, |s| s.contains("allow_key")));

    let poisoner = Arc::clone(&set);
    let _ = std::thread::spawn(move || {
        let _guard = poisoner.lock().expect("lock before poison");
        panic!("poison approval mutex");
    })
    .join();
    assert!(set.is_poisoned());
    assert!(!lock_query_fail_closed(&set, |s| s.contains("allow_key")));
    approval_write(&set).insert("fresh".into());
    assert!(!set.is_poisoned());
    assert!(!lock_query_fail_closed(&set, |s| s.contains("allow_key")));
    assert!(lock_query_fail_closed(&set, |s| s.contains("fresh")));
}

#[test]
fn toggling_poisoned_bypass_resets_to_off() {
    let sessions = Mutex::new(HashSet::from(["old".to_string()]));
    let panic = std::panic::catch_unwind(|| {
        let _guard = sessions.lock().unwrap();
        panic!("interrupted bypass update");
    });
    assert!(panic.is_err());
    assert!(!toggle_yolo(&sessions, "new"));
    assert!(sessions.lock().unwrap().is_empty());
    assert!(toggle_yolo(&sessions, "new"));
    assert!(!toggle_yolo(&sessions, "new"));
}

#[test]
fn gateway_approval_entry_wait_fails_closed_when_poisoned() {
    let entry = Arc::new(GatewayApprovalEntry {
        request: GatewayApprovalRequest {
            request_id: "req-poison".to_string(),
            session_key: "sess-poison".to_string(),
            command: "echo test".to_string(),
            description: "poison test".to_string(),
            pattern_key: "poison_key".to_string(),
            pattern_keys: vec!["poison_key".to_string()],
            allow_permanent: false,
        },
        result: Mutex::new(Some(ApprovalChoice::Once)),
        resolved: Condvar::new(),
    });
    let poisoner = Arc::clone(&entry);
    let _ = std::thread::spawn(move || {
        let _guard = poisoner.result.lock().expect("lock before poison");
        panic!("poison gateway entry");
    })
    .join();
    assert!(entry.result.is_poisoned());
    assert_eq!(entry.result(), None);
    assert_eq!(entry.wait(Duration::from_millis(10)), None);
    entry.resolve(ApprovalChoice::Deny);
    assert_eq!(entry.result(), Some(ApprovalChoice::Deny));
    assert_eq!(entry.wait(Duration::ZERO), Some(ApprovalChoice::Deny));
    entry.resolve(ApprovalChoice::Always);
    assert_eq!(entry.result(), Some(ApprovalChoice::Deny));
}

#[test]
fn unregister_approval_observer_returns_false_when_missing() {
    let id = register_approval_observer(|_| {});
    assert!(unregister_approval_observer(id));
    assert!(!unregister_approval_observer(id));
}
