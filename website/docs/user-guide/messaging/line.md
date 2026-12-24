---
sidebar_position: 17
title: "LINE"
description: "What the LINE adapter in Reformed Agent can do, and how to turn it on"
---

# LINE Setup

Reformed Agent has an adapter for the LINE Messaging API that can only send. The gateway does not receive LINE messages, so you cannot chat with the agent from LINE. To chat, use a platform that can receive messages, such as [IRC](/user-guide/messaging/irc).

It can send the results of scheduled jobs, and messages that you ask the agent to send from another chat platform.

The adapter was tested against recorded replies, not against LINE's live service. This guide assumes that you have already run `reformed setup`.

## Step 1: Create a Messaging API Channel

In the [LINE Developers Console](https://developers.line.biz/console/):

1. Create a provider, then a **Messaging API** channel under it.
2. Copy the **Channel secret** from the **Basic settings** tab.
3. In the **Messaging API** tab, issue a **Channel access token (long-lived)** and copy it.
4. Add the bot as a friend, or invite it to the group that it should post in.

You do not need to set a webhook URL, because the gateway receives nothing from LINE.

Anyone with the token can send messages as the bot. Do not share the token or the secret, and do not commit them to Git.

## Step 2: Configure Reformed Agent

Add these lines to `~/.reformed-agent/.env`. If you use a named profile, edit `~/.reformed-agent/profiles/<name>/.env` instead, and add `--profile <name>` straight after `reformed` in every command in this guide.

```bash
LINE_CHANNEL_ACCESS_TOKEN=your-channel-access-token
LINE_CHANNEL_SECRET=your-channel-secret
```

Both are required. The adapter does not start without the secret.

Then turn the adapter on in the profile's `config.yaml`. The variables alone do not turn it on, and `reformed gateway setup` does not offer LINE. Merge this into any existing `platforms` section.

```yaml
platforms:
  line:
    enabled: true
```

### Settings

Put these keys directly under `line`. A value in `config.yaml` takes priority over the environment variable.

| Key | Environment variable | Purpose |
|-----|----------------------|---------|
| `token` or `channel_access_token` | `LINE_CHANNEL_ACCESS_TOKEN` | Channel access token. Required |
| `channel_secret` | `LINE_CHANNEL_SECRET` | Channel secret. Required |
| `home_channel` | `LINE_HOME_CHANNEL` | User, group or room ID for a scheduled job that names none. The variable takes priority |
| `api_base_url` | None | API address. The default is `https://api.line.me` |

Leave out `allowed_users`, `allowed_groups`, `allowed_rooms` and `allow_all_users`, which apply only to incoming messages.

## Step 3: Start the Gateway

```bash
reformed gateway run
```

The gateway does not check the token at startup, so a wrong token shows up only when a message fails.

## Step 4: Send a Message

Leave the gateway running. In another terminal, create a job that names the user, group or room. Replace `U4af4980629` with a full ID:

```bash
reformed cron create --schedule '0 9 * * *' --prompt 'Summarise the latest technology news.' --deliver line:U4af4980629
```

This job runs at 9 am UTC each day. If you set `LINE_HOME_CHANNEL`, `--deliver line` is enough.

Do not test with `reformed cron run`, which prints the result in the terminal and does not send it.

The agent can also send with its `send_message` tool, which is off by default. [Turn it on](/user-guide/messaging/whatsapp-cloud#step-3-let-the-agent-send-messages), then ask from another chat platform.

## How the Adapter Sends

- **Destination:** a LINE user ID, which starts with `U`, a group ID, which starts with `C`, or a room ID, which starts with `R`.
- **Cost:** the gateway sends push messages, which may cost money on your LINE plan.
- **Text** is sent without formatting. Markdown symbols can appear as written.
- **Long messages** are split into bubbles of up to 4,500 bytes, with at most 5 bubbles in each request to LINE.
- **Images** need an HTTPS link that LINE can open. The URL must end in an image extension such as `.png` or `.jpg`, or the Markdown is usually sent as written.
- **Files** on the gateway's computer cannot be sent.
- **Timeouts:** if LINE does not answer in time, the message may still have arrived. Sending it again can show it twice.

## Troubleshooting

### 'LINE enabled but failed to initialize'

The gateway prints this at startup with the reason, then skips LINE. `LINE channel_secret must not be empty` means that `LINE_CHANNEL_SECRET` is missing. Check the spelling of both variables and that they are in the `.env` file of the profile that you started.

If no other platform starts, the gateway stops with `Gateway startup failed: platforms are enabled but no adapters registered.`
