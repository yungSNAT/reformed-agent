---
sidebar_position: 14
title: "WeCom (Enterprise WeChat)"
description: "Send scheduled job results from Reformed Agent to WeCom"
---

# WeCom (Enterprise WeChat)

Reformed Agent sends messages to [WeCom](https://work.weixin.qq.com/) (企业微信) through the API for self-built apps.

:::warning Sending only
The gateway does not receive WeCom messages. You cannot chat with the agent, run a command or approve an action from WeCom. To chat, use [WeCom Callback](wecom-callback.md) or another platform that can receive messages, such as [Telegram](telegram.md).
:::

## What it can send

- The results of scheduled jobs that deliver to `wecom`.
- Messages that the agent sends with its `send_message` tool, which is off by default. [Turn it on](whatsapp-cloud.md#step-3-let-the-agent-send-messages), then ask from a platform that can receive messages.
- Files and images from your computer, which the gateway uploads to WeCom first.
- Images with a web address, which the gateway downloads first. If the download fails, the address goes out as text.

## Set up the gateway

In the [WeCom admin console](https://work.weixin.qq.com/), create a self-built app and note:

- the Corp ID
- the app's Agent ID
- the app's secret

Let the app reach the people who should get its messages.

Run the gateway wizard, select WeCom and enter the values:

```bash
reformed gateway setup
```

The wizard saves the settings in `config.yaml` in the agent's home folder, which is `~/.reformed-agent` by default. You can also write them yourself:

```yaml
platforms:
  wecom:
    enabled: true
    corp_id: "your corp ID"
    agent_id: "1000002"
    secret: "your app secret"
```

Put the settings directly under `platforms.wecom`, not under `extra`. Keep the quotation marks around the Agent ID, because a plain number counts as missing. Keep this file private, because it holds a secret. To keep the secret out of it, write `secret: ${WECOM_SECRET}` and put `WECOM_SECRET` in the `.env` file in the same folder. The gateway does not read that variable by itself.

If you use a named profile, its files are in `~/.reformed-agent/profiles/<name>/`. Add `--profile <name>` straight after `reformed` in every command.

Then start the gateway and leave it running. It runs the scheduled jobs and sends their results:

```bash
reformed gateway run
```

## Choose who gets scheduled results

In another terminal, create a job that names a WeCom user ID or a group chat ID:

```bash
reformed cron create --schedule '0 9 * * *' --prompt 'Summarise the latest technology news.' --deliver wecom:zhangsan
```

This job runs at 9 am UTC each day. To use plain `wecom` as the target, set the user ID or chat ID in the environment variable `WECOM_HOME_CHANNEL` and restart the gateway.

Do not test with `reformed cron run`, which prints the result in the terminal and does not send it.

The gateway treats an ID of 8 or more characters that starts with `wr`, `ww` or `wm` as a group, and any other ID as a user.

The gateway reads these 3 settings from `config.yaml` only. The ID and secret of a WeCom AI Bot do not work.

## Troubleshooting

| Problem | What to do |
|---------|------------|
| `WeCom is enabled but corp_id/agent_id/secret is missing` | Set all 3 values under `platforms.wecom`, or run `reformed gateway setup`. |
| `WeCom API error` | Read the rest of the message, which comes from WeCom. |
| Messages stop arriving | Restart the gateway. It asks WeCom for an access token once and keeps it until it stops. |
| `Gateway startup failed: platforms are enabled but no adapters registered` | No platform could start. Correct the settings named in the message above this one. |
