#[test]
fn cli_parse_storage_command_defaults_and_json_flag() {
    use clap::Parser;

    let plain = Cli::try_parse_from(["reformed", "storage"]).expect("parse storage");
    assert!(matches!(
        plain.command,
        Some(CliCommand::Storage(hermes_cli::cli::StorageArgs { json: false }))
    ));

    let json_cli =
        Cli::try_parse_from(["reformed", "storage", "--json"]).expect("parse storage --json");
    assert!(matches!(
        json_cli.command,
        Some(CliCommand::Storage(hermes_cli::cli::StorageArgs { json: true }))
    ));
}

#[tokio::test]
async fn run_main_with_cli_storage_succeeds_for_text_and_json() {
    use clap::Parser;

    let _guard = env_lock_async().await;
    let prev_home = std::env::var_os("HERMES_HOME");
    let home = tempfile::tempdir().expect("tempdir");
    std::fs::write(home.path().join("sessions.db"), vec![b's'; 32]).unwrap();

    for args in [
        vec!["reformed", "--config-dir", home.path().to_str().unwrap(), "storage"],
        vec![
            "reformed",
            "--config-dir",
            home.path().to_str().unwrap(),
            "storage",
            "--json",
        ],
    ] {
        let cli = Cli::try_parse_from(args).expect("parse storage cli");
        assert_eq!(run_main_with_cli(cli).await, ExitCode::SUCCESS);
    }

    match prev_home {
        Some(val) => std::env::set_var("HERMES_HOME", val),
        None => std::env::remove_var("HERMES_HOME"),
    }
}
