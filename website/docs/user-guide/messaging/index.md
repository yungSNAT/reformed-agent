---
sidebar_position: 1
title: "Messaging Gateway"
description: "Chat with Reformed Agent from DingTalk, IRC, ntfy, Telegram, WeCom Callback, Weixin, webhooks or any OpenAI-compatible frontend via the API server, and send messages to 14 more platforms: architecture and setup overview"
---

# Messaging Gateway

Chat with Reformed Agent from your messaging apps or your browser. The gateway is a single background process that connects to all your configured platforms, handles sessions and runs cron jobs.

To send audio files or use voice messages, see [Voice Mode](/user-guide/features/voice-mode). Live voice conversation is not available in this version.

## Which Platforms Can Receive

You can chat with the agent from DingTalk, IRC, ntfy, Telegram, Weixin and WeCom (through [WeCom Callback](./wecom-callback.md)), and through webhooks and the API server. The agent also reacts to the Home Assistant device changes that you choose.

These platforms only send for now: BlueBubbles (iMessage), Discord, Email, Feishu, [Google Chat](google_chat.md), [LINE](line.md), Matrix, Mattermost, QQ, Signal, Slack, SMS, [WeCom](wecom.md) without WeCom Callback, WhatsApp and [WhatsApp Cloud](whatsapp-cloud.md). The agent can post there but does not see or answer messages. Scheduled jobs can deliver to all of them except QQ.

Reformed Agent has no Microsoft Teams or Yuanbao adapter.

## Platform Comparison

The Google Chat, IRC, LINE and WhatsApp Cloud rows describe Reformed Agent. The other rows describe upstream Hermes Agent: in Reformed Agent the send-only platforms named above receive nothing, and it does not transcribe incoming voice messages.

| Platform | Voice | Images | Files | Threads | Reactions | Typing | Streaming |
|----------|:-----:|:------:|:-----:|:-------:|:---------:|:------:|:---------:|
| Telegram | ✅ | ✅ | ✅ | ✅ | — | ✅ | ✅ |
| Discord (send only) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Slack (send only) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Google Chat (send only) | — | — | — | ✅ | — | — | — |
| LINE (send only) | — | ✅ | — | — | — | — | — |
| WhatsApp (send only) | — | ✅ | ✅ | — | — | ✅ | ✅ |
| WhatsApp Cloud (send only) | — | ✅ | — | — | — | — | — |
| Signal (send only) | — | ✅ | ✅ | — | — | ✅ | ✅ |
| SMS (send only) | — | — | — | — | — | — | — |
| Email (send only) | — | ✅ | ✅ | ✅ | — | — | — |
| Home Assistant | — | — | — | — | — | — | — |
| Mattermost (send only) | ✅ | ✅ | ✅ | ✅ | — | ✅ | ✅ |
| Matrix (send only) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| DingTalk | — | ✅ | ✅ | — | ✅ | — | ✅ |
| Feishu/Lark (send only) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| WeCom (send only) | ✅ | ✅ | ✅ | — | — | ✅ | ✅ |
| WeCom Callback | — | — | — | — | — | — | — |
| Weixin | ✅ | ✅ | ✅ | — | — | ✅ | ✅ |
| BlueBubbles (send only) | — | ✅ | ✅ | — | ✅ | ✅ | — |
| QQ (send only) | ✅ | ✅ | ✅ | — | — | ✅ | — |
| ntfy | — | — | — | — | — | — | — |
| IRC | — | — | — | — | — | — | — |

**Voice** = TTS audio replies and/or voice message transcription. **Images** = send/receive images. **Files** = send/receive file attachments. **Threads** = threaded conversations. **Reactions** = emoji reactions on messages. **Typing** = typing indicator while processing. **Streaming** = progressive message updates via editing.

## Architecture

