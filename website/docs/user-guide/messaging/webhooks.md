---
sidebar_position: 13
title: "Webhooks"
description: "Receive events from GitHub, GitLab, and other services to trigger Hermes agent runs"
---

# Webhooks

Receive events from external services (GitHub, GitLab, JIRA, Stripe, etc.) and trigger Hermes agent runs automatically. The webhook adapter runs an HTTP server that accepts POST requests, validates HMAC signatures, and turns payloads into agent prompts. Your service collects the replies from the same server.

## Quick Start

1. Enable the adapter with `hermes gateway setup` or in `config.yaml`
2. Define routes in `config.yaml`
3. Point your service at `http://your-server:9000/webhooks/<route-name>`

---

## Setup

There are two ways to enable the webhook adapter.

### Via setup wizard

```bash
hermes gateway setup
```

Follow the prompts to enable webhooks and set the secret, the port and the path.

### Via config.yaml

Add to `~/.reformed-agent/config.yaml`:

```yaml
platforms:
  webhook:
    enabled: true
    allowed_users: ["webhook-client"]
    secret: "your-global-secret"
    port: 9000        # default
```

The global `secret` is required. Without it, the gateway skips the webhook adapter.

`allowed_users` lists the user IDs that may start an agent run. `webhook-client` is the ID of a request that names no other.

### Settings

Set these under `platforms.webhook`:

