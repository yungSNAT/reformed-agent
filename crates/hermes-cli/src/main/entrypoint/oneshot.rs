// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

struct CliStartupEnv {
    preloaded_gateway_config: Option<GatewayConfig>,
    oneshot_auth_model_hint: Option<String>,
}

type ChatQueryResult = Result<Option<(i32, String)>, AgentError>;

async fn run_cli_chat_query(
    cli: &Cli,
    query: Option<String>,
    skill: Option<String>,
    yolo: bool,
) -> ChatQueryResult {
    hermes_cli::commands::handle_cli_chat_with_output(
        query,
        skill,
        yolo,
        cli.model.clone(),
        cli.provider.clone(),
        cli.allow_tools,
        cli.output_format,
    )
    .await
}

fn is_interactive_tui(cli: &Cli, effective_command: &CliCommand) -> bool {
    match effective_command {
        CliCommand::Hermes | CliCommand::Resume(_) => true,
        CliCommand::Chat(args) => {
            cli.oneshot.is_none() && args.query.is_none() && args.query_file.is_none()
        }
        _ => false,
    }
}

fn hydrate_cli_config_and_route_env(cli: &Cli) -> (Option<GatewayConfig>, bool) {
    let loaded_config = load_config(cli.config_dir.as_deref()).ok();
    if let Some(cfg) = loaded_config.as_ref() {
        let applied = hydrate_env_from_config(cfg);
        tracing::debug!(
            applied_env_vars = applied,
            "Hydrated environment from config.yaml"
        );
    }
    let route_autotune_applied = apply_route_autotune_env_overrides(cli);
    if !route_autotune_applied.is_empty() {
        tracing::debug!(
            applied_env_vars = ?route_autotune_applied,
            "Hydrated environment from route-autotune overrides"
        );
    }
    (loaded_config, route_autotune_applied.is_empty())
}

async fn init_cli_environment(
    cli: &Cli,
    effective_command: &mut CliCommand,
) -> Result<CliStartupEnv, ExitCode> {
    cli.run_limits.install();
    // Load `.env` before tracing and vault hydration so telemetry and proxy
    // settings in `.env` take effect before either initializes.
    hermes_config::loader::load_dotenv();
    init_tracing(cli.verbose, is_interactive_tui(cli, effective_command));
    if let Err(err) = hydrate_provider_env_from_vault_for_cli(cli).await {
        tracing::warn!("Secret-vault hydration skipped: {}", err);
    }
    let (loaded_config, route_env_unchanged) = hydrate_cli_config_and_route_env(cli);
    let oneshot_auth_model_hint = cli.oneshot.as_ref().and_then(|_| {
        cli.model
            .clone()
            .or_else(|| loaded_config.as_ref().and_then(|cfg| cfg.model.clone()))
    });
    // After every `.env` file and the config, which can name another working folder.
    if let Err(err) =
        hermes_cli::commands::start_in_worktree(cli, effective_command, loaded_config.as_ref())
    {
        eprintln!("Error: {err}");
        return Err(ExitCode::FAILURE);
    }
    let had_nous_api_key = std::env::var_os("NOUS_API_KEY").is_some();
    if let Err(err) = scrub_unusable_nous_api_key_for_oauth_state() {
        tracing::warn!("Nous API-key scrub skipped: {}", err);
    }
    let nous_key_scrubbed = had_nous_api_key && std::env::var_os("NOUS_API_KEY").is_none();
    let preloaded_gateway_config = (route_env_unchanged && !nous_key_scrubbed)
        .then_some(loaded_config)
        .flatten();
    tracing::debug!("Hermes Agent starting");
    Ok(CliStartupEnv {
        preloaded_gateway_config,
        oneshot_auth_model_hint,
    })
}

async fn run_oneshot_app_runtime(cli: &Cli, prompt: &str) -> ExitCode {
    refuse_query_options(
        cli,
        "do not apply to one-shot runs that HERMES_ONESHOT_APP_RUNTIME or HERMES_QUORUM_AUTO_ARM sends to the app runtime. Unset them to use the flags",
    );
    let mut app = match App::new(cli.clone()).await {
        Ok(app) => app,
        Err(err) => {
            eprintln!("Error: {}", err);
            std::process::exit(1);
        }
    };
    if let Err(err) = app.handle_input(prompt).await {
        eprintln!("Error: {}", err);
        // `exit` skips destructors; dropping the app releases any
        // cloud browser session its tools hold.
        drop(app);
        std::process::exit(1);
    }
    print_app_oneshot_result(&app);
    ExitCode::SUCCESS
}

