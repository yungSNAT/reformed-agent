---
sidebar_position: 1
title: "CLI Commands Reference"
description: "The terminal commands of the reformed binary and its global options"
---

# CLI Commands Reference

This page lists the commands you run from your shell. For in-chat slash commands, type `/help` in a chat. Every command prints its arguments and options with `--help`:

```bash
reformed --help
reformed <command> --help
```

Run `reformed` with no command to start an interactive session.

### Work in a separate Git tree

In a local session, run `/worktree new fix-login` to create `.worktrees/fix-login` on branch `hermes/fix-login` from the current commit. Terminal, file and project tools now use that folder. A relative `cwd` starts there. Run `/worktree` to check the selection or `/worktree list` to see all trees.

Run `/worktree prune --dry-run` to preview cleanup. Stop any programs writing to the trees before running `/worktree prune`. It skips trees in use by other sessions and keeps changed, untracked or ignored files it detects. Only clean, merged trees created by `/worktree new` qualify.

## Global options

These work before or after any command.

| Option | Effect |
|---|---|
| `-v`, `--verbose` | Verbose and debug logging |
| `-C`, `--config-dir <DIR>` | Use another configuration folder |
| `--profile <NAME>` | Use a profile: `default` is the home folder, any other name its `profiles/<name>` folder |
| `-m`, `--model <MODEL>` | Override the default model, such as `openai:gpt-4o` |
| `--provider <PROVIDER>` | Override the provider for this run |
| `-z`, `--oneshot <PROMPT>` | Run one prompt without an interactive session |
| `--allow-tools` | Enable tools in a one-shot or `chat --query` run (on by default; `HERMES_QUERY_DISABLE_TOOLS=1` turns them off) |
| `-p`, `--personality <NAME>` | Override the personality |
| `--ignore-user-config` | Ignore `config.yaml`, `cli-config.yaml` and `gateway.json` for this run |
| `--ignore-rules` | Do not inject local instruction files such as `AGENTS.md` and `SOUL.md` for this run |
| `--max-turns <N>` | Stop a query run after N model turns and exit 3; 0 lifts the limit |
| `--max-cost <USD>` | Stop a query run once its estimated spend reaches USD and exit 3; 0 lifts the cap. See `reformed --help` for what the estimate leaves out |
| `-h`, `--help` | Print help |
| `-V`, `--version` | Print the version |

## Commands

The descriptions are the binary's own `--help` text.