| Setting | Description | Default |
|---------|-------------|---------|
| `secret` | Global secret. Routes without their own secret use it | _(none, required)_ |
| `signature_scheme` | How requests to `path` are signed. See [Security](#security) | `generic` |
| `host` | Address to listen on | `0.0.0.0` |
| `port` | Port to listen on | `9000` |
| `path` | Path for requests that don't use a route | `/webhook` |
| `rate_limit` | Requests a minute for each route. `0` means no limit | `30` |
| `max_body_bytes` | Largest request body | `1048576` (1 MB) |
| `routes` | Named routes | _(none)_ |

A POST to `path` itself goes to the agent as a message. Its JSON body needs `chat_id` and `text`, and may have `user_id`.

---

## Configuring Routes {#configuring-routes}

Routes define how different webhook sources are handled. Each route is a named entry under `platforms.webhook.routes` in your `config.yaml`. Restart the gateway after you change a route.

### Route properties

| Property | Description |
|----------|-------------|
| `event_types` | List of event types to accept (e.g. `["pull_request"]`). If empty, all events are accepted. The type comes from `X-GitHub-Event`, `X-GitLab-Event` or `X-Webhook-Event`, then from `event_type`, `event`, `action` or `type` in the payload. |
| `secret` | Secret for this route. The default is the global `secret`. |
| `signature_scheme` | `generic` (default), `github`, `gitlab`, `linear` or `svix`. |
| `prompt` | Template string with dot-notation payload access (e.g. `{pull_request.title}`). If omitted, the full JSON payload goes into the prompt. |
| `chat_id` | Chat ID for the agent session. The default is `chat_id` in the payload, then the route name. Templates work here. |
| `user_id` | User ID for the agent session. The default is `user_id` in the payload, then `webhook-client`. Templates work here. |
| `rate_limit` | Requests a minute for this route. The default is the global `rate_limit`. |
| `idempotency_header` | Header that holds the delivery ID, if your service uses its own. |
| `deliver_only` | If `true`, skip the agent. See [Direct Delivery Mode](#direct-delivery-mode). |
| `deliver`, `deliver_extra` | Platform name and `chat_id` for direct delivery. |

### Full example

```yaml
platforms:
  webhook:
    enabled: true
    allowed_users: ["webhook-client"]
    port: 9000
    secret: "global-fallback-secret"
    routes:
      github-pr:
        event_types: ["pull_request"]
        signature_scheme: github
        secret: "github-webhook-secret"
        prompt: |
          Review this pull request:
          Repository: {repository.full_name}
          PR #{number}: {pull_request.title}
          Author: {pull_request.user.login}
          URL: {pull_request.html_url}
          Diff URL: {pull_request.diff_url}
          Action: {action}
      deploy-notify:
        event_types: ["push"]
        signature_scheme: github
        secret: "deploy-secret"
        prompt: "New push to {repository.full_name} branch {ref}: {head_commit.message}"
```

### Prompt Templates

Prompts use dot-notation to access nested fields in the webhook payload:

- `{pull_request.title}` resolves to `payload["pull_request"]["title"]`
- `{repository.full_name}` resolves to `payload["repository"]["full_name"]`
- `{event}` is the event type and `{route}` is the route name
- Nested objects are written as JSON
- A field that isn't in the payload stays in the text as you wrote it

---

## GitHub PR Review (Step by Step) {#github-pr-review}

This walkthrough starts an agent run on every pull request.

### 1. Create the webhook in GitHub

1. Go to your repository → **Settings** → **Webhooks** → **Add webhook**
2. Set **Payload URL** to `http://your-server:9000/webhooks/github-pr`
3. Set **Content type** to `application/json`
4. Set **Secret** to match your route config (e.g. `github-webhook-secret`)
5. Under **Which events?**, select **Let me select individual events** and check **Pull requests**
6. Click **Add webhook**

### 2. Add the route config

Add the `github-pr` route to your `~/.reformed-agent/config.yaml` as shown in the example above. To have the agent comment on the pull request, say so in the `prompt` and sign in to the `gh` CLI on the gateway host with `gh auth login`.

### 3. Test it

Open a pull request on the repository. GitHub shows a `202` response under **Recent Deliveries**, and the agent run starts.

---

## GitLab Webhook Setup {#gitlab-webhook-setup}

GitLab sends the secret as a plain `X-Gitlab-Token` header (exact string match, not HMAC).

### 1. Create the webhook in GitLab

1. Go to your project → **Settings** → **Webhooks**
2. Set the **URL** to `http://your-server:9000/webhooks/gitlab-mr`
3. Enter your **Secret token**
4. Select **Merge request events** (and any other events you want)
5. Click **Add webhook**

### 2. Add the route config

GitLab names the event in `X-GitLab-Event`, for example `Merge Request Hook`.

```yaml
platforms:
  webhook:
    enabled: true
    allowed_users: ["webhook-client"]
    secret: "global-secret"
    routes:
      gitlab-mr:
        event_types: ["Merge Request Hook"]
        signature_scheme: gitlab
        secret: "your-gitlab-secret-token"
        prompt: |
          Review this merge request:
          Project: {project.path_with_namespace}
          MR !{object_attributes.iid}: {object_attributes.title}
          Author: {object_attributes.last_commit.author.name}
          URL: {object_attributes.url}
          Action: {object_attributes.action}
```

---

## Collecting replies {#delivery-options}

Hermes keeps the agent's replies in a queue. Your service collects them with `GET /webhook/outbound` (`<path>/outbound` if you changed `path`). The response is a JSON list of messages, each with `chat_id` and `text`. Collecting the messages empties the queue, and a gateway restart clears it.

Sign this request with the global `secret` and the `generic` scheme, whatever scheme your routes use. The body is empty, so sign the timestamp and a full stop. Use a fresh timestamp for each poll: 2 polls with the same timestamp and empty body share the same replay identity, so the second returns `404` even if new replies are queued. A poll with a body returns `404` too.

---

## Direct Delivery Mode {#direct-delivery-mode}

By default, every webhook POST triggers an agent run. This costs LLM tokens on every event.

If you want a plain notification, set `deliver_only: true` on the route. The rendered `prompt` goes straight into the queue that `GET /webhook/outbound` returns, without an agent run. The message also has a `platform` field with the route's `deliver` value, so your service knows where to send it. Hermes does not send it to that platform itself.

```yaml
platforms:
  webhook:
    enabled: true
    secret: "global-secret"
    routes:
      antenna-matches:
        secret: "antenna-webhook-secret"
        deliver: "telegram"
        deliver_only: true
        prompt: "🎉 New match: {match.user_name} matched with you!"
        deliver_extra:
          chat_id: "{match.telegram_chat_id}"
```

`chat_id` is required, in `deliver_extra` or on the route.

---

## Response codes

| Status | Meaning |
|--------|---------|
| `200 OK` | Direct delivery: the message is in the queue. Body: `{"status":"delivered"}` |
| `200 OK` | A POST to `path`: Hermes received the message. Body: `{"status":"ok"}` |
| `202 Accepted` | `accepted`: the payload was admitted to the inbound queue (gateway DM authorisation runs afterwards and may still deny it, so this does not guarantee a run started). `ignored`: the event type is not in `event_types`. `duplicate`: this delivery ID was already seen with a different body, or more than 600 seconds after the original request (an identical signed body resent within 600 seconds returns `404`). |
| `400 Bad Request` | Malformed request or JSON body, or a POST to `path` without `chat_id` or `text`. |
| `404 Not Found` | Unknown route name, missing or wrong signature, or a replayed identical signed request within 600 seconds. |
| `413 Payload Too Large` | Body exceeded `max_body_bytes`. |
| `429 Too Many Requests` | Route rate limit exceeded. |
| `502 Bad Gateway` | Direct delivery without a `chat_id`. |

---

## Security {#security}

### Signature validation

`signature_scheme` sets how a request must be signed:

| Scheme | Headers |
|--------|---------|
| `generic` | `X-Webhook-Timestamp` (Unix seconds) and `X-Webhook-Signature-V2`: the lower-case hex HMAC-SHA256 of the timestamp, a full stop and the body |
| `github` | `X-Hub-Signature-256` |
| `gitlab` | `X-Gitlab-Token` |
| `linear` | `Linear-Signature` |
| `svix` | `svix-id`, `svix-timestamp` and `svix-signature` |

A `generic` timestamp must be within 5 minutes of the gateway's clock.

No scheme signs the route name, so a request captured on one route is also valid on each other route with the same scheme and secret. A `generic` or `svix` request is accepted once per route. The `github`, `linear` and `gitlab` schemes sign no time, so the same request can be accepted again on any of those routes, the first included, after 600 seconds. Give each route its own `secret`, so that a request is valid on one route only.

### Secret is required

The global secret and each route's own secret must not be blank. Otherwise the adapter refuses to start. It also refuses the old value `INSECURE_NO_AUTH`.

### Rate limiting

Each route is rate-limited to **30 requests per minute** by default (fixed-window). Configure this globally:

```yaml
platforms:
  webhook:
    rate_limit: 60  # requests per minute
```

Requests exceeding the limit receive a `429 Too Many Requests` response.

### Idempotency

Delivery IDs are cached for **1 hour**. They come from the route's `idempotency_header`, `X-GitHub-Delivery`, `X-GitLab-Event-UUID`, `X-Webhook-Delivery`, `svix-id` or `Idempotency-Key`. A repeated ID does not start another agent run.

### Body size limits

Payloads exceeding **1 MB** are rejected before the body is read. Configure this:

```yaml
platforms:
  webhook:
    max_body_bytes: 2097152  # 2 MB
```

### Prompt injection risk

:::warning
Webhook payloads contain attacker-controlled data — PR titles, commit messages, issue descriptions, etc. can all contain malicious instructions. Run the gateway in a sandboxed environment (Docker, VM) when exposed to the internet. Consider using the Docker or SSH terminal backend for isolation.
:::

---

## Troubleshooting {#troubleshooting}

### Webhook not arriving

- Verify the port is exposed and accessible from the webhook source
- Check firewall rules — port `9000` (or your configured port) must be open
- Verify the URL path matches: `http://your-server:9000/webhooks/<route-name>`

### `404` for a route that exists

- Check that `signature_scheme` matches the service. The default `generic` scheme rejects GitHub and GitLab requests
- Ensure the secret in your route config exactly matches the secret configured in the webhook source

### Event being ignored

- Check that the event type is in your route's `event_types` list
- GitHub events use values like `pull_request`, `push`, `issues` (the `X-GitHub-Event` header value)
- If `event_types` is empty or not set, all events are accepted

### Agent not responding

- Run the gateway in foreground to see logs: `hermes gateway run`
- Check that `platforms.webhook.allowed_users` includes the request's user ID
- Check that the prompt template is rendering correctly
