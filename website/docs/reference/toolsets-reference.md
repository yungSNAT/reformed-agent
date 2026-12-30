---
sidebar_position: 4
title: "Toolsets Reference"
description: "Reference for Hermes core, composite, platform, and dynamic toolsets"
---

# Toolsets Reference

Toolsets are named bundles of tools that control what the agent can do. They're the primary mechanism for configuring tool availability per platform, per session, or per task.

## How Toolsets Work

A tool can be in more than 1 toolset. When you enable a toolset, all tools in that bundle become available to the agent. Toolsets come in three kinds:

- **Core** — A single logical group of related tools (e.g., `file` bundles `read_file`, `write_file`, `patch`, `search_files`)
- **Composite** — Tools from several groups (e.g., `core` has the file, terminal, web, memory and skill tools that the command line offers by default)
- **Platform** — A complete tool configuration for a specific deployment context (for example, `hermes-telegram` for Telegram)

## Configuring Toolsets

### Per-session (CLI)

```bash
hermes chat --toolsets web,file,terminal
hermes chat --toolsets core             # the command line default
hermes chat --toolsets all              # everything
```

### Per-platform (config.yaml)

```yaml
platform_toolsets:
  cli: [file, terminal, web]  # replaces the default list for the command line
```

A list you save here is used as it is. MCP server tools join it only if you name their toolsets.

The command line and terminal interface offer the 16 tools in `core` by default, because every
request carries each tool's description. They also offer `vision_analyze`, unless the model is known
to take no images, and the tools of your MCP servers. Chat platforms, editors and scheduled jobs keep
their own lists.

To add to the command line default, turn on a toolset or a single tool:

```bash
reformed tools enable browser
reformed tools enable hermes-cli        # the full list offered before `core`
```

A toolset name applies to the command line only. The name of a single tool, such as `cronjob`, adds it
on every platform, including chat platforms with a list of their own.

### Interactive management

```bash
hermes tools                            # curses UI to enable/disable per platform
```

Or in-session:

```
/tools list
/tools enable browser            # a toolset or a single tool
/tools disable browser_navigate  # a single tool
```

## Core Toolsets

| Toolset | Tools | Purpose |
|---------|-------|---------|
| `browser` | `browser_back`, `browser_click`, `browser_console`, `browser_get_images`, `browser_navigate`, `browser_press`, `browser_scroll`, `browser_snapshot`, `browser_type`, `browser_vision` | Browser automation. |
| `clarify` | `clarify` | Ask the user a question when the agent needs clarification. In chat, the agent asks in its reply. The gateway does not offer this tool. |
| `code_execution` | `execute_code` | Withheld in this release, so this toolset offers nothing. |
| `cronjob` | `cronjob` | Schedule and manage recurring tasks. |
| `delegation` | `delegate_task` | Spawn isolated subagent instances for parallel work. |
| `core` | `clarify`, `delegate_task`, `memory`, `patch`, `process`, `read_file`, `search_files`, `session_search`, `skill_manage`, `skill_view`, `skills_list`, `terminal`, `todo`, `web_extract`, `web_search`, `write_file` | The command line default. |
| `file` | `patch`, `read_file`, `search_files`, `write_file` | File reading, writing, searching, and editing. |
| `homeassistant` | `ha_call_service`, `ha_get_state`, `ha_list_entities`, `ha_list_services` | Smart home control via Home Assistant. Only available when `HASS_TOKEN` is set. |
| `computer_use` | `computer_use` | Background macOS desktop control via cua-driver — does not steal cursor/focus. Works with any tool-capable model. macOS only; requires `cua-driver` on `$PATH`. |
| `image_gen` | `image_generate` | Text-to-image generation via FAL.ai (with opt-in OpenAI / xAI backends). |
| `kanban` | `kanban_attachments`, `kanban_block`, `kanban_complete`, `kanban_create`, `kanban_link`, `kanban_list`, `kanban_show`, `kanban_unblock` | Work on the [kanban](/user-guide/features/kanban) board. A worker that the board starts gets these without `kanban_list` and `kanban_unblock`. |
| `memory` | `memory` | Persistent cross-session memory management. |
| `messaging` | `send_message` | Send messages to chat platforms. No platform toolset includes it. |
| `mixture_of_agents` (or `moa`) | `mixture_of_agents` | Multi-model consensus via Mixture of Agents. |
| `project` | `harness_cockpit`, `project_facts`, `project_tree`, `ultra_autonomy` | Facts about the current project. |
| `security` | `osv_check`, `url_safety` | Checks for known vulnerabilities and unsafe addresses. |
| `session_search` | `session_search` | Search past conversation sessions. |
| `skills` | `skill_manage`, `skill_view`, `skills_list` | Skill CRUD and browsing. |
| `spotify` | `spotify_albums`, `spotify_devices`, `spotify_library`, `spotify_playback`, `spotify_playlists`, `spotify_queue`, `spotify_search` | Native Spotify control (playback, queue, search, playlists, albums, library). |
| `terminal` | `process`, `terminal` | Shell command execution and background process management. |
| `todo` | `todo` | Task list management within a session. |
| `tts` | `text_to_speech`, `tts_premium` | Text-to-speech audio generation. |
| `video_gen` | `video_generate` | Video generation. |
| `vision` | `video_analyze`, `vision_analyze` | Image and video analysis. There is no separate `video` toolset. |
| `voice` | `transcription`, `voice_mode` | Speech-to-text and voice mode. |
| `web` | `web_crawl`, `web_extract`, `web_search` | Web search and page content extraction. |
| `x_search` | `x_search` | Search posts on X. |

## Platform Toolsets

Platform toolsets define the complete tool configuration for a deployment target:

| Toolset | Differences from `hermes-cli` |
|---------|-------------------------------|
| `hermes-cli` | The full list offered on the command line before `core`. |
| `hermes-acp` | For editors. Leaves out `clarify`, `cronjob`, media generation, text-to-speech and Home Assistant. |
| `hermes-api-server` | For programs. Leaves out `clarify`, skills, text-to-speech, video generation and Spotify. |
| `hermes-cron` | For scheduled jobs. Leaves out `project`, `clarify`, `cronjob` and Home Assistant. |
| `hermes-telegram` | Same as `hermes-cli`. |
| `hermes-discord`, `hermes-slack`, `hermes-whatsapp` | Same as `hermes-telegram`. |

Other chat platforms use `hermes-telegram`. The gateway does not offer `clarify` on any of them.

## Dynamic Toolsets

### MCP server toolsets

Each configured MCP server generates a `mcp-<server>` toolset at runtime. For example, if you configure a `github` MCP server, a `mcp-github` toolset is created containing all tools that server exposes.

```yaml
# config.yaml
mcp_servers:
  github:
    command: npx
    args: ["-y", "@modelcontextprotocol/server-github"]
```

This creates a `mcp-github` toolset you can reference in `--toolsets` or platform configs.

### Wildcards

- `all` or `*` — expands to every registered toolset

## Relationship to `hermes tools`

The `hermes tools` command provides a curses-based UI for toggling individual tools on or off per platform. This operates at the tool level (finer than toolsets) and persists to `config.yaml`. Disabled tools are filtered out even if their toolset is enabled.

See also: [Tools Reference](./tools-reference.md) for the complete list of individual tools and their parameters.
