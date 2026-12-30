# QQ Bot

Reformed Agent sends QQ messages through the [Official QQ Bot API (v2)](https://bot.q.qq.com/wiki/develop/api-v2/).

:::warning Sending only
The gateway does not receive QQ messages. You cannot chat with the agent, run a command or approve an action from QQ. To chat, use a platform that can receive messages, such as [Telegram](telegram.md).
:::

## What it can send

- Messages that the agent sends with its `send_message` tool, which is off by default. [Turn it on](whatsapp-cloud.md#step-3-let-the-agent-send-messages), then ask from a platform that can receive messages.
- Images from your computer or from a web address.
- For any other file, the file name and the caption as text. The file itself is not sent.

Scheduled jobs cannot deliver to QQ, because `reformed cron create` has no QQ target.

## Set up the gateway

Register an app at [q.qq.com](https://q.qq.com) and note:

- the App ID
- the client secret, which the site calls the App Secret

Run the gateway wizard, select QQBot and enter the values:

```bash
reformed gateway setup
```

The wizard saves the settings in `config.yaml` in the agent's home folder, which is `~/.reformed-agent` by default. You can also write them yourself:

```yaml
platforms:
  qqbot:
    enabled: true
    app_id: "your app ID"
    client_secret: "your client secret"
    markdown_support: true  # send text as Markdown, the default
```

Put the settings directly under `platforms.qqbot`, not under `extra`. Keep the quotation marks around the App ID. Keep this file private, because it holds a secret. To keep the secret out of it, write `client_secret: ${QQ_CLIENT_SECRET}` and put `QQ_CLIENT_SECRET` in the `.env` file in the same folder. The gateway does not read that variable by itself.

If you use a named profile, its files are in `~/.reformed-agent/profiles/<name>/`. Add `--profile <name>` straight after `reformed` in every command.

Then start the gateway and leave it running:

```bash
reformed gateway run
```

## Choose who gets the messages

When you ask the agent to send a message, name the user's OpenID. The gateway treats an ID that starts with `group_`, `grp_` or `qqgroup_` as a group. This platform has no home channel variable, so each request must name the user or group.

The gateway reads the App ID and the client secret from `config.yaml` only.

## Troubleshooting

| Problem | What to do |
|---------|------------|
| `qqbot.enabled=true but app_id or client_secret is missing` | The gateway does not start without these. Set both values under `platforms.qqbot`, or run `reformed gateway setup`. |
| `QQBot API error` | Read the rest of the message, which comes from QQ. If it refuses Markdown, set `markdown_support: false`. |
| `Gateway startup failed: platforms are enabled but no adapters registered` | No platform could start. Correct the settings named in the message above this one. |
