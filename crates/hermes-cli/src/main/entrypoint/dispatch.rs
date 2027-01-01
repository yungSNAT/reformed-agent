// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

enum CliDispatchOutcome {
    Exit(ExitCode),
    Result(Result<(), AgentError>),
}

fn finish_dispatch_outcome(outcome: CliDispatchOutcome) -> ExitCode {
    match outcome {
        CliDispatchOutcome::Exit(code) => code,
        CliDispatchOutcome::Result(Ok(())) => ExitCode::SUCCESS,
        CliDispatchOutcome::Result(Err(e)) => {
            eprintln!("Error: {}", e);
            hermes_cli::commands::leave_worktree();
            std::process::exit(1);
        }
    }
}

enum CliDispatchStep {
    Handled(CliDispatchOutcome),
    Unhandled(Box<(Cli, CliCommand)>),
}

fn unwrap_dispatch_outcome(step: CliDispatchStep) -> ExitCode {
    match step {
        CliDispatchStep::Handled(exit) => finish_dispatch_outcome(exit),
        CliDispatchStep::Unhandled(unhandled) => {
            eprintln!("Error: unhandled CLI command: {:?}", unhandled.1);
            ExitCode::FAILURE
        }
    }
}

async fn dispatch_cli_command(
    cli: Cli,
    command: CliCommand,
    preloaded_gateway_config: Option<GatewayConfig>,
) -> ExitCode {
    let (cli, command) =
        match try_dispatch_chat_and_gateway(cli, command, preloaded_gateway_config).await {
            CliDispatchStep::Handled(outcome) => return finish_dispatch_outcome(outcome),
            CliDispatchStep::Unhandled(next) => *next,
        };
    let (cli, command) = match try_dispatch_diagnostics_and_routes(cli, command).await {
        CliDispatchStep::Handled(outcome) => return finish_dispatch_outcome(outcome),
        CliDispatchStep::Unhandled(next) => *next,
    };
    let (cli, command) = match try_dispatch_status_and_accounts(cli, command).await {
        CliDispatchStep::Handled(outcome) => return finish_dispatch_outcome(outcome),
        CliDispatchStep::Unhandled(next) => *next,
    };
    let (cli, command) = match try_dispatch_extensions(cli, command).await {
        CliDispatchStep::Handled(outcome) => return finish_dispatch_outcome(outcome),
        CliDispatchStep::Unhandled(next) => *next,
    };
    let (cli, command) = match try_dispatch_storage_and_migrations(cli, command).await {
        CliDispatchStep::Handled(outcome) => return finish_dispatch_outcome(outcome),
        CliDispatchStep::Unhandled(next) => *next,
    };
    unwrap_dispatch_outcome(try_dispatch_automation_and_misc(cli, command).await)
}

async fn dispatch_chat_command(cli: Cli, args: ChatArgs) -> Result<(), AgentError> {
    let Some(query) = args.query else {
        if !args.yolo {
            return run_interactive(cli).await;
        }
        return Err(AgentError::Config(
            "Interactive chat does not support --yolo. Use /approvals to check the session.".into(),
        ));
    };
    match handle_local_slash_query(cli.clone(), &query).await {
        Ok(true) => Ok(()),
        Ok(false) => run_cli_chat_query(&cli, Some(query), args.preload_skill, args.yolo)
            .await
            .map(exit_on_run_limit),
        Err(err) => Err(err),
    }
}

async fn dispatch_gateway_command(
    cli: Cli,
    args: GatewayArgs,
    preloaded_gateway_config: Option<GatewayConfig>,
) -> CliDispatchOutcome {
    if args.action.as_deref() == Some("ensure") {
        return CliDispatchOutcome::Exit(run_gateway_ensure(&args.timeout));
    }
    if args.action.as_deref() == Some("migrate") {
        return CliDispatchOutcome::Exit(run_gateway_migrate_here(&args));
    }
    let flags = GatewayRunFlags {
        all: args.all,
        force: args.force,
        dry_run: args.dry_run,
        yes: args.yes,
    };
    CliDispatchOutcome::Result(
        run_gateway_with_config(cli, args.action, flags, preloaded_gateway_config).await,
    )
}

async fn dispatch_model_command(cli: Cli, args: ModelArgs) -> Result<(), AgentError> {
    if args.completion_values || args.completion_providers {
        run_model_completion_values(cli, args.completion_providers).await
    } else {
        run_model(cli, args.provider_model).await
    }
}

async fn try_dispatch_chat_and_gateway(
    cli: Cli,
    command: CliCommand,
    preloaded_gateway_config: Option<GatewayConfig>,
) -> CliDispatchStep {
    let outcome = match command {
        CliCommand::Hermes => CliDispatchOutcome::Result(run_interactive(cli).await),
        CliCommand::Chat(args) => {
            CliDispatchOutcome::Result(dispatch_chat_command(cli, args).await)
        }
        CliCommand::Resume(ResumeArgs { session_id }) => {
            CliDispatchOutcome::Result(run_resume(cli, session_id).await)
        }
        CliCommand::Model(args) => {
            CliDispatchOutcome::Result(dispatch_model_command(cli, args).await)
        }
        CliCommand::Tools(args @ ToolsArgs { .. }) => CliDispatchOutcome::Result(
            run_tools(cli, args.action, args.name, args.platform, args.summary).await,
        ),
        CliCommand::ComputerUse(args @ ComputerUseArgs { .. }) => CliDispatchOutcome::Result(
            run_computer_use(args.action, args.json, args.include, args.skip).await,
        ),
        CliCommand::Config(args @ ConfigArgs { .. }) => {
            CliDispatchOutcome::Result(run_config(cli, args.action, args.key, args.value))
        }
        CliCommand::Gateway(args) => {
            dispatch_gateway_command(cli, args, preloaded_gateway_config).await
        }
        CliCommand::Up(UpArgs { force, dry_run }) => {
            CliDispatchOutcome::Result(run_up(force, dry_run).await)
        }
        CliCommand::Setup(SetupArgs { portal }) => CliDispatchOutcome::Result(if portal {
            run_portal(cli, Some("setup".to_string())).await
        } else {
            run_setup(cli).await
        }),
        CliCommand::Portal(PortalArgs { action }) => {
            CliDispatchOutcome::Result(run_portal(cli, action).await)
        }
        other => return CliDispatchStep::Unhandled(Box::new((cli, other))),
    };
    CliDispatchStep::Handled(outcome)
}

