---
sidebar_position: 9
title: "Matrix"
description: "Send scheduled job results from Reformed Agent to a Matrix room"
---

# Matrix Setup

Reformed Agent can send the results of scheduled jobs to a Matrix room. The connection is one-way: the gateway does not read Matrix messages, so you cannot chat with the agent from Matrix.

:::warning[Messages are not end-to-end encrypted]
Reformed Agent sends every message and file without end-to-end encryption, even when the room has encryption turned on. Use a room without encryption and do not send anything there that your homeserver should not see.
:::

Release builds include Matrix support. This guide assumes that you have already run `reformed setup`.

## Step 1: Create a Bot Account

Create a separate Matrix account for the bot on your own homeserver or a public one. You can sign up in a client such as [Element](https://app.element.io) or use your homeserver's registration tool. Every message appears to come from this account.

## Step 2: Get an Access Token

Reformed Agent signs in with an access token. It cannot sign in with a password. If your homeserver accepts password sign-in through its API, this request creates a token.

On Linux, macOS or WSL:

```bash
curl -X POST https://matrix.example.org/_matrix/client/v3/login \
  -H "Content-Type: application/json" \
  -d '{
    "type": "m.login.password",
    "identifier": {"type": "m.id.user", "user": "@reformed-bot:matrix.example.org"},
    "password": "your-password"
  }'
```

Copy the `access_token` value from the response.

In Windows PowerShell, run these 2 lines. The second prints the token.

```powershell
$body = @{ type = 'm.login.password'; identifier = @{ type = 'm.id.user'; user = '@reformed-bot:matrix.example.org' }; password = 'your-password' } | ConvertTo-Json
Invoke-RestMethod -Method Post -Uri https://matrix.example.org/_matrix/client/v3/login -ContentType 'application/json' -Body $body | Select-Object -ExpandProperty access_token
```

Your shell may keep the password in its history, so delete that entry afterwards.

If the request is refused, sign in to Element as the bot and copy the token from **Settings**, **Help & About**, **Advanced**. Do not sign out of that session, because signing out cancels the token. Some homeservers give Element tokens that expire after a few minutes. Those tokens do not work here, because Reformed Agent cannot renew them.

:::warning[Keep your access token safe]
Anyone with the token can use the bot's Matrix account. Do not share it or commit it to Git. If it leaks, sign the bot out of all sessions and create a new token.
:::

## Step 3: Add the Bot to a Room

1. Create a room and turn encryption off when you create it, because you cannot turn it off later. Then invite the bot's account.
2. Sign in to a Matrix client as the bot and accept the invitation. The gateway does not accept invitations for you.
3. Copy the room ID, which starts with `!`. In Element, look in the room's advanced settings. Do not use a room alias, which starts with `#`.

Use a separate room, not a direct message. Many clients encrypt direct messages by default.

## Step 4: Configure Reformed Agent

Add these lines to `~/.reformed-agent/.env`. If you use a named profile, edit `~/.reformed-agent/profiles/<name>/.env` instead, and add `--profile <name>` straight after `reformed` in every command in this guide.

```bash
MATRIX_HOMESERVER_URL=https://matrix.example.org
MATRIX_USER_ID=@reformed-bot:matrix.example.org
MATRIX_ACCESS_TOKEN=your-access-token
MATRIX_HOME_ROOM=!abc123:matrix.example.org
```

The first 3 values are required. Include `https://` in the homeserver URL and leave out the trailing slash. `MATRIX_ACCESS_TOKEN` also turns the Matrix connection on.

### Use config.yaml instead

You can keep the homeserver URL, user ID and home room in the profile's `config.yaml`. Leave the token in the `.env` file. Merge this into any existing `platforms` section.

```yaml
platforms:
  matrix:
    enabled: true
    homeserver_url: https://matrix.example.org
    user_id: "@reformed-bot:matrix.example.org"
    token: ${MATRIX_ACCESS_TOKEN}
    room_id: "!abc123:matrix.example.org"
```

`${MATRIX_ACCESS_TOKEN}` refers to the variable in the environment or the profile's `.env`. If a Matrix variable from Step 4 is also set there, it takes priority over the value in `config.yaml`.

### Use the setup wizard

Run `reformed gateway setup`, select Matrix with the space bar and press Enter. The wizard asks for the homeserver URL, user ID, access token and room ID, then saves them in `config.yaml`. This includes the access token, so do not share or commit that file. Scheduled jobs use the room ID that it saves as the home room, unless `MATRIX_HOME_ROOM` is set.

## Step 5: Start the Gateway

```bash
reformed gateway run
```

Leave the gateway running. It runs the scheduled jobs and sends their results. Restart it after you change the Matrix settings.

## Step 6: Send a Test Message

In another terminal, create a job that runs once within about 5 minutes.

```bash
reformed cron create --schedule '*/5 * * * *' --repeat 1 --prompt 'Reply with one short greeting.' --deliver matrix
```

The greeting should appear in the room after the job runs. Do not test with `reformed cron run`, which prints the result in the terminal and does not send it to Matrix.

## Home Room

`--deliver matrix` sends the result to the home room. This is the room in `MATRIX_HOME_ROOM` or, when that is unset, the room ID that setup saved in `config.yaml`. To send a job to a different room, add its ID.

```bash
reformed cron create --schedule '0 9 * * *' --name 'Morning news' --prompt 'Summarise the latest technology news.' --deliver matrix --deliver-chat-id '!def456:matrix.example.org'
```

This job runs at 9 am UTC each day. The bot's account must have joined that room too.

## What Arrives in the Room

- **Text** is sent as plain text, so Markdown symbols appear as written. Each result is a new message in the room, not a reply in a thread.
- **Long results** are cut to 4,000 characters. The message ends with the path of a full copy, which the gateway saves in `cron/output` inside the profile's folder.
- **Images** linked in Markdown, such as `![Chart](https://example.com/chart.png)`, are downloaded and sent as images. This works when the URL ends in an image extension such as `.png` or `.jpg`. If the download fails, the link is sent as text.
- **Files** on the gateway's computer are sent when the result contains a line such as `MEDIA:/home/me/report.pdf`. Use the full path of a file that exists. The gateway refuses files in protected locations, such as credential folders. Audio arrives as an audio file, not a voice message.
- **Line breaks** in the text are lost when the result contains an image or a file.
- **Failed jobs** send a message with the error and the job's name, or its ID if it has no name.

## Troubleshooting

### The bot does not reply

The gateway does not read Matrix messages. Use the terminal or another [messaging platform](/user-guide/messaging) to talk to the agent.

### 'homeserver_url/user_id/access_token is incomplete'

The gateway prints this at startup when Matrix is on but the homeserver URL, user ID or token is empty. It then skips Matrix. Check the spelling of each name. The homeserver variable is `MATRIX_HOMESERVER_URL`.

If no other platform starts, the gateway stops with `Gateway startup failed: platforms are enabled but no adapters registered.`

The 'incomplete' message does not always appear when `MATRIX_ACCESS_TOKEN` is missing from `.env`:

- If you use only `.env`, Matrix stays off. The `Enabled platforms` line in the startup output does not list `matrix`.
- If you use the `config.yaml` example, Matrix starts without a valid token and every message fails.

### No message arrives

The gateway does not check the token at startup, so a wrong token shows up only when it sends a message. Check these in order.

1. The gateway is running and `reformed cron list --all` shows the job.
2. A home room is set or the job has its own room ID. Without either, the gateway sends nothing and prints no warning.
3. The gateway's terminal output. If sending failed, a line with `cron gateway delivery failed` gives the reason. `No adapter registered for platform: matrix` means that Matrix did not start, so check the 3 required values.
4. The bot's account has joined the room.
5. The token works. This request should return the bot's user ID. In Windows PowerShell, type `curl.exe` instead of `curl`.

```bash
curl -H "Authorization: Bearer your-access-token" https://matrix.example.org/_matrix/client/v3/account/whoami
```

### 'no gateway user allowlist configured'

This warning covers every platform that the gateway runs, not only Matrix. Set the allowlist of each platform that people can message the agent from, such as `TELEGRAM_ALLOWED_USERS`, even if the warning does not appear.

An allowlist does not change what the gateway sends to Matrix. If Matrix is your only platform, you can hide the warning by adding your own Matrix ID to the profile's `.env`.

```bash
MATRIX_ALLOWED_USERS=@alice:matrix.example.org
```
