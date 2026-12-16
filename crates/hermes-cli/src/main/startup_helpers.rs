fn auth_error_message(err: &AgentError) -> Option<String> {
    match err {
        AgentError::LlmApi(msg)
        | AgentError::Config(msg)
        | AgentError::ToolExecution(msg)
        | AgentError::Gateway(msg)
        | AgentError::AuthFailed(msg) => Some(msg.to_ascii_lowercase()),
        _ => None,
    }
}

fn oneshot_auth_is_refreshable(message: &str) -> bool {
    message.contains("401")
        || message.contains("403")
        || message.contains("unauthorized")
        || message.contains("invalid token")
        || message.contains("token_invalidated")
        || message.contains("token expired")
        || message.contains("authentication failed")
        || message.contains("authentication token has been invalidated")
        || message.contains("invalid_grant")
        || message.contains("expired")
}

fn oneshot_auth_requires_fresh_login(err: &AgentError) -> bool {
    let Some(message) = auth_error_message(err) else {
        return false;
    };
    message.contains("token_invalidated")
        || message.contains("authentication token has been invalidated")
        || message.contains("invalid_grant")
        || message.contains("refresh token")
        || message.contains("stored nous auth state is invalid")
        || message.contains("missing refresh token")
}

fn oneshot_login_prompt_available() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

fn infer_oauth_provider_from_error_message(message: &str) -> Option<String> {
    if message.contains("portal.nousresearch.com")
        || message.contains("inference-api.nousresearch.com")
        || message.contains(" provider nous")
        || message.contains("nous:")
    {
        return Some("nous".to_string());
    }
    if message.contains("console.anthropic.com")
        || message.contains("claude.ai")
        || message.contains("anthropic")
    {
        return Some("anthropic".to_string());
    }
    if message.contains("chat.qwen.ai") || message.contains("dashscope") || message.contains("qwen")
    {
        return Some("qwen-oauth".to_string());
    }
    if message.contains("oauth2.googleapis.com")
        || message.contains("googleapis.com")
        || message.contains("gemini")
        || message.contains("google")
    {
        return Some("google-gemini-cli".to_string());
    }
    if message.contains("auth.openai.com")
        || message.contains("chatgpt.com")
        || message.contains("openai")
        || message.contains("codex")
    {
        if message.contains("codex") || message.contains("chatgpt.com") {
            return Some("openai-codex".to_string());
        }
        return Some("openai".to_string());
    }
    None
}

async fn run_fresh_openai_oneshot_login_with<F, Fut>(
    cli: &Cli,
    provider: &str,
    login: F,
) -> Result<(), AgentError>
where
    F: FnOnce(&str) -> Fut,
    Fut: std::future::Future<Output = Result<hermes_cli::auth::CodexAuthState, AgentError>>,
{
    let provider = normalize_auth_provider(provider);
    let token_store = FileTokenStore::new(secret_vault_path_for_cli(cli)).await?;
    token_store.remove(&provider).await?;
    let _ = clear_provider_auth_state_async(&provider).await?;
    let manager = AuthManager::new(token_store);
    type SaveAuthStateFn = fn(&hermes_cli::auth::CodexAuthState) -> Result<PathBuf, AgentError>;
    let (label, save_state): (&str, SaveAuthStateFn) = match provider.as_str() {
        "openai" => ("OpenAI OAuth", save_openai_auth_state),
        "openai-codex" => ("OpenAI Codex OAuth", save_codex_auth_state),
        _ => {
            return Err(AgentError::Config(format!(
                "fresh OpenAI one-shot login does not support provider '{}'",
                provider
            )));
        }
    };
    let state = login(&provider).await?;
    let auth_path = save_state(&state)?;
    let expires_at = state
        .tokens
        .expires_in
        .filter(|secs| *secs > 0)
        .map(hermes_core::time::now_plus_secs);
    manager
        .save_credential(OAuthCredential {
            provider: provider.clone(),
            access_token: state.tokens.access_token,
            refresh_token: state.tokens.refresh_token,
            token_type: "bearer".to_string(),
            scope: None,
            expires_at,
        })
        .await?;
    println!("{label} fresh login complete; credential saved as provider '{provider}'.");
    println!("Saved OAuth state: {}", auth_path.display());
    Ok(())
}

async fn run_fresh_openai_oneshot_login(cli: &Cli, provider: &str) -> Result<(), AgentError> {
    run_fresh_openai_oneshot_login_with(cli, provider, |p| {
        let is_openai = p == "openai";
        async move {
            if is_openai {
                login_openai_device_code(CodexDeviceCodeOptions::default()).await
            } else {
                login_openai_codex_device_code(CodexDeviceCodeOptions::default()).await
            }
        }
    })
    .await
}

