---
sidebar_position: 8
title: "Mattermost"
description: "Send scheduled job results from Reformed Agent to Mattermost"
---

# Mattermost Setup

Reformed Agent posts to a Mattermost server as a bot, through the server's REST API (v4).

:::warning Sending only
The gateway does not receive Mattermost messages. You cannot chat with the agent, run a command or approve an action from Mattermost. To chat, use a platform that can receive messages, such as [Telegram](telegram.md).
:::

## What it can send

- The results of scheduled jobs that deliver to `mattermost`.
- Messages that the agent sends with its `send_message` tool, which is off by default. [Turn it on](whatsapp-cloud.md#step-3-let-the-agent-send-messages), then ask from a platform that can receive messages.
- Files and images from your computer, as attachments.
- Images with a web address, which the gateway downloads first. If the download fails, the address goes out as text.

## Set up the gateway

1. As a Mattermost system admin, open **System Console → Integrations → Bot Accounts** and turn on **Enable Bot Account Creation**.
2. Open **Integrations → Bot Accounts** from the main menu and select **Add Bot Account**. The `Member` role is enough.
3. Copy the token. Mattermost shows it only once, and anyone who has it controls the bot. If you lose it, create a new one in the bot account settings.
4. Add the bot to each channel that it should post in, with **Add Members** in the channel's menu.
5. Open **View Info** in the channel's menu and copy the channel ID.

If you are not a system admin, ask yours to turn on bot accounts and create one for you. A personal access token works too, but the agent then posts as your own user.

Run the gateway wizard, select Mattermost and enter the values:

```bash
reformed gateway setup
```

The wizard saves the settings in `config.yaml` in the agent's home folder, which is `~/.reformed-agent` by default. You can also write them yourself:

```yaml
platforms:
  mattermost:
    enabled: true
    token: "your bot token"
    server_url: "https://mm.example.com"
```

Put the settings directly under `platforms.mattermost`, not under `extra`. Keep this file private, because it holds a secret. To keep the token out of it, [use environment variables](#use-environment-variables).

If you use a named profile, its files are in `~/.reformed-agent/profiles/<name>/`. Add `--profile <name>` straight after `reformed` in every command.

Then start the gateway and leave it running. It runs the scheduled jobs and sends their results:

```bash
reformed gateway run
```

## Choose who gets scheduled results

In another terminal, create a job that names the channel ID:

```bash
reformed cron create --schedule '0 9 * * *' --prompt 'Summarise the latest technology news.' --deliver mattermost:abc123def456ghi789jkl012mn
```

This job runs at 9 am UTC each day. To use plain `mattermost` as the target, set the channel ID in the environment variable `MATTERMOST_HOME_CHANNEL` and restart the gateway.

Do not test with `reformed cron run`, which prints the result in the terminal and does not send it.

### Use environment variables

You can put these in the `.env` file in the agent's home folder instead. The token also turns the platform on, unless `config.yaml` has `enabled: false`:

```bash
MATTERMOST_SERVER_URL=https://mm.example.com
MATTERMOST_TOKEN=your-bot-token
MATTERMOST_HOME_CHANNEL=your-channel-id
```

`MATTERMOST_TEAM_ID` is optional.

### Reply in threads

To let a message that names a thread arrive in that thread, set the reply mode. The default is `off`, which posts every message in the channel itself:

```yaml
platforms:
  mattermost:
    reply_to_mode: thread
```

## Troubleshooting

| Problem | What to do |
|---------|------------|
| `Mattermost is enabled but server_url/token is missing` | Set both values, or run `reformed gateway setup`. |
| Mattermost replies 401 | The token is wrong or was revoked. Create a new one for the bot. To check a token, use the command below. |
| Mattermost replies 403 | Add the bot to the channel. |
| `Gateway startup failed: platforms are enabled but no adapters registered` | No platform could start. Correct the settings named in the message above this one. |

This command prints the bot's details if the token is valid. Set `MATTERMOST_TOKEN` in your terminal first:

```bash
curl -H "Authorization: Bearer $MATTERMOST_TOKEN" https://mm.example.com/api/v4/users/me
```
