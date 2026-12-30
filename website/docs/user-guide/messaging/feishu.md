---
sidebar_position: 11
title: "Feishu / Lark"
description: "Send scheduled job results from Reformed Agent to Feishu"
---

# Feishu / Lark Setup

Reformed Agent sends messages to Feishu as a bot. It always uses the Feishu address `open.feishu.cn`. No setting changes it to the Lark address, so an app from the Lark console does not work.

:::warning Sending only
The gateway does not receive Feishu messages. You cannot chat with the agent, run a command or approve an action from Feishu. To chat, use a platform that can receive messages, such as [Telegram](telegram.md).
:::

## What it can send

- The results of scheduled jobs that deliver to `feishu`.
- Messages that the agent sends with its `send_message` tool, which is off by default. [Turn it on](whatsapp-cloud.md#step-3-let-the-agent-send-messages), then ask from a platform that can receive messages.
- Images, audio and other files from your computer. The gateway uploads them to Feishu first. A caption follows as a separate message.
- Images with a web address, which the gateway downloads first. A caption goes in the same message. If the download fails, the address goes out as text.

Text goes out as plain text, so Markdown symbols can appear.

## Set up the gateway

In the [Feishu developer console](https://open.feishu.cn/):

1. Create an app and turn on its **Bot** capability.
2. Give it permission to send messages as the bot and to upload images and files.
3. Publish the app, then add the bot to the group that it should post in.
4. Copy the **App ID** and the **App Secret**.

You do not need event subscriptions, a callback URL or interactive cards. The wizard also asks for a verification token and an encrypt key. Leave both empty.

Run the gateway wizard, select Feishu and enter the values:

```bash
reformed gateway setup
```

The wizard saves the settings in `config.yaml` in the agent's home folder, which is `~/.reformed-agent` by default. You can also write them yourself:

```yaml
platforms:
  feishu:
    enabled: true
    app_id: "cli_xxx"
    app_secret: "your app secret"
```

Put the settings directly under `platforms.feishu`, not under `extra`. Keep this file private, because it holds a secret. To keep the secret out of it, write `app_secret: ${FEISHU_APP_SECRET}` and put `FEISHU_APP_SECRET` in the `.env` file in the same folder. The gateway does not read that variable by itself.

If you use a named profile, its files are in `~/.reformed-agent/profiles/<name>/`. Add `--profile <name>` straight after `reformed` in every command.

Then start the gateway and leave it running. It runs the scheduled jobs and sends their results:

```bash
reformed gateway run
```

## Choose who gets scheduled results

In another terminal, create a job that names the ID of the chat, which starts with `oc_`:

```bash
reformed cron create --schedule '0 9 * * *' --prompt 'Summarise the latest technology news.' --deliver feishu:oc_xxx
```

This job runs at 9 am UTC each day. To use plain `feishu` as the target, set the chat ID in the environment variable `FEISHU_HOME_CHANNEL` and restart the gateway.

Do not test with `reformed cron run`, which prints the result in the terminal and does not send it.

The adapter does not accept a user ID or an email address.

The gateway reads the App ID and the App Secret from `config.yaml` only. It checks them with Feishu when it starts, so it needs a working connection at that point.

## Troubleshooting

| Problem | What to do |
|---------|------------|
| `Feishu is enabled but app_id/app_secret is missing` | Set both values under `platforms.feishu`, or run `reformed gateway setup`. |
| The adapter does not start | Feishu refused the App ID or the App Secret, or the gateway cannot reach `open.feishu.cn`. |
| A message does not arrive | Check that the bot is in the group and that the published version of the app may send messages. |
| `Gateway startup failed: platforms are enabled but no adapters registered` | No platform could start. Correct the settings named in the message above this one. |