| Command | Description |
|---|---|
| `reformed hermes` | Start an interactive session (default when no subcommand is given) |
| `reformed model` | Show or set the current model |
| `reformed tools` | List or manage available tools |
| `reformed computer-use` | Manage the Computer Use cua-driver backend |
| `reformed config` | Configuration management |
| `reformed gateway` | Start or manage the gateway server |
| `reformed up` | Ensure the always-on Hermes service surface is installed/running when supported |
| `reformed setup` | Run the interactive setup wizard |
| `reformed portal` | Nous Portal OAuth setup and status |
| `reformed billing` | Nous Portal billing overview and explicit-confirmation billing actions |
| `reformed doctor` | Check dependencies and configuration health |
| `reformed update` | Check for updates, or install the newest verified release with `--apply` |
| `reformed elite-check` | Run consolidated elite diagnostics and release gates |
| `reformed systems` | Inspect implemented system surfaces: release, replay, MCP, ACP, handoff, providers, provenance |
| `reformed policy` | Inspect or validate machine-level managed policy (`status`, `effective`, `validate`) |
| `reformed verify-provenance` | Verify signed provenance sidecar for an artifact |
| `reformed rotate-provenance-key` | Rotate the local provenance signing key |
| `reformed route-learning` | Inspect or reset smart-routing learning state |
| `reformed route-health` | Inspect computed smart-router health tiers from learned route telemetry |
| `reformed route-autotune` | Compute and optionally apply smart-routing policy overrides from learned route health |
| `reformed incident-pack` | Build an incident support bundle with replay/provenance diagnostics |
| `reformed slo-rollback` | Run an SLO check command and the rollback command when it fails (exit 1 on violation) |
| `reformed session-eval` | Score recent sessions and write a session eval report |
| `reformed status` | Show running status (active sessions, model, uptime) |
| `reformed kanban` | Manage the local Kanban board without starting an interactive session |
| `reformed dashboard` | Serve the read-only web dashboard on this machine (127.0.0.1:9119 by default) |
| `reformed serve` | Alias of `dashboard` |
| `reformed desktop-gateway` | Serve the desktop gateway as the private child of a desktop app |
| `reformed debug` | Save a debug report on this computer, or share it on a public page |
| `reformed logs` | Show recent logs |
| `reformed profile` | Profile management (list, switch, create) |
| `reformed auth` | Authentication management |
| `reformed secrets` | Encrypted secret vault management |
| `reformed cron` | Cron management commands |
| `reformed webhook` | Webhook management commands |
| `reformed cloudflare` | Cloudflare workflow helpers |
| `reformed teams-pipeline` | Microsoft Teams meeting summary pipeline |
| `reformed chat` | Start an interactive chat session |
| `reformed skills` | Skills management |
| `reformed plugins` | Plugin management |
| `reformed memory` | Memory provider management |
| `reformed mcp` | MCP server management |
| `reformed sessions` | Session management |
| `reformed resume` | Resume an interactive session from saved session state |
| `reformed insights` | Usage analytics and insights |
| `reformed login` | Login to a provider |
| `reformed logout` | Logout from a provider |
| `reformed whatsapp` | WhatsApp-specific configuration |
| `reformed pairing` | Device pairing management |
| `reformed claw` | OpenClaw migration utilities |
| `reformed acp` | ACP (Agent Client Protocol) server |
| `reformed backup` | Backup configuration and sessions |
| `reformed import` | Import configuration from backup |
| `reformed import-hermes-sessions` | Convert a Hermes JSONL session export into resumable snapshots in a new profile |
| `reformed audit` | Independent offline audit ledger inspection and verification |
| `reformed migrate` | Move a Hermes Agent home into this one: config, .env, sessions, memories, skills, SOUL.md, plugins, cron jobs and scripts. A dry run unless --apply |
| `reformed import-agent` | Import another coding agent's setup (Claude Code, Codex or Cursor): its instructions/rules as memory entries, its MCP servers and its skills. A plan unless --apply |
| `reformed bench` | Run a deterministic offline micro-benchmark of config load, skill-guard scanning, secret redaction and binary footprint |
| `reformed version` | Show version information |
| `reformed dump` | Export conversation/session dump |
| `reformed completion` | Generate shell completion scripts |
| `reformed uninstall` | Remove the selected profile. HERMES_HOME takes precedence over REFORMED_AGENT_HOME, then ~/.reformed-agent |
| `reformed lumio` | Lumio API Gateway login and setup |

## Gateway API access

To let a client connect to your local gateway, set `API_SERVER_KEY` in the gateway's environment or the profile's `.env` file. Add this to the profile's `config.yaml`. If it already has a `platforms` section, add just the `api_server` entry.

```yaml
platforms:
  api_server:
    enabled: true
    host: 127.0.0.1
    port: 8090
    auth_token: ${API_SERVER_KEY}
```

Start the gateway with `reformed gateway run`. Send the token in the `Authorization: Bearer <token>` header on each request, including `GET /health`. To use an OpenAI-compatible client, set its base URL to `http://127.0.0.1:8090/v1`.

The gateway reads `token` before `auth_token`. Setting an environment variable alone has no effect. The configuration must reference it. If the selected value still contains `${` after expansion, the API server refuses to start. The gateway keeps running if another platform starts.

Without a token the API requires a loopback address. On Linux it also verifies that the client runs as the gateway's user. A network bind requires a token of 32 to 512 bytes. Keep the API local unless you need remote access.

`reformed dashboard` does not use or change these API settings. It serves the [web dashboard](../user-guide/features/web-dashboard.md) at its own address, by default `127.0.0.1:9119`.

## Gateway profiles

With `gateway.multiplex_profiles: true`, `reformed gateway status` on the default profile also lists the profiles its gateway runs. The `stop`, `start`, `restart` and `status` subcommands with `--profile <name>` act on that profile's gateway whilst the default profile's gateway runs it. Set `gateway.standalone: true` on any profile that should keep running its own standalone gateway.
