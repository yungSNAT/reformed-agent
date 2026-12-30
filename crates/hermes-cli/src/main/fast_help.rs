// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Fast-path help output for bare `--help` / `-h` invocations so non-TTY
//! callers return immediately without spawning the 8 MiB runtime thread,
//! building the Clap command tree, or starting the multi-threaded Tokio runtime.

use std::ffi::{OsStr, OsString};
use std::io::IsTerminal;
use std::path::Path;

const FAST_HELP_SHORT_INTRO: &str = r#"Reformed Agent · Printing press 2.0

"#;

const FAST_HELP_LONG_INTRO: &str = r#"Reformed Agent is an autonomous AI agent that can use tools, execute code, and interact with various platforms. Start an interactive session with `reformed` (or legacy alias `hermes`) or use subcommands for specific tasks.

"#;

const FAST_HELP_COMMANDS: &str = r#"
Commands:
  hermes                  Start an interactive session (default when no subcommand is given)
  model                   Show or set the current model
  tools                   List or manage available tools
  computer-use            Manage the Computer Use cua-driver backend
  config                  Configuration management
  gateway                 Start or manage the gateway server
  up                      Ensure the always-on Hermes service surface is installed/running when supported
  setup                   Run the interactive setup wizard
  portal                  Nous Portal OAuth setup and status
  billing                 Nous Portal billing overview and explicit-confirmation billing actions
  doctor                  Check dependencies and configuration health
  update                  Check for updates, or install the newest verified release with `--apply`
  elite-check             Run consolidated elite diagnostics and release gates
  systems                 Inspect implemented system surfaces: release, replay, MCP, ACP, handoff, providers, provenance
  policy                  Inspect or validate machine-level managed policy (`status`, `effective`, `validate`)
  verify-provenance       Verify signed provenance sidecar for an artifact
  rotate-provenance-key   Rotate the local provenance signing key
  route-learning          Inspect or reset smart-routing learning state
  route-health            Inspect computed smart-router health tiers from learned route telemetry
  route-autotune          Compute and optionally apply smart-routing policy overrides from learned route health
  incident-pack           Build an incident support bundle with replay/provenance diagnostics
  slo-rollback            Run an SLO check command and the rollback command when it fails (exit 1 on violation)
  session-eval            Score recent sessions and write a session eval report
  status                  Show running status (active sessions, model, uptime)
  kanban                  Manage the local Kanban board without starting an interactive session
  dashboard               Serve the read-only web dashboard on this machine (127.0.0.1:9119 by default)
  serve                   Alias of `dashboard`
  desktop-gateway         Serve the desktop gateway as the private child of a desktop app
  debug                   Save a debug report on this computer, or share it on a public page
  logs                    Show recent logs
  profile                 Profile management (list, switch, create)
  auth                    Authentication management
  secrets                 Encrypted secret vault management
  cron                    Cron management commands
  webhook                 Webhook management commands
  cloudflare              Cloudflare workflow helpers
  teams-pipeline          Microsoft Teams meeting summary pipeline
  chat                    Start an interactive chat session
  skills                  Skills management
  plugins                 Plugin management
  memory                  Memory provider management
  mcp                     MCP server management
  sessions                Session management
  resume                  Resume an interactive session from saved session state
  insights                Usage analytics and insights
  login                   Login to a provider
  logout                  Logout from a provider
  whatsapp                WhatsApp-specific configuration
  pairing                 Device pairing management
  claw                    OpenClaw migration utilities
  acp                     ACP (Agent Client Protocol) server
  backup                  Backup configuration and sessions
  storage                 Show local storage usage breakdown for the active profile home
  import                  Import configuration from backup
  import-hermes-sessions  Convert a Hermes JSONL session export into resumable snapshots in a new profile
  audit                   Independent offline audit ledger inspection and verification
  migrate                 Move a Hermes Agent home into this one: config, .env, sessions, memories, skills, SOUL.md, plugins, cron jobs and scripts. A dry run unless --apply
  import-agent            Import another coding agent's setup (Claude Code, Codex or Cursor): its instructions/rules as memory entries, its MCP servers and its skills. A plan unless --apply
  bench                   Run a deterministic offline micro-benchmark of config load, skill-guard scanning, secret redaction and binary footprint
  version                 Show version information
  dump                    Export conversation/session dump
  completion              Generate shell completion scripts
  uninstall               Remove the selected profile. HERMES_HOME takes precedence over REFORMED_AGENT_HOME, then ~/.reformed-agent
  lumio                   Lumio API Gateway login and setup
  help                    Print this message or the help of the given subcommand(s)
"#;

