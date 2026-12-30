---
sidebar_position: 2
title: "TUI"
description: "Launch the modern terminal UI for Hermes — mouse-friendly, rich overlays, and non-blocking input."
---

# TUI

The TUI is the modern front-end for Hermes — a terminal UI that works alongside the [Classic CLI](cli.md). Same agent, same sessions, same slash commands; a cleaner, more responsive surface for interacting with them.

## Launch

The TUI runs from a checkout of the repository. Build its gateway once, from the repository root:

```bash
cargo build --release -p hermes-desktop-gateway
```

Then install the dependencies and start it:

```bash
cd ui-tui
npm install
npm run build --prefix packages/hermes-ink
npm start
```

If the gateway binary is somewhere else, set `HERMES_TUI_GATEWAY_BIN` to its absolute path.

The `hermes` command starts the [Classic CLI](cli.md), not the TUI.

## Why the TUI

- **Instant first frame** — the banner paints before the app finishes loading, so the terminal never feels frozen while Hermes is starting.
- **Non-blocking input** — type and queue messages before the session is ready. Your first prompt sends the moment the agent comes online.
- **Rich overlays** — model picker, session picker, approval and clarification prompts all render as modal panels rather than inline flows.
- **Live session panel** — tools and skills fill in progressively as they initialize.
- **Mouse-friendly selection** — drag to highlight with a uniform background instead of SGR inverse. Copy with your terminal's normal copy gesture.
- **Alternate-screen rendering** — differential updates mean no flicker when streaming, no scrollback clutter after you quit.
- **Composer affordances** — inline paste-collapse for long snippets, `Cmd+V` / `Ctrl+V` text paste, bracketed-paste safety, and pictures attached when you paste the full path of the file.

The same [personalities](features/personality.md) apply. Switch mid-session with `/personality pirate`. The CLI's [skins](features/skins.md) do not apply: this TUI has its own dark and light colours (see [Light-terminal detection](#light-terminal-detection)).

## Requirements

- **Node.js**: the TUI is a Node program.
- **TTY**: the TUI does not start when stdin is piped or the environment is non-interactive.

## Keybindings

