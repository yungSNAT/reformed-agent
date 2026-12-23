---
sidebar_position: 5
title: "WhatsApp"
description: "Send WhatsApp messages from Reformed Agent through the WhatsApp Cloud API"
---

# WhatsApp Setup

Reformed Agent sends WhatsApp messages through Meta's **WhatsApp Cloud API**. You need a Meta developer account with a WhatsApp Business phone number.

:::warning Sending only
The gateway does not receive WhatsApp messages. You cannot chat with the agent, run a command or approve an action from WhatsApp.
:::

## What it can send

- Messages that the agent sends with its `send_message` tool.
- The results of scheduled jobs that deliver to `whatsapp`.
- Images, videos, audio and documents. Files on your computer are uploaded to the Cloud API first. An image with a web address is sent as a link, which Meta downloads.

Meta's own rules decide which people a business number can message and when.

## Set up the gateway

You need these values from the [Meta developer dashboard](https://developers.facebook.com/apps/):

- an access token for the WhatsApp Cloud API
- the phone number ID, which is not the phone number itself

Run the gateway wizard, select WhatsApp and enter both values:

```bash
reformed gateway setup
```

The wizard also asks for a verify token and a home channel. You can leave both empty.

The wizard saves the settings in `config.yaml` in the agent's home folder, which is `~/.reformed-agent` by default. You can also write them yourself:

```yaml
platforms:
  whatsapp:
    enabled: true
    token: "your access token"
    phone_number_id: "your phone number ID"
```

Keep this file private, because it holds your access token.

Then start the gateway:

```bash
reformed gateway start
```

## Choose who gets scheduled results

Give a scheduled job the delivery target `whatsapp:15551234567`, with the country code first. To use plain `whatsapp` as the target, set the number in the environment variable `WHATSAPP_HOME_CHANNEL`.

## Message format

The gateway changes Markdown to WhatsApp's own format:

| Markdown | WhatsApp |
|----------|----------|
| `**bold**` or `__bold__` | `*bold*` |
| `~~strikethrough~~` | `~strikethrough~` |
| `# Heading` | `*Heading*` |
| `[link text](url)` | `link text (url)` |

Inline code and code blocks do not change.

A message longer than 4,096 characters is sent in parts. WhatsApp messages are not edited after they are sent.

To put a line above each text message, set `reply_prefix`:

```yaml
platforms:
  whatsapp:
    reply_prefix: "*My agent*"
```

## The `reformed whatsapp` command

| Command | What it does |
|---------|--------------|
| `reformed whatsapp setup` | Asks for the Cloud API values, tries them and saves them. It saves them even if the check fails. |
| `reformed whatsapp status` | Shows the saved settings and the HTTP code that Meta returns. 401 or 403 usually means that Meta did not accept the token. This is the default. |
| `reformed whatsapp qr` | Shows a QR code from a WhatsApp Web bridge that you run yourself. |

`reformed whatsapp setup` and `reformed whatsapp status` use the setting `access_token`. The gateway reads `token` instead, so use `reformed gateway setup` for the gateway.

### QR codes

Reformed Agent does not include a WhatsApp Web bridge, and the gateway does not use one. You do not need `reformed whatsapp qr` to send messages.

If you run your own bridge, the command asks it for `/qr` and draws the reply in the terminal. It looks at `http://localhost:3000` unless you set another address:

```yaml
platforms:
  whatsapp:
    bridge_url: "http://localhost:4000"
```

## Troubleshooting

| Problem | What to do |
|---------|------------|
| `WhatsApp is enabled but token is missing` | Set `platforms.whatsapp.token`, or run `reformed gateway setup`. |
| `phone_number_id not configured` | Set `platforms.whatsapp.phone_number_id`. |
| `WhatsApp API error` | Read the rest of the message, which is the reply from Meta. The token may have expired. |
| `Could not connect to bridge` | Start your own bridge, or set `platforms.whatsapp.bridge_url`. Sending messages does not need a bridge. |