const FAST_HELP_SHORT_OPTIONS: &str = r#"
Options:
  -v, --verbose                    Enable verbose / debug logging
  -C, --config-dir <CONFIG_DIR>    Override the configuration directory path
      --profile <NAME>             Use a Hermes profile home: `default` is the root home, another name its `profiles/<name>` folder (upstream Hermes's profiles; `-p` is `--personality` here)
  -w, --worktree[=<NAME>]          Start the conversation in a git worktree of its own, new unless `-w=NAME` names an earlier one
  -m, --model <MODEL>              Override the default model (e.g. "openai:gpt-5.5")
      --provider <PROVIDER>        Override the provider for this invocation (e.g. "nous", "anthropic")
  -z, --oneshot <ONESHOT>          One-shot prompt mode (non-interactive), aliasing upstream `-z`
      --allow-tools                Force-enable tools in one-shot/query mode (`-z` / `chat --query`)
  -p, --personality <PERSONALITY>  Override the personality / persona
      --ignore-user-config         Ignore user config files (`config.yaml`, `cli-config.yaml`, `gateway.json`) for this run
      --ignore-rules               Ignore local instruction/rules context injection (AGENTS.md/SOUL.md/etc.) for this run
      --max-turns <N>              Stop a query run (`-z` / `chat --query`) after N model turns and exit 3. Overrides `max_turns`, `HERMES_MAX_TURNS` and `HERMES_MAX_TURNS_UNLIMITED`; 0 lifts the limit for the run (config takes no 0). The stop asks the model for a summary in one more request
      --max-cost <USD>             Stop a query run (`-z` / `chat --query`) once its estimated spend reaches USD and exit 3. Overrides `agent.max_session_cost_usd`; 0 lifts the cap, as in config. Spend is checked after each reply, so it can pass the cap by one reply; that reply's text, if any, is printed, and exit 3 holds even when it was the whole final answer. A query run starts no sub-agent: `delegate_task` returns a pending request. A slash command and a `-z` run under `HERMES_ONESHOT_APP_RUNTIME` or `HERMES_QUORUM_AUTO_ARM` refuse both flags, as their runtime can start one. Either flag turns off the end-of-run memory and skill review and the running of cron jobs (due jobs and the `cronjob` tool's `run`), whose loops it would not count. Requests a tool makes itself (`vision_analyze`, `video_analyze`, `browser_vision`, `image_generate`, `video_generate`, `text_to_speech`, `tts_premium`, `web_search`, `web_extract`, `web_crawl`, `session_search` summaries and `mixture_of_agents`) are not counted by either flag. A reply with no usage or listed price counts as $0, so the cap cannot stop a run on an unpriced model. The summary request after a `--max-turns` stop is not counted
      --output-format <FORMAT>     Format query output as text (default), json or ndjson
  -h, --help                       Print help (see more with '--help')
  -V, --version                    Print version
"#;

const FAST_HELP_LONG_OPTIONS: &str = concat!(
    r#"
Options:
  -v, --verbose
          Enable verbose / debug logging

  -C, --config-dir <CONFIG_DIR>
          Override the configuration directory path

      --profile <NAME>
          Use a Hermes profile home: `default` is the root home, another name its `profiles/<name>` folder (upstream Hermes's profiles; `-p` is `--personality` here)

  -w, --worktree[=<NAME>]
          Start the conversation in a git worktree of its own, new unless `-w=NAME` names an earlier one

  -m, --model <MODEL>
          Override the default model (e.g. "openai:gpt-5.5")

      --provider <PROVIDER>
          Override the provider for this invocation (e.g. "nous", "anthropic")

  -z, --oneshot <ONESHOT>
          One-shot prompt mode (non-interactive), aliasing upstream `-z`

      --allow-tools
          Force-enable tools in one-shot/query mode (`-z` / `chat --query`).
"#,
    "          \n",
    r#"          Tools are enabled by default in query mode. Use `HERMES_QUERY_DISABLE_TOOLS=1` to force-disable.

  -p, --personality <PERSONALITY>
          Override the personality / persona

      --ignore-user-config
          Ignore user config files (`config.yaml`, `cli-config.yaml`, `gateway.json`) for this run

      --ignore-rules
          Ignore local instruction/rules context injection (AGENTS.md/SOUL.md/etc.) for this run

      --max-turns <N>
          Stop a query run (`-z` / `chat --query`) after N model turns and exit 3. Overrides `max_turns`, `HERMES_MAX_TURNS` and `HERMES_MAX_TURNS_UNLIMITED`; 0 lifts the limit for the run (config takes no 0). The stop asks the model for a summary in one more request

      --max-cost <USD>
          Stop a query run (`-z` / `chat --query`) once its estimated spend reaches USD and exit 3. Overrides `agent.max_session_cost_usd`; 0 lifts the cap, as in config. Spend is checked after each reply, so it can pass the cap by one reply; that reply's text, if any, is printed, and exit 3 holds even when it was the whole final answer. A query run starts no sub-agent: `delegate_task` returns a pending request. A slash command and a `-z` run under `HERMES_ONESHOT_APP_RUNTIME` or `HERMES_QUORUM_AUTO_ARM` refuse both flags, as their runtime can start one. Either flag turns off the end-of-run memory and skill review and the running of cron jobs (due jobs and the `cronjob` tool's `run`), whose loops it would not count. Requests a tool makes itself (`vision_analyze`, `video_analyze`, `browser_vision`, `image_generate`, `video_generate`, `text_to_speech`, `tts_premium`, `web_search`, `web_extract`, `web_crawl`, `session_search` summaries and `mixture_of_agents`) are not counted by either flag. A reply with no usage or listed price counts as $0, so the cap cannot stop a run on an unpriced model. The summary request after a `--max-turns` stop is not counted

      --output-format <FORMAT>
          Format query output as text (default), json or ndjson

  -h, --help
          Print help (see a summary with '-h')

  -V, --version
          Print version
"#
);