async fn dispatch_systems_command(cli: Cli, args: SystemsArgs) -> Result<(), AgentError> {
    hermes_cli::systems::handle_cli_systems(hermes_cli::systems::SystemsCliOptions {
        config_dir: cli.config_dir,
        action: args.action,
        topic: args.topic,
        json_only: args.json,
        output: args.output,
        host: args.host,
        port: args.port,
        once: args.once,
    })
    .await
}

async fn try_dispatch_diagnostics_and_routes(cli: Cli, command: CliCommand) -> CliDispatchStep {
    let result = match command {
        CliCommand::Billing(BillingArgs { args }) => run_billing(args).await,
        CliCommand::Doctor(args @ DoctorArgs { .. }) => {
            run_doctor(
                cli,
                args.deep,
                args.self_heal,
                args.snapshot,
                args.snapshot_path,
                args.bundle,
            )
            .await
        }
        CliCommand::Update(UpdateArgs { apply, .. }) => run_update(apply).await,
        CliCommand::EliteCheck(EliteCheckArgs { json, strict }) => {
            run_elite_check(cli, json, strict).await
        }
        CliCommand::Systems(args) => dispatch_systems_command(cli, args).await,
        CliCommand::VerifyProvenance(args @ VerifyProvenanceArgs { .. }) => {
            run_verify_provenance(cli, args.path, args.signature, args.strict, args.json).await
        }
        CliCommand::RotateProvenanceKey(RotateProvenanceKeyArgs { json }) => {
            run_rotate_provenance_key(cli, json)
        }
        CliCommand::RouteLearning(RouteLearningArgs { action, json }) => {
            run_route_learning(cli, action, json)
        }
        CliCommand::RouteHealth(RouteHealthArgs { action, json }) => {
            run_route_health(cli, action, json)
        }
        CliCommand::RouteAutotune(args @ RouteAutotuneArgs { .. }) => {
            run_route_autotune(cli, args.action, args.apply, args.strict, args.json)
        }
        CliCommand::IncidentPack(args @ IncidentPackArgs { .. }) => {
            run_incident_pack(cli, args.snapshot, args.output, args.json)
        }
        other => return CliDispatchStep::Unhandled(Box::new((cli, other))),
    };
    CliDispatchStep::Handled(CliDispatchOutcome::Result(result))
}

async fn dispatch_profile_command(cli: Cli, args: ProfileArgs) -> Result<(), AgentError> {
    run_profile(
        cli,
        args.action,
        args.name,
        args.secondary,
        args.output,
        args.import_name,
        args.alias_name,
        args.remove,
        args.yes,
        args.clone,
        args.clone_all,
        args.clone_from,
        args.no_alias,
        args.no_skills,
    )
    .await
}

async fn dispatch_debug_command(cli: Cli, args: DebugArgs) -> Result<(), AgentError> {
    run_debug(
        cli,
        args.action,
        args.url,
        args.lines,
        args.expire,
        args.local,
        args.yes,
    )
    .await
}

async fn dispatch_auth_command(cli: Cli, args: AuthArgs) -> Result<(), AgentError> {
    run_auth(
        cli,
        args.action,
        args.provider,
        args.target,
        args.auth_type,
        args.label,
        args.api_key,
        args.qr,
    )
    .await
}

async fn try_dispatch_status_and_accounts(cli: Cli, command: CliCommand) -> CliDispatchStep {
    let result = match command {
        CliCommand::Status => run_status(cli),
        CliCommand::Kanban(KanbanArgs { args }) => run_kanban(cli, args).await,
        CliCommand::Dashboard(args @ DashboardArgs { .. })
        | CliCommand::Serve(args @ DashboardArgs { .. }) => {
            run_dashboard(cli, args.host, args.port, args.no_open).await
        }
        CliCommand::DesktopGateway(_) => run_desktop_gateway(&cli).await,
        CliCommand::Debug(args) => dispatch_debug_command(cli, args).await,
        CliCommand::Logs(LogsArgs { lines, follow }) => run_logs(cli, lines, follow).await,
        CliCommand::Profile(args) => dispatch_profile_command(cli, args).await,
        CliCommand::Auth(args) => dispatch_auth_command(cli, args).await,
        CliCommand::Secrets(args @ SecretsArgs { .. }) => {
            run_secrets(cli, args.action, args.provider, args.value, args.show).await
        }
        CliCommand::Login(LoginArgs { provider }) => {
            run_auth(
                cli,
                Some("login".to_string()),
                provider,
                None,
                None,
                None,
                None,
                false,
            )
            .await
        }
        CliCommand::Logout(LogoutArgs { provider }) => {
            run_auth(
                cli,
                Some("logout".to_string()),
                provider,
                None,
                None,
                None,
                None,
                false,
            )
            .await
        }
        other => return CliDispatchStep::Unhandled(Box::new((cli, other))),
    };
    CliDispatchStep::Handled(CliDispatchOutcome::Result(result))
}
