// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn run_policy_command(cli: &Cli, args: PolicyArgs) -> ExitCode {
    if let Err(error) =
        hermes_cli::policy_cli::handle_cli_policy(hermes_cli::policy_cli::PolicyCliOptions {
            action: args.action,
            file: args.file,
            mode: args.mode,
            provider: cli.provider.clone(),
            json: args.json,
        })
    {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
    ExitCode::SUCCESS
}

fn run_audit_command(args: AuditArgs) -> ExitCode {
    let AuditSubcommand::VerifyLedger {
        path,
        expected_checkpoint,
        json,
    } = args.command;
    let (code, output) =
        hermes_cli::commands::run_verify_ledger(&path, expected_checkpoint.as_deref(), json);
    println!("{output}");
    if code != 0 {
        std::process::exit(code);
    }
    ExitCode::SUCCESS
}

fn run_import_hermes_sessions_command(cli: &Cli, args: ImportHermesSessionsArgs) -> ExitCode {
    // The import writes to the new folder --profile-dir names; a named profile's home
    // already exists, so --profile or --config-dir would be silently ignored here.
    if cli.profile.is_some() || cli.config_dir.is_some() {
        eprintln!(
            "Error: --profile and --config-dir do not apply to import-hermes-sessions, which writes to --profile-dir."
        );
        std::process::exit(1);
    }
    match hermes_cli::commands::import_hermes_sessions(&args.export, &args.profile_dir) {
        Ok(summary) => println!(
            "Imported {} sessions with {} active messages into {}. Excluded {} inactive or metadata rows.",
            summary.sessions, summary.messages, args.profile_dir.display(), summary.excluded_rows,
        ),
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
    }
    ExitCode::SUCCESS
}

