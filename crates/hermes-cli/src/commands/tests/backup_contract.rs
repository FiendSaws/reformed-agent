use super::*;

#[tokio::test]
async fn backup_command_snapshots_and_restores_state_without_printing_secrets() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempdir().expect("tempdir");
    let home = tmp.path();
    let _home_guard = TempHomeGuard::new(home);
    let mut app = build_test_app_with_stream(home).await;
    assert!(SLASH_COMMANDS.iter().any(|(name, _)| *name == "/backup"));

    let usage = command_output(&mut app, "/backup", &[]).await;
    for sub in ["/backup snapshot", "/backup export", "/backup import"] {
        assert!(usage.contains(sub), "{usage}");
    }
    let malformed = command_output(&mut app, "/backup", &["export", "one", "two"]).await;
    assert_eq!(malformed, usage);
    #[cfg(unix)]
    {
        // `echo` stands in for the hermes binary, so the output is the argument list it was given.
        let previous = std::env::var_os("REFORMED_AGENT_BIN");
        std::env::set_var("REFORMED_AGENT_BIN", "echo");
        let exported = command_output(&mut app, "/backup", &["EXPORT", "work"]).await;
        match previous {
            Some(value) => std::env::set_var("REFORMED_AGENT_BIN", value),
            None => std::env::remove_var("REFORMED_AGENT_BIN"),
        }
        assert!(exported.contains("profile export work"), "{exported}");
    }

    let marker = "BACKUP_MARKER=never-printed-4417";
    std::fs::write(home.join("config.yaml"), "model: before\n").unwrap();
    std::fs::write(home.join(".env"), format!("{marker}\n")).unwrap();
    let created =
        command_output(&mut app, "/backup", &["snapshot", "create", "pre", "upgrade"]).await;
    assert!(created.contains("State snapshot created"), "{created}");
    std::fs::write(home.join("config.yaml"), "model: after\n").unwrap();
    std::fs::write(home.join(".env"), "changed\n").unwrap();

    let listed = command_output(&mut app, "/backup", &["SNAPSHOT"]).await;
    assert!(listed.contains("-pre-upgrade"), "{listed}");
    let restored = command_output(&mut app, "/backup", &["snapshot", "restore", "1"]).await;
    assert!(restored.contains("Restored"), "{restored}");
    assert_eq!(
        std::fs::read_to_string(home.join("config.yaml")).unwrap(),
        "model: before\n"
    );
    assert_eq!(
        std::fs::read_to_string(home.join(".env")).unwrap(),
        format!("{marker}\n")
    );
    for text in [&usage, &created, &listed, &restored] {
        assert!(!text.contains(marker), "{text}");
    }
}

#[tokio::test]
async fn backup_storage_and_status_report_usage_without_printing_secrets() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let home = tmp.path();
    let _home_guard = TempHomeGuard::new(home);
    let mut app = build_test_app_with_stream(home).await;

    let marker = "STORAGE_SECRET_MARKER=never-printed-9921";
    std::fs::write(home.join(".env"), format!("{marker}\n")).unwrap();
    std::fs::write(home.join("sessions.db"), vec![b's'; 64]).unwrap();

    let usage = command_output(&mut app, "/backup", &[]).await;
    assert!(usage.contains("/backup storage") && usage.contains("/backup status"));
    let text = command_output(&mut app, "/backup", &["storage"]).await;
    let json_raw = command_output(&mut app, "/backup", &["status", "--json"]).await;
    let json: serde_json::Value = serde_json::from_str(&json_raw).expect("valid storage json");
    assert!(text.contains("Local storage usage"), "{text}");
    assert!(json["total_bytes"].as_u64().unwrap() >= 64);
    assert_eq!(json["buckets"].as_array().unwrap().len(), 7);
    assert!(!text.contains(marker) && !json_raw.contains(marker));
    let cli = crate::commands::handle_cli_storage(true);
    let cli_json: serde_json::Value = serde_json::from_str(&cli).unwrap();
    assert_eq!(cli_json["home"], json["home"]);
    assert_eq!(cli_json["total_bytes"], json["total_bytes"]);
    assert!(crate::commands::handle_cli_storage(false).contains("Local storage usage"));
    assert!(!cli.contains(marker));
}