async fn run_oneshot_mode(
    cli: &Cli,
    effective_command: CliCommand,
    prompt: &str,
    model_hint: Option<&str>,
) -> ExitCode {
    match handle_local_slash_query(cli.clone(), prompt).await {
        Ok(true) => return ExitCode::SUCCESS,
        Ok(false) => {}
        Err(err) => {
            eprintln!("Error: {}", err);
            std::process::exit(1);
        }
    }
    if oneshot_should_use_app_runtime(prompt) {
        return run_oneshot_app_runtime(cli, prompt).await;
    }
    let (skill, yolo) = match effective_command {
        CliCommand::Chat(args) => (args.preload_skill, args.yolo),
        _ => (None, false),
    };
    let mut result = run_cli_chat_query(cli, Some(prompt.to_owned()), skill.clone(), yolo).await;
    // Interactive auth repair can prompt and write human-readable output.
    if let (hermes_cli::cli::QueryOutput::Text, Err(err)) = (cli.output_format, &result) {
        if let Some(provider) =
            oneshot_auto_verify_oauth_provider(err, cli.provider.as_deref(), model_hint)
        {
            result =
                retry_oneshot_oauth_repair(cli, &provider, prompt, skill, yolo, model_hint).await;
        }
    }
    if let Err(e) = result.map(exit_on_run_limit) {
        eprintln!("Error: {}", e);
        hermes_cli::commands::leave_worktree();
        std::process::exit(1);
    }
    ExitCode::SUCCESS
}

async fn retry_oneshot_oauth_repair(
    cli: &Cli,
    provider: &str,
    prompt: &str,
    skill: Option<String>,
    yolo: bool,
    model_hint: Option<&str>,
) -> ChatQueryResult {
    eprintln!(
        "Detected OAuth auth failure for provider '{}' in one-shot mode; running `reformed auth verify {}` and retrying once...",
        provider, provider
    );
    if let Err(verify_err) = run_auth(
        cli.clone(),
        Some("verify".to_string()),
        Some(provider.to_owned()),
        None,
        None,
        None,
        None,
        false,
    )
    .await
    {
        eprintln!(
            "Warning: automatic `auth verify {}` failed: {}",
            provider, verify_err
        );
    }
    if let Err(hydrate_err) = hydrate_provider_env_from_vault_for_cli(cli).await {
        eprintln!(
            "Warning: automatic credential hydration after `auth verify {}` failed: {}",
            provider, hydrate_err
        );
    }
    let result = run_cli_chat_query(cli, Some(prompt.to_owned()), skill.clone(), yolo).await;
    try_oneshot_oauth_login_retry(cli, provider, prompt, skill, yolo, model_hint, result).await
}

async fn try_oneshot_oauth_login_retry(
    cli: &Cli,
    provider: &str,
    prompt: &str,
    skill: Option<String>,
    yolo: bool,
    model_hint: Option<&str>,
    result: ChatQueryResult,
) -> ChatQueryResult {
    let Some((login_provider, force_fresh)) = result.as_ref().err().and_then(|retry_err| {
        oneshot_auto_verify_oauth_provider(retry_err, Some(provider), model_hint)
            .map(|p| (p, oneshot_auth_requires_fresh_login(retry_err)))
    }) else {
        return result;
    };
    // Every provider that reaches here supports `auth login`.
    if !oneshot_login_prompt_available() {
        eprintln!(
            "OAuth still invalid for provider '{}', but this process is not attached to an interactive terminal. Run `reformed auth login {}` in a real terminal, then retry.",
            login_provider, login_provider
        );
        return result;
    }
    let freshness = if force_fresh { "fresh " } else { "" };
    eprintln!(
        "OAuth still invalid for provider '{}'; launching `reformed auth login {}` for a {}login and retrying once...",
        login_provider, login_provider, freshness
    );
    let login_result =
        run_oneshot_oauth_login_repair(cli.clone(), &login_provider, force_fresh).await;
    let retry_fut = run_cli_chat_query(cli, Some(prompt.to_owned()), skill, yolo);
    finish_oneshot_oauth_login_repair(cli, &login_provider, login_result, result, retry_fut).await
}

async fn finish_oneshot_oauth_login_repair<T>(
    cli: &Cli,
    login_provider: &str,
    login_result: Result<(), AgentError>,
    previous: Result<T, AgentError>,
    retry_fut: impl std::future::Future<Output = Result<T, AgentError>>,
) -> Result<T, AgentError> {
    if let Err(login_err) = login_result {
        eprintln!(
            "Warning: automatic `auth login {}` failed: {}",
            login_provider, login_err
        );
        eprintln!(
            "Action required: run `reformed auth login {}` in a real terminal, then retry this command.",
            login_provider
        );
        return previous;
    }
    if let Err(hydrate_err) = hydrate_provider_env_from_vault_for_cli(cli).await {
        eprintln!(
            "Warning: automatic credential hydration after `auth login {}` failed: {}",
            login_provider, hydrate_err
        );
    }
    retry_fut.await
}

fn resolve_chat_stdin_query(effective_command: CliCommand) -> CliCommand {
    let CliCommand::Chat(mut args) = effective_command else {
        return effective_command;
    };
    let stdin = std::io::stdin().lock();
    let reads_stdin = args
        .query_file
        .as_deref()
        .map_or(args.query.as_deref() == Some("-"), |path| {
            path.as_os_str() == "-"
        });
    hermes_cli::commands::announce_stdin_prompt(
        reads_stdin && stdin.is_terminal(),
        std::io::stderr(),
    );
    let (result, error_code) = match args.query_file.as_deref() {
        Some(path) => (
            hermes_cli::commands::read_chat_query_file(path, stdin).map(Some),
            2,
        ),
        None => (hermes_cli::commands::read_chat_query(args.query, stdin), 1),
    };
    match result {
        Ok(query) => {
            args.query = query;
            CliCommand::Chat(args)
        }
        Err(e) => {
            eprintln!("Error: {}", e);
            std::process::exit(error_code);
        }
    }
}
