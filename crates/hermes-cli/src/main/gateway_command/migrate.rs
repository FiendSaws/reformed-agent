/// `reformed gateway migrate --multiplex [--dry-run] [--json]` for this home: the read-only plan
/// for serving every profile from the default profile's gateway.
fn run_gateway_migrate_here(args: &GatewayArgs) -> ExitCode {
    // Names only: whether each bot credential is set where this command runs, never its value.
    let launch_keys: Vec<&str> = hermes_gateway::multiplex::BOT_CREDENTIALS
        .iter()
        .map(|bot| bot.env_key)
        .chain(std::iter::once("NTFY_TOPIC"))
        .filter(|key| std::env::var(key).is_ok_and(|value| !value.trim().is_empty()))
        .collect();
    ExitCode::from(run_gateway_migrate(
        args,
        &hermes_cli::profiles::profiles_root(),
        &launch_keys,
        hermes_config::managed_scope_dir().as_deref(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    ))
}

/// Prints the plan for the profiles under `root` to `out` and returns the exit status: 0 clean,
/// 3 unresolved, 4 blocked, or 1 when the command is refused or `profiles/` cannot be listed.
fn run_gateway_migrate(
    args: &GatewayArgs,
    root: &Path,
    launch_keys: &[&str],
    managed: Option<&Path>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    if !args.multiplex {
        let _ = writeln!(
            err,
            "Error: `reformed gateway migrate` needs --multiplex, the only migration it plans."
        );
        return 1;
    }
    if args.yes {
        let _ = writeln!(
            err,
            "Error: `reformed gateway migrate --multiplex` only plans so far, so it takes \
             --dry-run, not --yes. Nothing was changed."
        );
        return 1;
    }
    match hermes_gateway::multiplex::plan_migration(root, launch_keys, managed) {
        Ok(plan) => {
            let text = if args.json {
                format!("{}\n", plan.to_json())
            } else {
                plan.render()
            };
            if let Err(error) = out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
                let _ = writeln!(err, "Error: cannot write migration plan: {error}");
                return 1;
            }
            plan.status().exit_code()
        }
        Err(error) => {
            let _ = writeln!(
                err,
                "Error: cannot inspect {}: {error}",
                root.join("profiles").display()
            );
            1
        }
    }
}

#[cfg(test)]
mod gateway_migrate_tests {
    use super::*;

    #[derive(clap::Parser)]
    struct GatewayCli {
        #[command(flatten)]
        args: GatewayArgs,
    }

    /// Runs `reformed gateway <cli>` on `root`: (status, stdout, stderr).
    fn migrate(cli: &[&str], root: &Path, launch_keys: &[&str]) -> (u8, String, String) {
        let args = <GatewayCli as clap::Parser>::try_parse_from(
            std::iter::once("gateway").chain(cli.iter().copied()),
        )
        .expect("valid gateway arguments")
        .args;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let status = run_gateway_migrate(&args, root, launch_keys, None, &mut out, &mut err);
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).expect("UTF-8 output");
        (status, text(out), text(err))
    }

    #[test]
    fn migrate_refuses_without_multiplex_or_with_yes_and_plans_nothing() {
        let root = tempfile::tempdir().unwrap();
        let (status, out, err) = migrate(&["migrate", "--dry-run"], root.path(), &[]);
        assert_eq!((status, out.as_str()), (1, ""));
        assert_eq!(
            err,
            "Error: `reformed gateway migrate` needs --multiplex, the only migration it plans.\n"
        );
        let (status, out, err) = migrate(&["migrate", "--multiplex", "--yes"], root.path(), &[]);
        assert_eq!((status, out.as_str()), (1, ""));
        assert!(err.contains("only plans so far"), "{err}");
    }

    #[test]
    fn migrate_fails_if_the_report_cannot_be_written() {
        let root = tempfile::tempdir().unwrap();
        let args =
            <GatewayCli as clap::Parser>::parse_from(["gateway", "migrate", "--multiplex"]).args;
        let mut err = Vec::new();
        let status = run_gateway_migrate(&args, root.path(), &[], None, &mut &mut [][..], &mut err);
        assert_eq!(status, 1);
        assert!(err.starts_with(b"Error: cannot write migration plan: "));
    }

    #[test]
    fn migrate_prints_the_plan_as_text_or_json_and_exits_with_its_status() {
        let root = tempfile::tempdir().unwrap();
        let (status, out, err) = migrate(&["migrate", "--multiplex"], root.path(), &[]);
        assert_eq!((status, err.as_str()), (0, ""));
        assert!(
            out.starts_with("Multi-profile gateway plan (dry run"),
            "{out}"
        );
        assert!(out.contains("Result: clean (exit 0)"), "{out}");

        let (status, out, _) = migrate(
            &["migrate", "--multiplex", "--dry-run", "--json"],
            root.path(),
            &["SLACK_BOT_TOKEN"],
        );
        assert_eq!(status, 3);
        let plan: serde_json::Value = serde_json::from_str(&out).expect("one JSON document");
        assert_eq!(plan["status"], "unresolved");
        assert_eq!(plan["served"], serde_json::json!(["default"]));
        assert!(out.ends_with("}\n"), "{out}");

        let work = root.path().join("profiles").join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(root.path().join(".env"), "DISCORD_BOT_TOKEN=shared\n").unwrap();
        std::fs::write(work.join(".env"), "DISCORD_BOT_TOKEN=shared\n").unwrap();
        let (status, out, _) = migrate(&["migrate", "--multiplex"], root.path(), &[]);
        assert_eq!(status, 4);
        assert!(out.contains("Result: blocked (exit 4)"), "{out}");
    }

    #[test]
    fn migrate_fails_when_the_profiles_folder_cannot_be_listed() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("profiles"), "not a folder").unwrap();
        let (status, out, err) = migrate(&["migrate", "--multiplex"], root.path(), &[]);
        assert_eq!((status, out.as_str()), (1, ""));
        let expected = format!(
            "Error: cannot inspect {}: ",
            root.path().join("profiles").display()
        );
        assert!(err.starts_with(&expected), "{err}");
    }
}
