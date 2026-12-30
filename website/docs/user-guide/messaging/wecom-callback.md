---
sidebar_position: 15
---

# WeCom Callback (Self-Built App)

Connect Hermes to WeCom (Enterprise WeChat) as a self-built enterprise application using the callback/webhook model.

:::info WeCom Bot vs WeCom Callback
Hermes supports two WeCom integration modes:
- **[WeCom](wecom.md)**: only sends messages for now. It needs no public address.
- **WeCom Callback** (this page): receives messages too. It is a self-built app that gets encrypted XML callbacks, and it shows as a first-class app in users' WeCom sidebar.
:::

## How It Works

1. You register a self-built application in the WeCom Admin Console
2. WeCom pushes encrypted XML to your HTTP callback endpoint
3. Hermes decrypts the message, queues it for the agent
4. Immediately acknowledges (silent — nothing displayed to the user)
5. The agent processes the request (typically 3–30 minutes)
6. The reply is delivered proactively via the WeCom `message/send` API

## Prerequisites

- A WeCom enterprise account with admin access
- A publicly reachable server for the callback URL (or a tunnel like ngrok)

## Setup

### 1. Create a Self-Built App in WeCom

1. Go to [WeCom Admin Console](https://work.weixin.qq.com/) → **Applications** → **Create App**
2. Note your **Corp ID** (shown at the top of the admin console)
3. In the app settings, create a **Corp Secret**
4. Note the **Agent ID** from the app's overview page
5. Under **Receive Messages**, configure the callback URL:
   - URL: `http://YOUR_PUBLIC_IP:8645/wecom/callback`
   - Token: Generate a random token (WeCom provides one)
   - EncodingAESKey: Generate a key (WeCom provides one)

### 2. Configure Hermes

Run `reformed gateway setup` and select WeCom Callback, or add this to `config.yaml`:

```yaml
platforms:
  wecom_callback:
    enabled: true
    corp_id: "your-corp-id"
    agent_id: "1000002"
    corp_secret: ${WECOM_CALLBACK_CORP_SECRET}
    token: ${WECOM_CALLBACK_TOKEN}
    encoding_aes_key: ${WECOM_CALLBACK_ENCODING_AES_KEY}
    host: "0.0.0.0"   # default
    port: 8645        # default
```

Put the 3 secrets in your `.env` file under those names. `config.yaml` reads them only through `${...}`.

### 3. Start the Gateway

```bash
reformed gateway
```

(Use `reformed gateway start` only after `reformed gateway install` has registered the systemd/launchd service.)

The callback adapter starts an HTTP server on the configured port. WeCom will verify the callback URL via a GET request, then begin sending messages via POST.

## Configuration Reference

Set these in `config.yaml` under `platforms.wecom_callback`:

| Setting | Default | Description |
|---------|---------|-------------|
| `corp_id` | — | WeCom enterprise Corp ID (required) |
| `corp_secret` | — | Corp secret for the self-built app (required) |
| `agent_id` | — | Agent ID of the self-built app (required) |
| `token` | — | Callback verification token (required) |
| `encoding_aes_key` | — | 43-character AES key for callback encryption (required) |
| `host` | `0.0.0.0` | Bind address for the HTTP callback server |
| `port` | `8645` | Port for the HTTP callback server |
| `path` | `/wecom/callback` | URL path for the callback endpoint |
| `app_name` | `default` | Name of the app |

Put the settings directly under `platforms.wecom_callback`, not under `extra`, and keep the quotation marks around the Agent ID.

## 1 App for Each Gateway

A gateway serves 1 self-built app. It does not read a list of apps. To serve a second app, run another gateway with its own [profile](/user-guide/profiles) and a different `port`.

## Access Control

Restrict which users can interact with the app in `config.yaml`, then restart the gateway:

```yaml
platforms:
  wecom_callback:
    # Allow specific users, in groups and direct messages
    allow_from:
      - zhangsan
      - lisi

    # Or let every group member use the agent
    # group_policy: open
```

Put these keys directly under `platforms.wecom_callback`, not under `extra`. With no allowed users or chats, group messages are ignored and the gateway logs a warning once. A chat ID in `group_allowed_chats` needs the Corp ID in front, as in `ww_corp_a:chat-id`.

No environment variable covers this platform alone. `GATEWAY_ALLOWED_USERS` and `GATEWAY_ALLOW_ALL_USERS` apply to every platform, including this one.

## Endpoints

The adapter exposes:

| Method | Path | Purpose |
|--------|------|---------|
| GET | `/wecom/callback` | URL verification handshake (WeCom sends this during setup) |
| POST | `/wecom/callback` | Encrypted message callback (WeCom sends user messages here) |

## Encryption

All callback payloads are encrypted with AES-CBC using the EncodingAESKey. The adapter handles:

- **Inbound**: Decrypt XML payload, verify SHA1 signature
- **Outbound**: Replies sent via proactive API (not encrypted callback response)

The crypto implementation is compatible with Tencent's official WXBizMsgCrypt SDK.

## Limitations

- **No streaming** — replies arrive as complete messages after the agent finishes
- **No typing indicators** — the callback model doesn't support typing status
- **Text only** — currently supports text messages for input; image/file/voice input not yet implemented. The agent is aware of outbound media capabilities via the WeCom platform hint (images, documents, video, voice).
- **Response latency** — agent sessions take 3–30 minutes; users see the reply when processing completes