```mermaid
flowchart TB
    subgraph Gateway["Hermes Gateway"]
        subgraph Adapters["Platform adapters"]
            tg[Telegram]
            dc[Discord]
            wa[WhatsApp]
            sl[Slack]
            gc[Google Chat]
            ln[LINE]
            wac[WhatsApp Cloud]
            irc[IRC]
            ntfy[ntfy]
            sig[Signal]
            sms[SMS]
            em[Email]
            ha[Home Assistant]
            mm[Mattermost]
            mx[Matrix]
            dt[DingTalk]
    fs[Feishu/Lark]
    wc[WeCom]
    wcb[WeCom Callback]
    wx[Weixin]
    bb[BlueBubbles]
    qq[QQ]
    api["API Server<br/>(OpenAI-compatible)"]
    wh[Webhooks]
        end

        store["Session store<br/>per chat"]
        agent["Agent loop"]
        cron["Cron scheduler<br/>ticks every 60s"]
    end

    tg --> store
    agent --> dc
    agent --> wa
    agent --> sl
    agent --> gc
    agent --> ln
    agent --> wac
    irc --> store
    ntfy --> store
    agent --> sig
    agent --> sms
    agent --> em
    ha --> store
    agent --> mm
    agent --> mx
    dt --> store
    agent --> fs
    agent --> wc
    wcb --> store
    wx --> store
    agent --> bb
    agent --> qq
    api --> store
    wh --> store
    store --> agent
    cron --> store
```

Each platform adapter that can receive takes in messages, routes them through a per-chat session store, and sends them to the agent. The gateway also runs the cron scheduler, ticking every 60 seconds to execute any due jobs.

## Quick Setup

The easiest way to configure messaging platforms is the interactive wizard:

```bash
hermes gateway setup        # Interactive setup for all messaging platforms
```

This walks you through configuring each platform with arrow-key selection, shows which platforms are already configured, and offers to start/restart the gateway when done.

## Gateway Commands

```bash
hermes gateway              # Run in foreground
hermes gateway setup        # Configure messaging platforms interactively
hermes gateway install      # Install as a user service (Linux) / launchd service (macOS)
sudo hermes gateway install --system   # Linux only: install a boot-time system service
hermes gateway start        # Start the default service
hermes gateway stop         # Stop the default service
hermes gateway status       # Check default service status
hermes gateway status --system         # Linux only: inspect the system service explicitly
```