Keybindings match the [Classic CLI](cli.md#keybindings) exactly. The only behavioral differences:

- **Mouse drag** highlights text with a uniform selection background.
- **`Cmd+V` / `Ctrl+V`** first tries normal text paste, then falls back to OSC52/native clipboard reads. If the text is the full path of an image file, it attaches the picture. It cannot paste a picture from the clipboard yet.
- **`/terminal-setup`** installs local VS Code / Cursor / Windsurf terminal bindings for better `Cmd+Enter` and undo/redo parity on macOS.
- **Slash autocompletion** opens as a floating panel with descriptions, not an inline dropdown.
- **`Ctrl+X`** — when a queued message is highlighted (sent while the agent was still running), delete it from the queue. **`Esc`** cancels editing and unhighlights without deleting.
- **`Ctrl+G` / `Ctrl+X Ctrl+E`** — open the current input buffer in `$EDITOR` for multi-line / long-prompt composition; save-and-exit sends the contents back as the prompt.

## Slash commands

All slash commands work unchanged. A few are TUI-owned — they produce richer output or render as overlays rather than inline panels:

| Command | TUI behavior |
|---------|--------------|
| `/help` | Overlay with categorized commands, arrow-key navigable |
| `/sessions` | Modal session picker — preview, title, token totals, resume inline |
| `/model` | Modal model picker grouped by provider, with cost hints |
| `/skin` | Shows the `display.skin` value. It does not change the colours |
| `/details` | Toggle verbose tool-call details (global or per-section) |
| `/usage` | Rich token / cost / context panel |
| `/agents` (alias `/tasks`) | Opens an overlay for subagents, which stays empty with the built-in gateway. That gateway does not report subagents or their cost, and it cannot kill or pause them. The list that `/agents` opens in the `hermes` command is described in [Subagent Delegation](features/delegation.md#monitoring-running-subagents-agents) |
| `/reload` | Re-reads `~/.reformed-agent/.env` into the running TUI process so newly added API keys take effect without a restart. `/reload skills` rescans installed skills. The built-in gateway cannot refresh MCP tools, so `/reload mcp` says that nothing was reloaded |
| `/mouse` | Toggle mouse tracking on/off at runtime (also persists to `display.mouse_tracking` in `config.yaml`) |

Every other slash command (including installed skills, quick commands, and personality toggles) works identically to the classic CLI. See [Slash Commands Reference](../reference/slash-commands.md).

## LaTeX math rendering

The TUI's markdown pipeline renders LaTeX math inline: `$E = mc^2$` and `$$\frac{a}{b}$$` render as Unicode-formatted math instead of the raw TeX source. Works for inline and block math; unsupported syntax falls back to showing the literal TeX wrapped in a code span so it remains copyable.

This is always-on — nothing to configure. Classic CLI keeps the raw TeX.

## Light-terminal detection

The TypeScript TUI uses the first recognised setting in this list.

1. `HERMES_TUI_LIGHT` accepts `1`, `true`, `yes` or `on` for light and `0`, `false`, `no` or `off` for dark.
2. `HERMES_TUI_THEME` accepts `light` or `dark`.
3. `HERMES_TUI_BACKGROUND` estimates brightness from a 3 or 6 digit hexadecimal background hint. The leading `#` is optional.
4. The last field of `COLORFGBG` selects light for ANSI slots 7 and 15 and dark for the other slots from 0 to 15.
5. The default is light for `TERM_PROGRAM=Apple_Terminal` and dark otherwise.

To force a light theme in the current shell, run

```bash
export HERMES_TUI_LIGHT=1
```

## Native tab status

Set `HERMES_TUI_TAB_STATUS=1` before launching the native Rust TUI to show an activity dot and a short label in terminals that support OSC 21337. The label changes between `Idle`, `Working…` and `Waiting`. It never includes prompt text. Closing the TUI clears the indicator.

The tab shows `Waiting` when a question needs an answer. Opening a menu leaves the current activity label in place.

If the variable is unset, only sessions with `USER_TYPE=ant` show the indicator. A non-empty `NO_COLOR` value suppresses the indicator even when enabled. Set `HERMES_TUI_TAB_STATUS=0` to opt out. This also turns off the [tab title](cli.md#tab-title) of the native Rust TUI, which otherwise shows by default, even with `NO_COLOR`.

## Busy indicator styles

The status-bar busy indicator is pluggable — the default rotates Hermes' kawaii face palette every 2.5 seconds during agent work. Pick a different style via config or the `/indicator` slash command:

```yaml
display:
  tui_status_indicator: kaomoji   # kaomoji | emoji | unicode | ascii
```

Or in-session: `/indicator emoji` (etc.). Styles ship with matched glyph widths so the rest of the status bar doesn't jitter on rotation.

## Auto-resume

By default, the TUI starts a fresh session each launch. To resume your most recent conversation instead, set this in `~/.reformed-agent/config.yaml`:

```yaml
display:
  tui_auto_resume_recent: true
```

To resume a specific session, give its ID when you start the TUI. The ID takes priority over the setting above.

```bash
HERMES_TUI_RESUME=<session-id> npm start
```

## Status line

The TUI's status line tracks agent state in real time:

| Status | Meaning |
|--------|---------|
| `starting agent…` | Session ID is live; tools and skills still coming online. You can type — messages queue and send when ready. |
| `ready` | Agent is idle, accepting input. |
| `thinking…` / `running…` | Agent is reasoning or running a tool. |
| `interrupted` | Current turn was cancelled; press Enter to send again. |
| `forging session…` / `resuming…` | Connecting, or resuming a session. |

The status line also shows:

- **Working directory with git branch** — `~/projects/hermes-agent (docs/two-week-gap-sweep)`. The branch suffix updates when you `git checkout` in a side terminal (mtime-cached) so the TUI reflects your actual active branch, not whatever it was at launch.
- **Per-prompt elapsed time** — `⏱ 12s/3m 45s` while the turn is running (live), frozen to `⏲ 32s / 3m 45s` after the turn completes. First number is time since last user message; second is total session duration. Resets on every new prompt.

## Configuration

The TUI respects all standard Hermes config: `~/.reformed-agent/config.yaml`, profiles, personalities, quick commands, credential pools, memory providers, tool/skill enablement. No TUI-specific config file exists.

A handful of keys tune the TUI surface specifically:

```yaml
display:
  personality: helpful
  details_mode: collapsed    # hidden | collapsed | expanded — global accordion default
  sections:                  # optional: per-section overrides (any subset)
    thinking: expanded       # always open
    tools: expanded          # always open
    activity: collapsed      # opt back IN to the activity panel (hidden by default)
  mouse_tracking: true       # disable if your terminal conflicts with mouse reporting
```

Runtime toggles:

- `/details [hidden|collapsed|expanded|cycle]` — set the global mode
- `/details <section> [hidden|collapsed|expanded|reset]` — override one section
  (sections: `thinking`, `tools`, `subagents`, `activity`)

**Default visibility**

The TUI ships with opinionated per-section defaults that stream the turn as
a live transcript instead of a wall of chevrons:

- `thinking` — **expanded**. Reasoning streams inline as the model emits it.
- `tools` — **expanded**. Tool calls and their results render open.
- `subagents` — falls through to the global `details_mode` (collapsed under
  chevron by default — stays quiet until a delegation actually happens).
- `activity` — **hidden**. Ambient meta (gateway hints, terminal-parity
  nudges, background notifications) is noise for most day-to-day use. Tool
  failures still render inline on the failing tool row; ambient
  errors/warnings surface via a floating-alert backstop when every panel
  is hidden.

Per-section overrides take precedence over both the section default and the
global `details_mode`. To reshape the layout:

- `display.sections.thinking: collapsed` — put thinking back under a chevron
- `display.sections.tools: collapsed` — put tool calls back under a chevron
- `display.sections.activity: collapsed` — opt the activity panel back in
- `/details <section> <mode>` at runtime

Anything set explicitly in `display.sections` wins over the defaults, so
existing configs keep working unchanged.

## Sessions

Sessions are shared between the TUI and the classic CLI — both write to the same `~/.reformed-agent/sessions.db`. You can start a session in one, resume in the other. The session picker surfaces sessions from both sources, with a source tag.

See [Sessions](sessions.md) for lifecycle, search, compression, and export.

## See also

- [CLI Interface](cli.md) — full slash command and keybinding reference (shared)
- [Sessions](sessions.md) — resume, branch, and history
- [Skins & Themes](features/skins.md) — terminal colours for the CLI
- [Voice Mode](features/voice-mode.md) — works in both interfaces
- [Configuration](configuration.md) — all config keys
