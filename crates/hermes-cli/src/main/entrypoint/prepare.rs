// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn prepare_cli(cli: &mut Cli) -> Result<(CliCommand, bool), ExitCode> {
    let effective_command = cli.effective_command();
    let runs_before_oneshot = validate_cli_flags(cli, &effective_command)?;
    resolve_cli_home(cli, &effective_command);
    if !runs_before_oneshot {
        apply_session_startup_env(cli, &effective_command);
    }
    Ok((effective_command, runs_before_oneshot))
}

fn refuse_invalid_oneshot_combinations(cli: &Cli, effective_command: &CliCommand) {
    if cli.oneshot.is_some() && matches!(effective_command, CliCommand::Resume(_)) {
        eprintln!(
            "Error: `resume` cannot be combined with -z/--oneshot, which starts a fresh session \
             without the saved history. Run `reformed resume <id>` in a terminal instead."
        );
        std::process::exit(1);
    }
    if cli.oneshot.is_some() && matches!(effective_command, CliCommand::Policy(_)) {
        eprintln!("Error: `policy` cannot be combined with -z/--oneshot.");
        std::process::exit(1);
    }
}

fn validate_cli_flags(cli: &Cli, effective_command: &CliCommand) -> Result<bool, ExitCode> {
    if matches!(effective_command, CliCommand::Gateway(args) if args.multiplex && args.action.as_deref() != Some("migrate"))
    {
        eprintln!("Error: --multiplex is only valid with 'gateway migrate'.");
        return Err(ExitCode::FAILURE);
    }
    let runs_before_oneshot = runs_before_oneshot(effective_command)
        || matches!(effective_command, CliCommand::Storage(_));
    if cli.worktree.is_some() && (runs_before_oneshot || !cli.holds_conversation()) {
        eprintln!("Error: --worktree applies only to `reformed`, `chat`, `resume` and `-z`.");
        return Err(ExitCode::FAILURE);
    }
    if (cli.oneshot.is_none() || runs_before_oneshot)
        && !matches!(
            effective_command,
            CliCommand::Chat(args) if args.query.is_some() || args.query_file.is_some()
        )
    {
        refuse_query_options(
            cli,
            "apply only to query runs (`-z`, `chat --query` or `chat --query-file`)",
        );
    }
    refuse_invalid_oneshot_combinations(cli, effective_command);
    Ok(runs_before_oneshot)
}

fn resolve_cli_home(cli: &mut Cli, effective_command: &CliCommand) {
    let is_pre_home = matches!(
        effective_command,
        CliCommand::Policy(_) | CliCommand::Audit(_) | CliCommand::ImportHermesSessions(_)
    );
    // Before --profile, which names a folder under the home this selects, and
    // before anything writes to it. --config-dir names the home itself.
    if is_pre_home {
        return;
    }
    if cli.config_dir.is_none() {
        match hermes_config::select_home_at_start() {
            Ok(notice) => notice.into_iter().for_each(|notice| eprintln!("{notice}")),
            Err(refusal) => {
                eprintln!("{refusal}");
                std::process::exit(1);
            }
        }
    }
    if let Some(name) = cli.profile.as_deref() {
        if cli.config_dir.is_some() {
            eprintln!("Error: --profile and --config-dir each choose the home; give one of them.");
            std::process::exit(1);
        }
        match hermes_cli::profiles::profile_home(name) {
            Ok(home) => std::env::set_var("HERMES_HOME", home),
            Err(error) => {
                eprintln!("Error: {error}");
                std::process::exit(1);
            }
        }
    }
    if let Some(config_dir) = cli.config_dir.as_deref() {
        std::env::set_var("HERMES_HOME", config_dir);
    }
    hermes_config::normalize_hermes_home_env();
    // Entering a worktree changes the process folder, and a relative home with it.
    // A home that still needs a profile choice stays unnamed, so the check below
    // refuses it.
    let home = hermes_config::hermes_home();
    if home.is_relative() && !hermes_config::paths::needs_profile_choice() {
        if let Ok(home) = std::path::absolute(&home) {
            std::env::set_var("HERMES_HOME", home);
        }
    }
    // The flag's later readers get the folder the environment now names, so a
    // quoted `~/x` is one folder for the configuration and for the state.
    if let (Some(config_dir), Ok(home)) = (cli.config_dir.as_mut(), std::env::var("HERMES_HOME")) {
        *config_dir = home;
    }
}

fn command_starts_session(cli: &Cli, effective_command: &CliCommand) -> bool {
    cli.oneshot.is_some()
        || matches!(
            effective_command,
            CliCommand::Hermes
                | CliCommand::Chat(_)
                | CliCommand::Resume(_)
                | CliCommand::Up(_)
                | CliCommand::Dashboard(_)
                | CliCommand::Serve(_)
                | CliCommand::DesktopGateway(_)
        )
        || matches!(effective_command, CliCommand::Mcp(args) if args.action.as_deref() == Some("serve"))
        || matches!(effective_command, CliCommand::Acp(args) if matches!(
            acp_action_from_flags(args.action.clone(), args.check, args.setup, args.setup_browser, args.version).as_deref(),
            Some("start" | "restart")
        ))
        || matches!(effective_command, CliCommand::Gateway(args) if matches!(args.action.as_deref(), None | Some("run" | "start" | "restart" | "ensure" | "install")))
}

fn apply_session_startup_env(cli: &Cli, effective_command: &CliCommand) {
    if command_starts_session(cli, effective_command)
        && hermes_cli::profiles::needs_profile_choice(cli)
    {
        eprintln!("{}", hermes_config::paths::profile_choice_message());
        std::process::exit(2);
    }
    if cli.ignore_user_config {
        std::env::set_var("HERMES_IGNORE_USER_CONFIG", "1");
    }
    if cli.ignore_rules {
        std::env::set_var("HERMES_IGNORE_RULES", "1");
        std::env::set_var("HERMES_AGENT_SKIP_CONTEXT_FILES", "1");
    }
}