async fn run_oneshot_oauth_login_repair(
    cli: Cli,
    provider: &str,
    force_fresh: bool,
) -> Result<(), AgentError> {
    let provider = normalize_auth_provider(provider);
    if force_fresh && matches!(provider.as_str(), "openai" | "openai-codex") {
        return run_fresh_openai_oneshot_login(&cli, &provider).await;
    }
    run_auth(
        cli,
        Some("login".to_string()),
        Some(provider),
        None,
        None,
        None,
        None,
        false,
    )
    .await
}

fn query_is_local_slash_command(query: &str) -> bool {
    query.trim_start().starts_with('/')
}

fn env_truthy(key: &str) -> bool {
    std::env::var(key)
        .ok()
        .map(|raw| {
            matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on" | "auto"
            )
        })
        .unwrap_or(false)
}

// These commands run before the one-shot branch, so -z does not turn them into queries.
// `gateway migrate` also skips the start-up that loads `.env` and writes under the home: its
// plan is read-only.
fn runs_before_oneshot(command: &CliCommand) -> bool {
    matches!(
        command,
        CliCommand::ImportHermesSessions(_)
            | CliCommand::Audit(_)
            | CliCommand::Migrate(_)
            | CliCommand::ImportAgent(_)
            | CliCommand::Bench(_)
            | CliCommand::SloRollback(_)
            | CliCommand::SessionEval(_)
            | CliCommand::Policy(_)
    ) || matches!(command, CliCommand::Gateway(args) if args.action.as_deref() == Some("migrate"))
}

fn oneshot_should_use_app_runtime(query: &str) -> bool {
    !query_is_local_slash_command(query)
        && (env_truthy("HERMES_ONESHOT_APP_RUNTIME") || env_truthy("HERMES_QUORUM_AUTO_ARM"))
}

fn print_app_oneshot_result(app: &App) {
    if let Some(reply) = app.messages.iter().rev().find_map(|message| {
        (message.role == MessageRole::Assistant)
            .then_some(message.content.as_deref())
            .flatten()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    }) {
        println!("{}", reply);
    }
}

/// Exit 3 after `--max-turns` or `--max-cost` stopped a query run, 1 when `--max-cost` could
/// not be enforced, or 0 after a cost cap set only in config stopped it; no other query-run
/// outcome uses 3 (`gateway ensure` keeps upstream's own
/// codes).
fn exit_on_run_limit(stop: Option<(i32, String)>) {
    if let Some((code, line)) = stop {
        eprintln!("{line}");
        std::process::exit(code);
    }
}

/// Exit 1 when `--max-turns` or `--max-cost` was given to a run they cannot limit, rather than
/// run it without them.
fn refuse_run_limits(limits: hermes_cli::cli::RunLimitArgs, why: &str) {
    if limits.any() {
        eprintln!("Error: --max-turns and --max-cost {why}.");
        std::process::exit(1);
    }
}

async fn handle_local_slash_query(cli: Cli, query: &str) -> Result<bool, AgentError> {
    if !query_is_local_slash_command(query) {
        return Ok(false);
    }
    // `/init` and skill commands can start the model loop there, which reads neither flag.
    refuse_run_limits(
        cli.run_limits,
        "do not apply to a slash command, which runs in the app runtime",
    );
    let mut app = App::new(cli).await?;
    app.handle_input(query).await?;
    Ok(true)
}

fn oneshot_auto_verify_oauth_provider(
    err: &AgentError,
    provider_override: Option<&str>,
    model_override: Option<&str>,
) -> Option<String> {
    let message = auth_error_message(err)?;

    if !oneshot_auth_is_refreshable(&message) {
        return None;
    }

    let mut candidates: Vec<String> = Vec::new();
    if let Some(raw_provider) = provider_override.map(str::trim).filter(|v| !v.is_empty()) {
        candidates.push(normalize_auth_provider(raw_provider));
    }
    if let Some(raw_model_provider) = model_override
        .and_then(|m| m.split_once(':').map(|(provider, _)| provider.trim()))
        .filter(|v| !v.is_empty())
    {
        candidates.push(normalize_auth_provider(raw_model_provider));
    }
    if let Some(from_message) = infer_oauth_provider_from_error_message(&message) {
        candidates.push(from_message);
    }

    let mut seen = HashSet::new();
    for candidate in candidates {
        let normalized = normalize_auth_provider(&candidate);
        if !seen.insert(normalized.clone()) {
            continue;
        }
        if provider_supports_oauth(&normalized) {
            return Some(normalized);
        }
    }
    None
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "startup_helpers_coverage_gen.rs"]
mod coverage_gen_main_startup_helpers;
