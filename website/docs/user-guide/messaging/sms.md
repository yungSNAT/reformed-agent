---
sidebar_position: 8
sidebar_label: "SMS (Twilio)"
title: "SMS (Twilio)"
description: "Send scheduled job results from Reformed Agent as text messages"
---

# SMS Setup (Twilio)

Reformed Agent sends text messages through [Twilio](https://www.twilio.com/).

:::warning Sending only
The gateway does not receive SMS messages. You cannot chat with the agent, run a command or approve an action from SMS. To chat, use a platform that can receive messages, such as [Telegram](telegram.md).
:::

## What it can send

- The results of scheduled jobs that deliver to `sms`.
- Messages that the agent sends with its `send_message` tool, which is off by default. [Turn it on](whatsapp-cloud.md#step-3-let-the-agent-send-messages), then ask from a platform that can receive messages.
- Media that has a web address, which goes out as an MMS. Twilio downloads it.
- For a file on your computer, the file name and the caption as text. Twilio needs a web address to send the file itself.

The gateway passes a long message to Twilio whole, so Twilio can reject a very long result. Twilio charges for the messages that it sends.

## Set up the gateway

You need these values from the [Twilio Console](https://console.twilio.com/):

- your Account SID, which starts with `AC`
- your Auth Token
- a Twilio phone number that can send SMS, with the country code first

Run the gateway wizard, select SMS and enter the values:

```bash
reformed gateway setup
```

The wizard saves the settings in `config.yaml` in the agent's home folder, which is `~/.reformed-agent` by default. You can also write them yourself:

```yaml
platforms:
  sms:
    enabled: true
    account_sid: "ACxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"
    auth_token: "your auth token"
    from_number: "+15551234567"
```

Put the settings directly under `platforms.sms`, not under `extra`. Keep this file private, because it holds a secret. To keep the secret out of it, write `auth_token: ${TWILIO_AUTH_TOKEN}` and put `TWILIO_AUTH_TOKEN` in the `.env` file in the same folder. The gateway does not read that variable by itself.

If you use a named profile, its files are in `~/.reformed-agent/profiles/<name>/`. Add `--profile <name>` straight after `reformed` in every command.

Then start the gateway and leave it running. It runs the scheduled jobs and sends their results:

```bash
reformed gateway run
```

## Choose who gets scheduled results

In another terminal, create a job that names the phone number, with the country code first:

```bash
reformed cron create --schedule '0 9 * * *' --prompt 'Summarise the latest technology news.' --deliver sms:+15559876543
```

This job runs at 9 am UTC each day. To use plain `sms` as the target, set the phone number in the environment variable `SMS_HOME_CHANNEL` and restart the gateway.

Do not test with `reformed cron run`, which prints the result in the terminal and does not send it.

The gateway reads these 3 settings from `config.yaml` only. You do not need to set a webhook in Twilio.

## The telephony skill

The optional [telephony skill](/user-guide/skills/optional/productivity/productivity-telephony) uses Twilio too, but it does not read the settings in `config.yaml`. It reads `TWILIO_ACCOUNT_SID`, `TWILIO_AUTH_TOKEN` and `TWILIO_PHONE_NUMBER` from the environment. The gateway needs the block in `config.yaml` even if the skill already works.

## Troubleshooting

| Problem | What to do |
|---------|------------|
| `SMS is enabled but account_sid/auth_token/from_number is incomplete` | Set all 3 values under `platforms.sms`, or run `reformed gateway setup`. |
| `Twilio API error` | Read the rest of the message, which comes from Twilio. The number may be wrong, or a trial account may not be allowed to message it. |
| `Twilio send failed` | The gateway got no reply. The message may still have been sent, so check the Twilio log before you send it again. |
| `Gateway startup failed: platforms are enabled but no adapters registered` | No platform could start. Correct the settings named in the message above this one. |