fn allowed(is_terminal: bool, clicolor_force: Option<&OsStr>) -> bool {
    !is_terminal && !clicolor_force.is_some_and(|v| !v.is_empty())
}

fn bin_name(arg0: &OsStr) -> Option<&str> {
    Path::new(arg0).file_name().and_then(OsStr::to_str)
}

fn output_with(
    args: &[OsString],
    is_terminal: bool,
    clicolor_force: Option<&OsStr>,
) -> Option<String> {
    if args.len() != 2 || !allowed(is_terminal, clicolor_force) {
        return None;
    }
    let (intro, options) = match args[1].to_str()? {
        "-h" => (FAST_HELP_SHORT_INTRO, FAST_HELP_SHORT_OPTIONS),
        "--help" => (FAST_HELP_LONG_INTRO, FAST_HELP_LONG_OPTIONS),
        _ => return None,
    };
    let bin = bin_name(&args[0])?;
    Some(format!(
        "{intro}Usage: {bin} [OPTIONS] [COMMAND]\n{FAST_HELP_COMMANDS}{options}"
    ))
}

/// Returns pre-rendered top-level help for bare `--help` / `-h` when stdout is
/// not a terminal and `CLICOLOR_FORCE` is unset or empty.
pub(crate) fn output(args: &[OsString]) -> Option<String> {
    let clicolor_force = std::env::var_os("CLICOLOR_FORCE");
    output_with(
        args,
        std::io::stdout().is_terminal(),
        clicolor_force.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use hermes_cli::cli::Cli;

    fn clap_rendered_help(argv0: &str, flag: &str) -> String {
        Cli::try_parse_from([argv0, flag])
            .expect_err("help flag should exit via Clap DisplayHelp")
            .render()
            .to_string()
    }

    #[test]
    fn output_matches_clap_byte_for_byte() {
        for argv0 in [
            "reformed",
            "hermes",
            "/usr/local/bin/reformed",
            "reformed.exe",
            r"C:\Program Files\Reformed\reformed.exe",
        ] {
            for flag in ["-h", "--help"] {
                let args = [OsString::from(argv0), OsString::from(flag)];
                let expected = clap_rendered_help(argv0, flag);
                assert_eq!(
                    output_with(&args, false, None).as_deref(),
                    Some(expected.as_str()),
                    "mismatch for argv0={argv0:?} flag={flag:?}"
                );
            }
        }
    }

    #[test]
    fn output_respects_terminal_color_and_skips_other_invocations() {
        let help_args = [OsString::from("reformed"), OsString::from("--help")];
        assert!(output_with(&help_args, false, Some(OsStr::new(""))).is_some());
        assert!(output_with(&help_args, false, Some(OsStr::new("0"))).is_none());
        assert!(output_with(&help_args, false, Some(OsStr::new("1"))).is_none());
        assert!(output_with(&help_args, true, None).is_none());
        assert!(output_with(&help_args, true, Some(OsStr::new(""))).is_none());

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let non_utf8 = [OsString::from("reformed"), OsString::from_vec(vec![0xff])];
            assert!(output_with(&non_utf8, false, None).is_none());
        }

        for non_matching in [
            vec![],
            vec![OsString::from("reformed")],
            vec![OsString::from("reformed"), OsString::from("--version")],
            vec![
                OsString::from("reformed"),
                OsString::from("chat"),
                OsString::from("--help"),
            ],
            vec![
                OsString::from("reformed"),
                OsString::from("--help"),
                OsString::from("extra"),
            ],
            vec![OsString::from(""), OsString::from("--help")],
            vec![OsString::from("/"), OsString::from("-h")],
        ] {
            assert!(
                output_with(&non_matching, false, None).is_none(),
                "expected None for {non_matching:?}"
            );
        }
    }

    #[test]
    fn output_wrapper_matches_env_and_terminal_state() {
        let help_args = [OsString::from("reformed"), OsString::from("--help")];
        let is_tty = std::io::stdout().is_terminal();
        let color_forced = std::env::var_os("CLICOLOR_FORCE").is_some_and(|v| !v.is_empty());
        let expected = (!is_tty && !color_forced).then(|| clap_rendered_help("reformed", "--help"));
        assert_eq!(output(&help_args), expected);

        let ver_args = [OsString::from("reformed"), OsString::from("--version")];
        assert!(output(&ver_args).is_none());
    }
}
