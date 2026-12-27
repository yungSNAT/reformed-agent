---
sidebar_position: 18
title: "WhatsApp Cloud"
description: "Let Reformed Agent send WhatsApp messages through Meta's Cloud API"
---

# WhatsApp Cloud Setup

Reformed Agent can send WhatsApp messages from a business number through Meta's WhatsApp Cloud API. The connection is one-way: the gateway does not receive WhatsApp messages, so you cannot chat with the agent from WhatsApp.

To send a message, you ask the agent from another chat platform that the gateway runs, such as Telegram or [IRC](/user-guide/messaging/irc). [Scheduled jobs](#send-the-results-of-a-scheduled-job) can also send their results to WhatsApp Cloud, and need no other platform.

The adapter was tested against recorded replies, not against Meta's live service. This guide assumes that you have already run `reformed setup` and, unless you want only scheduled jobs, set up the other chat platform.

:::info[This is not the `whatsapp` platform]
The `reformed whatsapp` command and the `WHATSAPP_` variables without `CLOUD` in their names belong to the separate `whatsapp` platform and do not affect this one.
:::

## Step 1: Create a Meta App

In [Meta for Developers](https://developers.facebook.com/apps/):

1. Create an app and add WhatsApp to it.
2. Copy the **Phone number ID** of the number that should send the messages. This is Meta's ID for the number, not the phone number itself.
3. Create an access token that is allowed to send WhatsApp messages from that number.

The temporary token that Meta offers for testing expires. Reformed Agent does not renew tokens, so use a longer-lasting token, such as one for a system user, if you want to keep the connection running.

You do not need to set up a webhook, because the gateway receives nothing from WhatsApp.

:::warning[Keep your access token safe]
Anyone with the token can send messages from your business number. Do not share it or commit it to Git.
:::

## Step 2: Configure Reformed Agent

Add these lines to `~/.reformed-agent/.env`. If you use a named profile, edit `~/.reformed-agent/profiles/<name>/.env` instead, and add `--profile <name>` straight after `reformed` in every command in this guide.

```bash
WHATSAPP_CLOUD_ACCESS_TOKEN=your-access-token
WHATSAPP_CLOUD_PHONE_NUMBER_ID=123456789012345
```

Both are required. Then turn the adapter on in the profile's `config.yaml`. The variables alone do not turn it on, and `reformed gateway setup` does not offer WhatsApp Cloud. Merge this into any existing `platforms` section.

```yaml
platforms:
  whatsapp_cloud:
    enabled: true
```

### Settings

Put these keys directly under `whatsapp_cloud`. A value in `config.yaml` takes priority over the environment variable.

| Key | Environment variable | Purpose |
|-----|----------------------|---------|
| `token` or `access_token` | `WHATSAPP_CLOUD_ACCESS_TOKEN` | Access token. Required |
| `phone_number_id` | `WHATSAPP_CLOUD_PHONE_NUMBER_ID` | Meta's ID for the sending number. Required |
| `home_channel` | `WHATSAPP_CLOUD_HOME_CHANNEL` | Recipient for a scheduled job that names none. The variable takes priority |
| `api_version` | `WHATSAPP_CLOUD_API_VERSION` | Graph API version. The default is `v26.0` |
| `api_base_url` | None | API address. Only `https://graph.facebook.com`, the default, or a server on this computer is accepted |

Leave out `app_secret`, `verify_token`, `waba_id`, `allowed_users` and `allow_all_users`. They apply only to incoming messages, which the gateway does not receive.

## Step 3: Let the Agent Send Messages

Skip this step if you want only scheduled jobs.

The agent sends with its `send_message` tool, which is off by default. Turn it on:

```bash
reformed tools enable send_message
```

:::warning[This applies to every platform]
The tool becomes available on every chat platform that the gateway runs, unless you saved an empty tool list for that platform. Anyone who can talk to the agent can then ask it to message any number, and Meta may charge you. Set an allowlist for each platform first.
:::

## Step 4: Start the Gateway

```bash
reformed gateway run
```

Restart the gateway after you change any of these settings.

## Step 5: Send a Test Message

From the other chat platform, ask the agent to send a message and give the full number:

```text
Use WhatsApp Cloud to send 'Hello from Reformed Agent' to +61400000000.
```

Replace the number with one that you control. Meta may limit a test number to recipients that you have registered with it.

Check that the message arrives on the phone. 'Sent' means only that Meta accepted the request.

### Send the Results of a Scheduled Job

Leave the gateway running. In another terminal, create a job that names the full number:

```bash
reformed cron create --schedule '0 9 * * *' --prompt 'Summarise the latest technology news.' --deliver whatsapp_cloud:+61400000000
```

This job runs at 9 am UTC each day. If you set `WHATSAPP_CLOUD_HOME_CHANNEL`, `--deliver whatsapp_cloud` is enough. `--deliver whatsapp` uses the separate `whatsapp` platform.

Do not test with `reformed cron run`, which prints the result in the terminal and does not send it.

## What You Can Send

- **Recipients** need the `+` and country code, such as `+61400000000`. A number without the `+` is refused, because Meta could send the message to somebody else. Meta's business-scoped user IDs, such as `US.13491208655302741918`, also work.
- **Text** is sent as the agent writes it, so Markdown that WhatsApp does not support appears as symbols. Text longer than 4,096 bytes is split into several messages.
- **Images** linked in Markdown, such as `![Chart](https://example.com/chart.png)`, are sent as images. This works when the URL ends in an image extension such as `.png` or `.jpg`. Otherwise the Markdown is usually sent as written. A caption can have up to 1,024 characters. If the request to send an image fails, its link is sent as text. If Meta accepts the request but cannot deliver the image, no link is sent.
- **Files** on the gateway's computer cannot be sent. The recipient gets a line with the file's path instead.
- **Templates** are not supported. Meta limits what a business can send to a person who has not messaged it recently, usually to approved templates. Outside that time, a message from the agent may not arrive.
- **Delivery reports** do not reach the gateway. If Meta accepts a message and does not deliver it, no error appears in the chat or the log.

## Troubleshooting

### 'WhatsApp Cloud enabled but failed to initialize'

The gateway prints this at startup with the reason, then skips WhatsApp Cloud. Check the spelling of both required variables and that they are in the `.env` file of the profile that you started.

If no other platform starts, the gateway stops with `Gateway startup failed: platforms are enabled but no adapters registered.`

### The agent says that it cannot send messages

Check that `tools_config.enabled` in `config.yaml` contains `send_message`, then restart the gateway. The tool works only in chats that go through the gateway, not in the terminal or in scheduled jobs.

### 'No adapter registered for platform: whatsapp_cloud'

WhatsApp Cloud did not start. Check that `enabled: true` is set under `whatsapp_cloud`, then read the gateway's startup output.

### The agent says 'sent' but nothing arrives

Meta accepted the request, but the gateway cannot see what happened next. Check the number. If the person has not messaged your business number recently, ask them to message it, then send again.

### A message fails with an error

The gateway does not check the token at startup, so a wrong token shows up only when it sends a message. Most errors from Meta give the HTTP status and Meta's code, such as `Meta error 190`, which means that the token is not valid. Look up other codes in Meta's documentation.

These errors have no code:

- `Rate limited` means that Meta is limiting how much you send. Wait before you try again. The error gives the number of seconds if Meta supplied it.
- `connection failed` means that the gateway could not reach Meta. Check the network connection.

If the error says that the message may have been delivered, as it does after a timeout, check with the recipient before you send it again.
