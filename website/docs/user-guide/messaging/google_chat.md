---
sidebar_position: 12
title: "Google Chat"
description: "What the Google Chat adapter in Reformed Agent can do, and how to turn it on"
---

# Google Chat Setup

Reformed Agent has a Google Chat adapter that can only send. The gateway does not receive Google Chat messages, so you cannot chat with the agent from Google Chat. To chat, use a platform that can receive messages, such as [IRC](/user-guide/messaging/irc).

:::warning[No command sends to Google Chat]
You can turn the adapter on, but nothing in the command line tool offers it as a destination:

- `reformed cron create --deliver google_chat` is refused with `Unknown deliver target`.
- The agent's `send_message` tool does not list Google Chat.

If you need scheduled results in a chat room, use a platform that `--deliver` accepts.
:::

The adapter was tested against recorded replies, not against Google's live service. This guide assumes that you have already run `reformed setup`.

## Step 1: Create a Chat App

In the [Google Cloud console](https://console.cloud.google.com):

1. Create or choose a project and enable the Google Chat API.
2. Configure a Chat app for the project.
3. Add the app to the space that it should post in.

You do not need a Pub/Sub topic, a subscription or a callback URL, because the gateway receives nothing from Google Chat.

## Step 2: Get an Access Token

The adapter signs in with an OAuth access token that is allowed to create messages. Google lists the accepted scopes in its [reference for creating a message](https://developers.google.com/workspace/chat/api/reference/rest/v1/spaces.messages/create).

The adapter takes the token itself. It cannot read a service account key file or use a refresh token.

:::warning[The token expires]
Google's access tokens usually last about 1 hour. Reformed Agent reads the token when the gateway starts and does not renew it. After it expires, every message fails until you set a new token and restart the gateway.
:::

Anyone with the token can use its access until it expires. Do not share it or commit it to Git.

## Step 3: Configure Reformed Agent

Add the token to `~/.reformed-agent/.env`. If you use a named profile, edit `~/.reformed-agent/profiles/<name>/.env` instead, and add `--profile <name>` straight after `reformed` in every command in this guide.

```bash
GOOGLE_CHAT_ACCESS_TOKEN=your-access-token
```

Then turn the adapter on in the profile's `config.yaml`. The token alone does not turn it on, and `reformed gateway setup` does not offer Google Chat. Merge this into any existing `platforms` section.

```yaml
platforms:
  google_chat:
    enabled: true
```

### Settings

Put these keys directly under `google_chat`. A value in `config.yaml` takes priority over the environment variable.

| Key | Environment variable | Purpose |
|-----|----------------------|---------|
| `token` or `access_token` | `GOOGLE_CHAT_ACCESS_TOKEN` | Access token. Required |
| `home_space` or `home_channel` | `GOOGLE_CHAT_HOME_CHANNEL` | Space for a message that names no space, such as `spaces/AAAA1234`. Scheduled jobs do not use it |
| `api_base_url` | None | API address. The default is `https://chat.googleapis.com/v1`. It must use HTTPS unless it is on this computer |

Leave out `allowed_users`, `allow_all_users`, `inbound_audience` and `inbound_service_account`. They apply only to incoming messages, which the gateway does not receive.

## Step 4: Start the Gateway

```bash
reformed gateway run
```

The gateway does not check the token at startup, so a wrong or expired token shows up only when a message fails.

## How the Adapter Sends

- **Destination:** a space name such as `spaces/AAAA1234`, with an optional thread in the same space.
- **Text:** Markdown bold, italics, links and headings are converted to Google Chat's formatting. `<users/all>` is sent as plain `@all`, so a message does not notify everyone.
- **Long messages** are split into parts of up to 4,000 bytes and kept in 1 thread.
- **Speed:** 1 message a second in each space.
- **Images** are sent as links.
- **Files** on the gateway's computer cannot be uploaded.

## Troubleshooting

### 'Google Chat enabled but failed to initialize'

The gateway prints this at startup with the reason, then skips Google Chat. The usual cause is an empty token. Check the spelling of `GOOGLE_CHAT_ACCESS_TOKEN` and that it is in the `.env` file of the profile that you started.

If no other platform starts, the gateway stops with `Gateway startup failed: platforms are enabled but no adapters registered.`

### 'the access token is invalid or has expired'

Get a new token, replace the old one and restart the gateway.
