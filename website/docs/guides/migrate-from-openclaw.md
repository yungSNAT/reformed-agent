---
sidebar_position: 10
title: "Migrate from OpenClaw"
description: "What reformed claw migrate copies from OpenClaw, what it leaves out and what to set up yourself"
---

# Migrate from OpenClaw

`reformed claw migrate` copies files from an OpenClaw folder into the agent's home folder, which is `~/.reformed-agent` by default. It does not translate OpenClaw settings.

## Run It

```bash
reformed claw status    # look for an OpenClaw folder
reformed claw migrate   # copy the files
```

The command starts at once. It has no preview and no options, and it never replaces a file that you already have. It reports each item as migrated, skipped, in conflict or failed.

It looks in your user folder for `.openclaw`, then for the older folder names.

## What It Copies

| OpenClaw | Reformed Agent |
|----------|----------------|
| `SOUL.md`, `MEMORY.md` and `USER.md` in the top folder | The same names in the home folder |
| Each folder in `skills/` | `skills/openclaw-imports/` |
| Each file in `sessions/` | `sessions/` |
| API keys in `.env` | The `.env` file in the home folder |
| `config.yaml` and `gateway.json`, if they exist | The same names in the home folder |

If you already have one of these files, the command leaves yours as it is and reports a conflict. Rename or merge the files yourself. For `.env`, it adds only the keys that you do not have.

## What It Leaves Out

- **A file, skill or name that looks like it holds a key or password**, except the API keys in `.env`. The report says which.
- **Links.** The command does not follow them.
- **Settings in `openclaw.json`**, such as models, MCP servers, chat platforms, voices and approval rules.
- **Files in the OpenClaw workspace folder**, scheduled jobs, plugins and hooks.

## Set Up the Rest

| In OpenClaw | In Reformed Agent |
|-------------|-------------------|
| Model and provider | `reformed setup` |
| Chat platforms | `reformed gateway setup`, then the [guide for each platform](/user-guide/messaging). [Many platforms only send for now](/user-guide/messaging#which-platforms-can-receive), so a bot that you move does not answer there |
| MCP servers | `mcp_servers` in `config.yaml`. See [MCP](/user-guide/features/mcp) |
| Scheduled jobs | `reformed cron create`. See [Cron](/user-guide/features/cron) |
| Several agents | [Profiles](/user-guide/profiles) |

## Check the Result

```bash
reformed doctor
reformed chat
```

Ask the agent what it remembers about you, and run `/skills` to see the imported skills. A `config.yaml` copied from OpenClaw may have settings that Reformed Agent does not read, so check it before you start the gateway.

## Troubleshooting

### 'No OpenClaw directory found'

The command looks only in your user folder. If your OpenClaw folder is somewhere else, copy it to `~/.openclaw` and run the command again.

### 'Already exists'

You already have that file. Compare the 2 copies and merge what you need.