fn run_migrate_command(args: MigrateArgs) -> ExitCode {
    let from = args
        .from
        .unwrap_or_else(hermes_cli::commands::default_hermes_home);
    let to = args.to.unwrap_or_else(hermes_config::hermes_home);
    let request = hermes_cli::commands::MigrateRequest {
        from: &from,
        to: &to,
        apply: args.apply,
        into_existing: args.into_existing,
    };
    match hermes_cli::commands::migrate_hermes(&request) {
        Ok(report) => {
            for line in &report.lines {
                println!("{line}");
            }
            if report.failed {
                std::process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
    }
    ExitCode::SUCCESS
}

fn run_import_agent_command(args: ImportAgentArgs) -> ExitCode {
    let code = run_import_agent_with(
        args.agent,
        args.source,
        args.apply,
        hermes_cli::agent_import::default_source_dir,
    );
    if code != 0 {
        std::process::exit(code);
    }
    ExitCode::SUCCESS
}

fn run_bench_command(args: BenchArgs) -> ExitCode {
    match hermes_cli::commands::run_offline_bench(args.iterations)
        .and_then(|r| hermes_cli::commands::format_bench_report(&r, args.json))
    {
        Ok(rendered) => println!("{rendered}"),
        Err(err) => {
            eprintln!("Error: {err}");
            std::process::exit(2);
        }
    }
    ExitCode::SUCCESS
}

async fn run_slo_rollback_command(args: hermes_cli::cli::SloRollbackArgs) -> ExitCode {
    let options = hermes_cli::commands::SloRollbackOptions {
        repo_root: args.repo_root,
        check_cmd: args.check_cmd,
        rollback_cmd: args.rollback_cmd,
        dry_run: args.dry_run,
        report_path: args.report_path,
        json: args.json,
    };
    match hermes_cli::commands::run_slo_rollback_cli(options).await {
        Ok(false) => ExitCode::SUCCESS,
        Ok(true) => std::process::exit(1),
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
    }
}

fn run_session_eval_command(args: hermes_cli::cli::SessionEvalArgs) -> ExitCode {
    let options = hermes_cli::commands::SessionEvalOptions {
        sessions_dir: args.sessions_dir,
        max_sessions: args.max_sessions,
        out_json: args.out_json,
        json: args.json,
    };
    if let Err(error) = hermes_cli::commands::run_session_eval_cli(options) {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
    ExitCode::SUCCESS
}

async fn try_dispatch_storage_and_migrations(cli: Cli, command: CliCommand) -> CliDispatchStep {
    let outcome = match command {
        CliCommand::Backup(BackupArgs { output }) => {
            CliDispatchOutcome::Result(hermes_cli::commands::handle_cli_backup(output).await)
        }
        CliCommand::Storage(hermes_cli::cli::StorageArgs { json }) => {
            println!("{}", hermes_cli::commands::handle_cli_storage(json));
            CliDispatchOutcome::Result(Ok(()))
        }
        CliCommand::Import(ImportArgs { path, yes }) => {
            CliDispatchOutcome::Result(hermes_cli::commands::handle_cli_import(path, yes).await)
        }
        CliCommand::Policy(args) => CliDispatchOutcome::Exit(run_policy_command(&cli, args)),
        CliCommand::Audit(args) => CliDispatchOutcome::Exit(run_audit_command(args)),
        CliCommand::ImportHermesSessions(args) => {
            CliDispatchOutcome::Exit(run_import_hermes_sessions_command(&cli, args))
        }
        CliCommand::Migrate(args) => CliDispatchOutcome::Exit(run_migrate_command(args)),
        CliCommand::ImportAgent(args) => CliDispatchOutcome::Exit(run_import_agent_command(args)),
        CliCommand::Bench(args) => CliDispatchOutcome::Exit(run_bench_command(args)),
        CliCommand::SloRollback(args) => {
            CliDispatchOutcome::Exit(run_slo_rollback_command(args).await)
        }
        CliCommand::SessionEval(args) => CliDispatchOutcome::Exit(run_session_eval_command(args)),
        other => return CliDispatchStep::Unhandled(Box::new((cli, other))),
    };
    CliDispatchStep::Handled(outcome)
}

async fn dispatch_cron_command(cli: Cli, args: CronArgs) -> Result<(), AgentError> {
    run_cron(
        cli,
        args.action,
        args.job_id,
        args.id,
        args.schedule,
        args.prompt,
        args.name,
        args.deliver,
        args.deliver_chat_id,
        args.repeat,
        args.skills,
        args.add_skills,
        args.remove_skills,
        args.clear_skills,
        args.script,
        args.no_agent,
        args.agent,
        args.script_timeout_seconds,
        args.script_shell,
        args.workdir,
        args.all,
    )
    .await
}

async fn dispatch_webhook_command(cli: Cli, args: WebhookArgs) -> Result<(), AgentError> {
    run_webhook(
        cli,
        args.action,
        args.name,
        args.url,
        args.id,
        args.prompt,
        args.events,
        args.description,
        args.skills,
        args.deliver,
        args.deliver_chat_id,
        args.secret,
        args.deliver_only,
        args.payload,
    )
    .await
}

async fn dispatch_teams_pipeline_command(
    cli: Cli,
    args: TeamsPipelineArgs,
) -> Result<(), AgentError> {
    hermes_cli::teams_pipeline_cli::handle_cli_teams_pipeline(
        hermes_cli::teams_pipeline_cli::TeamsPipelineCliOptions {
            config_dir: cli.config_dir,
            action: args.action,
            id: args.id,
            limit: args.limit,
            status: args.status,
            store_path: args.store_path,
            meeting_id: args.meeting_id,
            join_web_url: args.join_web_url,
            tenant_id: args.tenant_id,
            call_record_id: args.call_record_id,
            resource: args.resource,
            notification_url: args.notification_url,
            change_type: args.change_type,
            expiration: args.expiration,
            client_state: args.client_state,
            lifecycle_notification_url: args.lifecycle_notification_url,
            latest_supported_tls_version: args.latest_supported_tls_version,
            force_refresh: args.force_refresh,
            renew_within_hours: args.renew_within_hours,
            extend_hours: args.extend_hours,
            dry_run: args.dry_run,
        },
    )
    .await
}

async fn try_dispatch_automation_and_misc(cli: Cli, command: CliCommand) -> CliDispatchStep {
    let result = match command {
        CliCommand::Version => hermes_cli::commands::handle_cli_version(),
        CliCommand::Cron(args) => dispatch_cron_command(cli, args).await,
        CliCommand::Webhook(args) => dispatch_webhook_command(cli, args).await,
        CliCommand::Cloudflare(CloudflareArgs { action, selftest }) => {
            hermes_cli::cloudflare::handle_cli_cloudflare(action, selftest).await
        }
        CliCommand::TeamsPipeline(args) => dispatch_teams_pipeline_command(cli, args).await,
        CliCommand::Dump(DumpArgs { session, output }) => run_dump(cli, session, output),
        CliCommand::Completion(CompletionArgs { shell }) => run_completion(shell),
        CliCommand::Uninstall(UninstallArgs {
            yes,
            force,
            purge_data,
        }) => {
            run_uninstall(hermes_cli::uninstall::UninstallOptions {
                yes,
                force,
                purge_data,
            })
            .await
        }
        CliCommand::Lumio(LumioArgs { action, model }) => run_lumio(action, model).await,
        other => return CliDispatchStep::Unhandled(Box::new((cli, other))),
    };
    CliDispatchStep::Handled(CliDispatchOutcome::Result(result))
}

fn run_import_agent_with(
    agent: hermes_cli::agent_import::SourceAgent,
    source: Option<std::path::PathBuf>,
    apply: bool,
    default_dir: impl FnOnce(hermes_cli::agent_import::SourceAgent) -> Option<std::path::PathBuf>,
) -> i32 {
    use hermes_cli::agent_import::{import_agent, AgentImportRequest};
    let Some(source) = source.or_else(|| default_dir(agent)) else {
        eprintln!("Error: no home folder found; name the agent's folder with --source.");
        return 1;
    };
    let home = hermes_config::hermes_home();
    let report = import_agent(&AgentImportRequest {
        agent,
        source: &source,
        home: &home,
        apply,
    });
    for line in &report.lines {
        println!("{line}");
    }
    i32::from(report.failed)
}
