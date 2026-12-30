# BlueBubbles (iMessage)

Reformed Agent sends iMessages through [BlueBubbles](https://bluebubbles.app/), a free, open source server that runs on a Mac.

:::warning Sending only
The gateway does not receive iMessage messages. You cannot chat with the agent, run a command or approve an action from iMessage. To chat, use a platform that can receive messages, such as [Telegram](telegram.md).
:::

## What it can send

- The results of scheduled jobs that deliver to `bluebubbles`.
- Messages that the agent sends with its `send_message` tool, which is off by default. [Turn it on](whatsapp-cloud.md#step-3-let-the-agent-send-messages), then ask from a platform that can receive messages.
- Files and images from your computer, as attachments. A caption follows as a separate message.
- Images with a web address, which the gateway downloads first. If the download fails, the address goes out as text.

## Set up the gateway

You need a Mac that stays on, with an Apple ID signed in to Messages and [BlueBubbles Server](https://bluebubbles.app/) running. Install the BlueBubbles [Private API helper](https://docs.bluebubbles.app/helper-bundle/installation) on it, because the gateway sends all text through the Private API. In BlueBubbles Server, open **Settings → API** and note:

- the server URL, such as `http://192.168.1.10:1234`
- the server password

The computer that runs the gateway must be able to reach that URL.

Run the gateway wizard, select BlueBubbles and enter the values:

```bash
reformed gateway setup
```

The wizard saves the settings in `config.yaml` in the agent's home folder, which is `~/.reformed-agent` by default. You can also write them yourself:

```yaml
platforms:
  bluebubbles:
    enabled: true
    server_url: "http://192.168.1.10:1234"
    password: "your server password"
```

Put the settings directly under `platforms.bluebubbles`, not under `extra`. Keep this file private, because it holds a secret. To keep the secret out of it, write `password: ${BLUEBUBBLES_PASSWORD}` and put `BLUEBUBBLES_PASSWORD` in the `.env` file in the same folder. The gateway does not read that variable by itself.

If you use a named profile, its files are in `~/.reformed-agent/profiles/<name>/`. Add `--profile <name>` straight after `reformed` in every command.

Then start the gateway and leave it running. It runs the scheduled jobs and sends their results:

```bash
reformed gateway run
```

## Choose who gets scheduled results

In another terminal, create a job that names the chat's GUID:

```bash
reformed cron create --schedule '0 9 * * *' --prompt 'Summarise the latest technology news.' --deliver 'bluebubbles:iMessage;-;+15551234567'
```

This job runs at 9 am UTC each day. Keep the quotation marks, because a chat GUID can contain `;`. To use plain `bluebubbles` as the target, set the GUID in the environment variable `BLUEBUBBLES_HOME_CHANNEL` and restart the gateway.

Do not test with `reformed cron run`, which prints the result in the terminal and does not send it.

The gateway reads the server URL and the password from `config.yaml` only. You do not need to register a webhook in BlueBubbles Server.

The adapter does not send reactions, typing indicators or read receipts, and it cannot edit a message. It needs the GUID of a chat that already exists. It does not look up a phone number or an email address, and it does not create a chat.

## Troubleshooting

| Problem | What to do |
|---------|------------|
| `BlueBubbles is enabled but server_url/password is missing` | Set both values under `platforms.bluebubbles`, or run `reformed gateway setup`. |
| `BlueBubbles send failed` | Check that the Mac is on, the server is running and the gateway's computer can open the server URL. |
| `BlueBubbles API error` | Read the rest of the message, which comes from the server. The password or the GUID may be wrong, or the Private API helper may not be connected. |
| `Gateway startup failed: platforms are enabled but no adapters registered` | No platform could start. Correct the settings named in the message above this one. |
