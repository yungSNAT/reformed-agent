// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

async fn dispatch_skills_command(args: hermes_cli::cli::SkillsArgs) -> Result<(), AgentError> {
    let extra = args.extra_with_update_flags()?;
    hermes_cli::commands::handle_cli_skills(
        args.action,
        args.name,
        extra,
        args.remove,
        args.yes,
        args.sync,
    )
    .await
}

async fn dispatch_plugins_command(args: PluginsArgs) -> Result<(), AgentError> {
    hermes_cli::commands::handle_cli_plugins(
        args.action,
        args.name,
        args.git_ref,
        args.allow_untrusted_git_host,
        args.local,
    )
    .await
}

async fn dispatch_memory_command(args: MemoryArgs) -> Result<(), AgentError> {
    hermes_cli::commands::handle_cli_memory(
        args.action,
        args.target,
        hermes_cli::commands::MemorySetupCliOptions {
            yes: args.yes,
            mode: args.mode,
            host: args.host,
            api_key: args.api_key,
            dry_run: args.dry_run,
        },
    )
    .await
}

async fn dispatch_sessions_command(args: SessionsArgs) -> Result<(), AgentError> {
    hermes_cli::commands::handle_cli_sessions(hermes_cli::commands::CliSessionsOptions {
        action: args.action,
        session: args.session,
        id: args.id,
        session_id: args.session_id,
        name: args.name,
        format: args.format,
        only: args.only,
        output: args.output,
        redact: args.redact,
        yes: args.yes,
        source: args.source,
        older_than: args.older_than,
    })
    .await
}

async fn dispatch_acp_command(cli: Cli, args: AcpArgs) -> Result<(), AgentError> {
    let action = acp_action_from_flags(
        args.action,
        args.check,
        args.setup,
        args.setup_browser,
        args.version,
    );
    if action.as_deref() != Some("setup") {
        return hermes_cli::commands::handle_cli_acp(action, args.yes).await;
    }
    let mut result = run_model(cli, None).await;
    if result.is_ok() {
        if args.yes {
            result =
                hermes_cli::commands::handle_cli_acp(Some("setup-browser".to_string()), true).await;
        } else if std::io::stdin().is_terminal() {
            print!("Set up ACP browser tools now? [y/N] ");
            let _ = std::io::stdout().flush();
            let mut answer = String::new();
            if std::io::stdin().read_line(&mut answer).is_ok()
                && acp_setup_browser_answer_is_yes(&answer)
            {
                result =
                    hermes_cli::commands::handle_cli_acp(Some("setup-browser".to_string()), false)
                        .await;
            }
        }
    }
    result
}

async fn try_dispatch_extensions(cli: Cli, command: CliCommand) -> CliDispatchStep {
    let result = match command {
        CliCommand::Skills(args) => dispatch_skills_command(args).await,
        CliCommand::Plugins(args) => dispatch_plugins_command(args).await,
        CliCommand::Memory(args) => dispatch_memory_command(args).await,
        CliCommand::Mcp(McpArgs {
            action,
            name,
            server,
            url,
            command,
            parallel_tools,
        }) => {
            hermes_cli::commands::handle_cli_mcp(action, name, server, url, command, parallel_tools)
                .await
        }
        CliCommand::Sessions(args) => dispatch_sessions_command(args).await,
        CliCommand::Insights(InsightsArgs { days, source }) => {
            hermes_cli::commands::handle_cli_insights(days, source).await
        }
        CliCommand::Whatsapp(WhatsappArgs { action }) => {
            hermes_cli::commands::handle_cli_whatsapp(action).await
        }
        CliCommand::Pairing(PairingArgs { action, device_id }) => {
            hermes_cli::commands::handle_cli_pairing(action, device_id).await
        }
        CliCommand::Claw(ClawArgs { action }) => {
            hermes_cli::commands::handle_cli_claw(action).await
        }
        CliCommand::Acp(args) => dispatch_acp_command(cli, args).await,
        CliCommand::PluginExternal(raw) => {
            hermes_cli::commands::handle_cli_external_plugin_subcommand(raw).await
        }
        other => return CliDispatchStep::Unhandled(Box::new((cli, other))),
    };
    CliDispatchStep::Handled(CliDispatchOutcome::Result(result))
}