Each profile runs its own gateway, either on its own or, with `gateway.multiplex_profiles: true`, started and watched by the default profile's gateway. `reformed gateway migrate --multiplex --dry-run` checks, without changing anything, whether your profiles could share the default profile's gateway, for example whether two of them hold the same bot token; see [Profiles](/user-guide/profiles#one-gateway-for-several-profiles).

## Chat Commands (Inside Messaging)

| Command | Description |
|---------|-------------|
| `/new` or `/reset` | Start a fresh conversation |
| `/model [provider:model]` | Show or change the model (supports `provider:model` syntax) |
| `/personality [name]` | Set a personality |
| `/retry` | Retry the last message |
| `/undo` | Remove the last exchange |
| `/status` | Show session info |
| `/stop` | Stop the running agent |
| `/approve` | Approve a pending dangerous command |
| `/deny` | Reject a pending dangerous command |
| `/compress` | Manually compress conversation context |
| `/title [name]` | Set or show the session title |
| `/resume [name]` | Resume a previously named session |
| `/usage` | Show token usage for this session |
| `/insights [days]` | Show usage insights and analytics |
| `/reasoning [level\|show\|hide]` | Change reasoning effort or toggle reasoning display |
| `/voice` | Only prints a note about voice routes |
| `/rollback [steps]` | Remove the last `steps` messages from session history (default 2) |
| `/background <prompt>` | Run a prompt in a separate background session |
| `/reload mcp`, `/reload skills` | Record an MCP reload request without reconnecting servers or rescan installed skills. Bare `/reload` now lists both commands in chat. Only the CLI and terminal UI reload the environment with bare `/reload`. |
| `/update` | Update Hermes Agent to the latest version |
| `/help` | Show available commands |
| `/<skill-name>` | Invoke any installed skill |

## Session Management

### Session Persistence

Sessions persist across messages until they reset. The agent remembers your conversation context.

After a reset (`/new`, a reset policy or a gateway restart) the chat starts afresh. The earlier conversation stays in `sessions.db` as a session of its own, and session search can find it from any chat on the same gateway. In the same chat it can be found once the first reply after the reset has been saved. To delete it, take its ID from the search results and run `hermes sessions delete <id>`. If the conversation was compressed, its older turns are deleted with it.

### Reset Policies

Sessions reset based on configurable policies:

| Policy | Default | Description |
|--------|---------|-------------|
| Daily | 4:00 AM | Reset at a specific hour each day |
| Idle | 1440 min | Reset after N minutes of inactivity |
| Both | (combined) | Whichever triggers first |

Configure per-platform overrides in `~/.hermes/gateway.json`:

```json
{
  "reset_by_platform": {
    "telegram": { "mode": "idle", "idle_minutes": 240 },
    "discord": { "mode": "idle", "idle_minutes": 60 }
  }
}
```

## Security

**By default, the gateway denies all users who are not in an allowlist or paired via DM.** This is the safe default for a bot with terminal access.

```bash
# Restrict to specific users (recommended):
TELEGRAM_ALLOWED_USERS=123456789,987654321
DISCORD_ALLOWED_USERS=123456789012345678
SIGNAL_ALLOWED_USERS=+155****4567,+155****6543
SMS_ALLOWED_USERS=+155****4567,+155****6543
EMAIL_ALLOWED_USERS=trusted@example.com,colleague@work.com
MATTERMOST_ALLOWED_USERS=3uo8dkh1p7g1mfk49ear5fzs5c
MATRIX_ALLOWED_USERS=@alice:matrix.org
DINGTALK_ALLOWED_USERS=user-id-1
FEISHU_ALLOWED_USERS=ou_xxxxxxxx,ou_yyyyyyyy
WECOM_ALLOWED_USERS=user-id-1,user-id-2

# Or allow
GATEWAY_ALLOWED_USERS=123456789,987654321

# Or explicitly allow all users (NOT recommended for bots with terminal access):
GATEWAY_ALLOW_ALL_USERS=true
```

On IRC, `IRC_ALLOWED_USERS` only filters senders by `nick!user@host` mask. Also list each nickname in `platforms.irc.allow_from` in `config.yaml`, or set `platforms.irc.group_policy: open` to answer everyone in the channel who matches a mask. See the [IRC guide](irc.md).

### DM Pairing (Alternative to Allowlists)

Instead of manually configuring user IDs, unknown users receive a one-time pairing code when they DM the bot:

```bash
# The user sees: "Pairing code: XKGH5N7P"
# You approve them with:
hermes pairing approve telegram XKGH5N7P

# Other pairing commands:
hermes pairing list          # View pending + approved users
hermes pairing revoke telegram 123456789  # Remove access
```

Pairing codes expire after 1 hour, are rate-limited, and use cryptographic randomness.

## Interrupting the Agent

Send any message while the agent is working to interrupt it. Key behaviors:

- **In-progress terminal commands are killed immediately** (SIGTERM, then SIGKILL after 1s)
- **Tool calls are cancelled** — only the currently-executing one runs, the rest are skipped
- **Multiple messages are combined** — messages sent during interruption are joined into one prompt
- **`/stop` command** — interrupts without queuing a follow-up message
- **Other chats do not wait** — up to 16 turns run at the same time. A further one starts when a place is free, and `/stop` reaches it whilst it waits.

The API server, webhooks and Home Assistant events work differently: each of them handles one message at a time, so a new one waits and does not interrupt.

### Queue vs interrupt vs steer (busy-input mode)

By default, messaging a busy agent interrupts it. Two other modes are available:

- `queue` — follow-up messages wait and run as the next turn after the current task finishes.
- `steer` — follow-up messages are injected into the current run via `/steer`, arriving at the agent after the next tool call. No interrupt, no new turn. Falls back to `queue` behavior if the agent hasn't started yet.

```yaml
display:
  busy_input_mode: steer   # or queue, or interrupt (default)
  busy_ack_enabled: true   # set to false to suppress the ⚡/⏳/⏩ chat reply entirely
```

The first time you message a busy agent on any platform, Hermes appends a one-line reminder to the busy-ack explaining the knob (`"💡 First-time tip — …"`). The reminder fires once per install — a flag under `onboarding.seen.busy_input_prompt` latches it. Delete that key to see the tip again.

If you find the busy-ack noisy — especially with voice input or rapid-fire messages — set `display.busy_ack_enabled: false`. Your input is still queued/steered/interrupts as normal, only the chat reply is silenced.

## Tool Progress Notifications

Control how much tool activity is displayed in `~/.hermes/config.yaml`:

```yaml
display:
  tool_progress: all    # off | new | all | verbose
  tool_progress_command: false  # set to true to enable /verbose in messaging
```

When enabled, the bot sends status messages as it works:

```text
💻 `ls -la`...
🔍 web_search...
📄 web_extract...
```

## Status Notices

The bot also reports routine steps, such as `Preflight compression check` or a retried request. To hide them in every chat, or on 1 platform only:

```yaml
display:
  status_notices: false      # default: true
  platforms:
    discord:
      status_notices: true   # keep them on Discord
```

Restart the gateway after you change this. It also hides warnings that a long chat is running out of room. Problems, such as a reply that was cut off, still appear.

## Background Sessions

Run a prompt in a separate background session so the agent works on it independently while your main chat stays responsive:

```
/background Check all servers in the cluster and report any that are down
```

Hermes confirms immediately:

```
🔄 Background task started: "Check all servers in the cluster..."
   Task ID: bg_143022_a1b2c3
```

### How It Works

Each `/background` prompt spawns a **separate agent instance** that runs asynchronously:

- **Isolated session** — the background agent has its own session with its own conversation history. It has no knowledge of your current chat context and receives only the prompt you provide.
- **Same configuration** — inherits your model, provider, toolsets, reasoning settings, and provider routing from the current gateway setup.
- **Non-blocking** — your main chat stays fully interactive. Send messages, run other commands, or start more background tasks while it works.
- **Result delivery** — when the task finishes, the result is sent back to the **same chat or channel** where you issued the command, prefixed with "✅ Background task complete". If it fails, you'll see "❌ Background task failed" with the error.

### Background Process Notifications

When the agent running a background session uses `terminal(background=true)` to start long-running processes (servers, builds, etc.), the gateway can push status updates to your chat. Control this with `display.background_process_notifications` in `~/.hermes/config.yaml`:

```yaml
display:
  background_process_notifications: all    # all | result | error | off
```

| Mode | What you receive |
|------|-----------------|
| `all` | Running-output updates **and** the final completion message (default) |
| `result` | Only the final completion message (regardless of exit code) |
| `error` | Only the final message when the exit code is non-zero |
| `off` | No process watcher messages at all |

### Use Cases

- **Server monitoring** — "/background Check the health of all services and alert me if anything is down"
- **Long builds** — "/background Build and deploy the staging environment" while you continue chatting
- **Research tasks** — "/background Research competitor pricing and summarize in a table"
- **File operations** — "/background Organize the photos in ~/Downloads by date into folders"

:::tip
Background tasks on messaging platforms are fire-and-forget — you don't need to wait or check on them. Results arrive in the same chat automatically when the task finishes.
:::

## Restarts

A gateway restart does not lose a reply, short of the attempt cap below and a send that may have arrived. Before a turn runs, the gateway writes one private record for that turn under `~/.hermes/gateway/pending-replies/`; when the agent answers, the record saves the reply before sending and goes once the reply is sent. On platforms where a message can interrupt the agent, a message that still waits for its turn has a record too. On the next start, before any chat is read, the gateway takes over each record a stopped process left under a lock serialised with new turn records, so later messages in the same chat cannot overwrite it, and then handles each one:

- a reply that was ready but not sent is sent, headed 'Reply recovered after a gateway restart:';
- a turn the restart cut off before it answered, or a message whose turn had not started, gets one notice asking you to send the message again. The turn is not run again, as that could repeat its commands, file writes or messages.

Each send attempt is recorded before it is made, starting with the turn's own live send; a gateway that stops after counting an attempt but before sending still consumes that attempt. Failed recovery sends are retried every minute until delivered or capped, and a record is dropped once 3 attempts have been recorded. Delivery is at least once: a gateway that stops after a send but before deleting the record sends it again on the next start within the cap. A reply is not sent again if its send failed but may still have delivered it, such as when the platform gave no answer within an hour or accepted only part of a long reply. A turn that fails deletes its record, as you already got the error. A reply whose own send failed during the turn keeps its own record across later turns in the same chat until a restart sends it.

On Linux and macOS a record whose gateway process is still running (another gateway on the same home, or an old one still finishing a turn) is left to that process, and taken over if that process stops whilst recovery retries or held-record checks are still running; on Linux and macOS a record written before the host last booted is always taken over. On Windows the gateway cannot tell, so it takes over every record a different process wrote.

On Linux and macOS the records and their folder are readable by their owner only. On Windows they take the permissions of the folder they are in (the user profile's by default).

## Service Management

### Linux (systemd)

```bash
hermes gateway install               # Install as user service
hermes gateway start                 # Start the service
hermes gateway stop                  # Stop the service
hermes gateway status                # Check status
journalctl --user -u hermes-gateway -f  # View logs

# Enable lingering (keeps running after logout)
sudo loginctl enable-linger $USER

# Or install a boot-time system service that still runs as your user
sudo hermes gateway install --system
sudo hermes gateway start --system
sudo hermes gateway status --system
journalctl -u hermes-gateway -f
```

Use the user service on laptops and dev boxes. Use the system service on VPS or headless hosts that should come back at boot without relying on systemd linger.

Avoid keeping both the user and system gateway units installed at once unless you really mean to. Hermes will warn if it detects both because start/stop/status behavior gets ambiguous.

:::info Multiple installations
If you run multiple Hermes installations on the same machine (with different `HERMES_HOME` directories), each gets its own systemd service name. The default `~/.hermes` uses `hermes-gateway`; other installations use `hermes-gateway-<hash>`. The `hermes gateway` commands automatically target the correct service for your current `HERMES_HOME`.
:::

### macOS (launchd)

```bash
hermes gateway install               # Install as launchd agent
hermes gateway start                 # Start the service
hermes gateway stop                  # Stop the service
hermes gateway status                # Check status
tail -f ~/.hermes/logs/gateway.log   # View logs
```

The generated plist lives at `~/Library/LaunchAgents/ai.hermes.gateway.plist`. It includes three environment variables:

- **PATH** — your full shell PATH at install time, with the venv `bin/` and `node_modules/.bin` prepended. This ensures user-installed tools (Node.js, ffmpeg, etc.) are available to gateway subprocesses like the WhatsApp bridge.
- **VIRTUAL_ENV** — points to the Python virtualenv so tools can resolve packages correctly.
- **HERMES_HOME** — scopes the gateway to your Hermes installation.

:::tip PATH changes after install
launchd plists are static — if you install new tools (e.g. a new Node.js version via nvm, or ffmpeg via Homebrew) after setting up the gateway, run `hermes gateway install` again to capture the updated PATH. The gateway will detect the stale plist and reload automatically.
:::

:::info Multiple installations
Like the Linux systemd service, each `HERMES_HOME` directory gets its own launchd label. The default `~/.hermes` uses `ai.hermes.gateway`; other installations use `ai.hermes.gateway-<suffix>`.
:::

## Platform-Specific Toolsets

Each platform has its own toolset:

| Platform | Toolset | Capabilities |
|----------|---------|--------------|
| CLI | `core` | 16 everyday tools; [add more](/reference/toolsets-reference) |
| Telegram and the other chat platforms | `hermes-telegram` | Same as `hermes-cli`, without `clarify`. `hermes-discord`, `hermes-slack` and `hermes-whatsapp` are the same |
| API Server | `hermes-api-server` | `hermes-cli` without `clarify`, skills, text-to-speech, video generation or Spotify |

## Next Steps

- [Telegram Setup](telegram.md)
- [Discord Setup](discord.md)
- [Slack Setup](slack.md)
- [WhatsApp Setup](whatsapp.md)
- [Signal Setup](signal.md)
- [SMS Setup (Twilio)](sms.md)
- [Email Setup](email.md)
- [Home Assistant Integration](homeassistant.md)
- [Mattermost Setup](mattermost.md)
- [Matrix Setup](matrix.md)
- [DingTalk Setup](dingtalk.md)
- [Feishu/Lark Setup](feishu.md)
- [WeCom Setup](wecom.md)
- [WeCom Callback Setup](wecom-callback.md)
- [Weixin Setup (WeChat)](weixin.md)
- [BlueBubbles Setup (iMessage)](bluebubbles.md)
- [QQBot Setup](qqbot.md)
- [IRC Setup](irc.md)
- [Google Chat Setup (send only)](google_chat.md)
- [LINE Setup (send only)](line.md)
- [WhatsApp Cloud Setup (send only)](whatsapp-cloud.md)
- [Teams Meetings Pipeline](teams-meetings.md)
- [Open WebUI + API Server](open-webui.md)
- [Webhooks](webhooks.md)
