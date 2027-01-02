---
sidebar_position: 14
title: "API Server"
description: "Connect an OpenAI-compatible client to Reformed Agent"
---

# API Server

Use Reformed Agent as the backend for an OpenAI-compatible client. Start with a local connection and configure a token before allowing other users to connect.

The gateway runs your agent for each request and returns its final answer as text. The agent can use its tools, such as the terminal, file operations, web search and memory, on the computer that runs the gateway.

## Quick Start

### 1. Enable the API server

Set up a model provider first with `reformed setup`, if you have not done so.

Create a token of 32 to 512 characters, using only letters and digits. On macOS and Linux this command makes one:

```bash
openssl rand -hex 32
```

In Windows PowerShell, use this one:

```powershell
-join (1..2 | ForEach-Object { (New-Guid).ToString('N') })
```

Add the token to your profile's `.env` file. `reformed config env-path` prints the file's location.

```bash
API_SERVER_KEY=your-token
```

Then add this to the profile's `config.yaml`, merging it into any existing `platforms` section. `reformed config path` prints the file's location.

```yaml
platforms:
  api_server:
    enabled: true
    host: 127.0.0.1
    port: 8642
    auth_token: ${API_SERVER_KEY}
    allowed_users:
      - api-client
```

A request without a `user` field arrives as the user `api-client`, so that name goes in `allowed_users`. If your client sends its own `user` value, add that value too.

### 2. Start the gateway

```bash
reformed gateway run
```

This example sets port 8642 explicitly. If you omit `port`, the gateway uses 8090.

If the gateway was already running, use `reformed gateway restart` instead so that it reads the new settings.

### 3. Connect a frontend

Send a test request with curl:

```bash
curl http://127.0.0.1:8642/v1/chat/completions \
  -H "Authorization: Bearer your-token" \
  -H "Content-Type: application/json" \
  -d '{"messages": [{"role": "user", "content": "Hello!"}]}'
```

In Windows PowerShell, use this instead:

```powershell
$reply = Invoke-RestMethod http://127.0.0.1:8642/v1/chat/completions -Method Post `
  -Headers @{ Authorization = 'Bearer your-token' } -ContentType 'application/json' `
  -Body '{"messages": [{"role": "user", "content": "Hello!"}]}'
$reply.choices[0].message.content
```

Then enter these values in your client:

- **Base URL**: `http://127.0.0.1:8642/v1`
- **API key**: the token from step 1
- **Model ID**: the output of `reformed config get model`, for example `openai:gpt-5.5`. If it prints `(not set)`, choose a model with `reformed model` first.

For Open WebUI, follow the [Open WebUI guide](/user-guide/messaging/open-webui).

## Choosing a model

The gateway passes the `model` value in a request to your model provider. If you leave `model` out, as in the curl example, the gateway uses the model in `config.yaml`. In a continued session, the last `model` you sent still applies.

`GET /v1/models` lists `hermes-agent` and `hermes`. These are not provider models, so enter your model ID by hand if your client offers only those 2.

## Endpoints

### POST /v1/chat/completions

Accepts the OpenAI Chat Completions format. Send the whole conversation in `messages` with each request.

**Request:**
```json
{
  "model": "openai:gpt-5.5",
  "messages": [
    {"role": "system", "content": "Answer in one sentence."},
    {"role": "user", "content": "Hello!"}
  ],
  "stream": false
}
```

**Response:**
```json
{
  "id": "chatcmpl-0123456789abcdef01234567",
  "object": "chat.completion",
  "created": 1766448000,
  "model": "openai:gpt-5.5",
  "choices": [{
    "index": 0,
    "message": {"role": "assistant", "content": "Hello! How can I help you today?"},
    "finish_reason": "stop"
  }],
  "usage": {"prompt_tokens": 0, "completion_tokens": 8, "total_tokens": 8}
}
```

The server reads these fields:

| Field | Description |
|-------|-------------|
| `messages` | Required. Include at least one message with the role `user`. Each message needs `role` and `content` |
| `model` | See [Choosing a model](#choosing-a-model) |
| `stream` | `true` returns the answer as Server-Sent Events. The default is `false` |
| `user` | The name checked against `allowed_users`. The default is `api-client`. The client chooses it, so it does not prove who is connecting |
| `session_id` | Continues a gateway session. See [Sessions](#sessions) |
| `provider` | The provider for a `model` value that has no `provider:` prefix |
| `personality` | The name of a [personality](/user-guide/features/personality) |

Other fields have no effect, including `temperature`, `max_tokens` and `tools`.

`content` can be a string or an array of parts. The server reads `text`, `input_text` and `output_text` parts and ignores all others, including images and files. It keeps the first 65,536 characters of each text part.

`usage` does not come from the model provider. `prompt_tokens` is always 0 and `completion_tokens` is an estimate based on the length of the answer.

**Streaming:** the stream starts after the agent has finished. It contains `chat.completion.chunk` events with the answer in small pieces, then `data: [DONE]`. It does not show tool calls or progress.

### POST /v1/responses

Accepts requests in the style of the OpenAI Responses API. The server can store each response, so a client can continue a conversation without sending it again.

**Request:**
```json
{
  "model": "openai:gpt-5.5",
  "input": "What files are in my project?",
  "store": true
}
```

**Response:**
```json
{
  "id": "resp_0123456789abcdef01234567",
  "object": "response",
  "created_at": 1766448000,
  "model": "openai:gpt-5.5",
  "previous_response_id": null,
  "output": [
    {
      "id": "msg_resp_0123456789abcdef01234567",
      "type": "message",
      "role": "assistant",
      "content": [{"type": "output_text", "text": "Your project has a README.md file and a src folder."}]
    }
  ],
  "usage": {"input_tokens": 0, "output_tokens": 12, "total_tokens": 12}
}
```

`output` holds only the final answer, without tool calls. `usage` is an estimate, as for Chat Completions.

`input` is a string or an array of messages with `role` and `content`. The server reads text parts only, as for Chat Completions. It also reads `model`, `stream`, `user`, `session_id`, `provider` and `personality` in the same way, plus these fields:

| Field | Description |
|-------|-------------|
| `store` | Whether to store the response. The default is `true` |
| `previous_response_id` | Continues from a stored response |
| `conversation` | Continues from the latest stored response with this name |

Other fields have no effect. To add instructions, put a message with the role `system` in `input`. The `instructions` field is not read.

With `"stream": true`, the server sends the complete response object as one `data:` event after the agent has finished, then `data: [DONE]`. It does not send typed `response.*` events. If your client needs those, use Chat Completions instead.

#### Multi-turn with previous_response_id

Send the `id` of the last response with your next message:

```json
{
  "input": "Now show me the README",
  "previous_response_id": "resp_0123456789abcdef01234567"
}
```

The server adds the earlier messages and answers to the prompt. It does not store tool calls or their results. If the earlier response is no longer stored, the server returns `404` with the message `Previous response not found`.

#### Named conversations

Use `conversation` instead of tracking response IDs. Send these as separate requests:

```json
{"input": "Hello", "conversation": "my-project"}
```

```json
{"input": "What is in src/?", "conversation": "my-project"}
```

Each request continues from the latest stored response in that conversation. If you also send `previous_response_id`, the server continues from that response instead.

### GET /v1/responses/\{id\}

Returns a stored response, in the same format as above.

### DELETE /v1/responses/\{id\}

Deletes a stored response. The gateway session can still remember the conversation until it resets.

```json
{"id": "resp_0123456789abcdef01234567", "object": "response.deleted", "deleted": true}
```

### GET /v1/models

Lists the 2 fixed IDs, `hermes-agent` and `hermes`, for clients that check the connection this way. See [Choosing a model](#choosing-a-model).

### GET /v1/capabilities

Returns the features of the API server and the method and path of its routes. This example shows 2 of the `endpoints`:

```json
{
  "object": "hermes.api_server.capabilities",
  "features": {
    "chat_completions": true,
    "responses": true,
    "response_store": true,
    "runs": true,
    "cron_jobs": true,
    "conversation_mapping": true,
    "session_continuity_header": "X-Hermes-Session-Id",
    "toolsets": true,
    "skills": true
  },
  "endpoints": {
    "health": {"method": "GET", "path": "/health"},
    "chat_completions": {"method": "POST", "path": "/v1/chat/completions"}
  }
}
```

The server does not read the `X-Hermes-Session-Id` header. To continue a session, send `session_id` in the request body.

### GET /health

Returns `{"status": "ok", "adapter": "api-server"}`.

### GET /health/detailed

Returns the same 2 fields plus the `features` object from `/v1/capabilities`. `GET /v1/health` returns the same reply.

## Runs API

Use a run when your client should not hold a connection open whilst the agent works. The client starts the run, then asks for its status.

### POST /v1/runs

Starts a run and returns `202 Accepted`:

```json
{
  "id": "run_0123456789abcdef01234567",
  "run_id": "run_0123456789abcdef01234567",
  "object": "hermes.run",
  "status": "started",
  "session_id": "readme-check"
}
```

`input` is required and works as for `/v1/responses`. You can also send earlier messages in `conversation_history`, plus `model`, `user`, `session_id`, `provider` and `personality`. If you omit `session_id`, the run ID is used.

### GET /v1/runs/\{run_id\}

Returns the current state of the run:

```json
{
  "id": "run_0123456789abcdef01234567",
  "run_id": "run_0123456789abcdef01234567",
  "object": "hermes.run",
  "status": "completed",
  "session_id": "readme-check",
  "user": "api-client",
  "created_at": 1766448000,
  "completed_at": 1766448012,
  "last_event": "run.completed",
  "output": "It explains how to install the project.",
  "usage": {"prompt_tokens": 9, "completion_tokens": 9, "total_tokens": 18}
}
```

`status` is `queued`, `running`, `stopping`, `completed`, `failed` or `cancelled`. The reply also includes `model`, `provider` and `personality` if you sent them. `usage` is an estimate based on the length of the text.

The gateway keeps up to 256 runs, or 4 MiB, in `api_runs.json` in the profile's folder and removes finished runs first when it needs space. A run that was active when the gateway stopped is marked `failed` after the restart.

### GET /v1/runs/\{run_id\}/events

Returns the run's status events as Server-Sent Events. The reply arrives when the run has finished, not whilst it works. It does not include tool calls or partial text.

```text
id: 1
event: run.queued
data: {"created_at":1766448000,"run_id":"run_0123456789abcdef01234567","seq":1,"status":"queued","type":"run.queued"}
```

A successful run has the events `run.queued`, `run.running` and `run.completed`. The last one includes `output` and `usage`. A run that fails or is stopped ends with `run.failed`. The stream then sends `data: [DONE]`.

To skip events that you already have, send the last `id` in the `Last-Event-ID` header.

### POST /v1/runs/\{run_id\}/stop

Stops waiting for a run. The reply contains `"status": "stopping"`, and the run then becomes `cancelled`. The agent may still finish work that it has started, and later requests wait until it does. If the run has already finished, the server returns `404`.

## Jobs API

Manage the profile's [scheduled tasks](/user-guide/features/cron) from another program. The gateway runs the jobs on their schedule. These routes use the same token as the rest of the API.

### GET /api/jobs

Returns the active jobs as `{"jobs": [...]}`. Add `?include_disabled=true` to include paused, completed and failed jobs.

### POST /api/jobs

Creates a job:

```json
{
  "name": "Morning summary",
  "schedule": "0 9 * * *",
  "prompt": "Summarise yesterday's changes in the project."
}
```

| Field | Description |
|-------|-------------|
| `name` | Required. Up to 200 characters |
| `schedule` | Required. A cron expression, with times in UTC |
| `prompt` | Required. The task for the agent. Up to 5,000 characters |
| `skills` | An array of skill names |
| `repeat` | How many scheduled runs before the job is complete. Omit it for no limit |
| `deliver` | Where to send the result. The default is `local`, which does not send it anywhere. Read `last_output` in the job |
| `enabled` | Set to `false` to create the job paused |

To send results to a chat, set `deliver` to an object with the platform and chat ID, such as `{"target": "telegram", "platform": "123456789"}`. That platform must be set up in the same gateway.

The reply is `{"job": {...}}`. The job includes its `id`, `status`, `next_run`, `last_run`, `run_count` and `last_output`.

### GET /api/jobs/\{job_id\}

Returns one job as `{"job": {...}}`.

### PATCH /api/jobs/\{job_id\}

Changes the fields you send and keeps the rest. It accepts the same fields as `POST /api/jobs`.

### DELETE /api/jobs/\{job_id\}

Deletes the job and returns `{"ok": true}`. A run that has already started can still finish.

### POST /api/jobs/\{job_id\}/pause

Pauses an active job.

### POST /api/jobs/\{job_id\}/resume

Resumes a paused job from its next scheduled time.

To run a job now, use `reformed cron run <job-id>` on the gateway's computer.

## Sessions

Each Chat Completions request starts a new gateway session unless you send `session_id`. With the same `session_id`, the gateway remembers the earlier messages, so send only the new message.

By default, a session starts again after 30 minutes without a request. To change this, set `mode` and `idle_minutes` under `session_reset` in `config.yaml`. See [Session Settings](/reference/environment-variables#session-settings). Sessions also start again when the gateway restarts.

`session_id`, `user`, `conversation` and `previous_response_id` can each be up to 128 bytes. They cannot contain `/`, `\`, `:`, `..` or control characters.

## System Prompt Handling

The agent keeps its own system prompt, tools and memory. The server puts the text of a `system` message into the prompt with the rest of the conversation, labelled `[SYSTEM]`. Use it for extra instructions, such as 'Always include type hints'.

## Authentication

Send the configured token in the `Authorization` header on every request, including health checks.

```http
Authorization: Bearer <token>
```

:::warning
The API exposes the agent's tools, including terminal commands. Keep the default loopback address for local use. For a network bind the server requires a token of 32 to 512 bytes. Do not include whitespace or control characters.
:::

The API uses plain HTTP, so the token is not encrypted in transit.

## Configuration

### Environment Variables

A value such as `${API_SERVER_KEY}` in `config.yaml` refers to the variable in the environment or the profile's `.env`. Setting the variable alone has no effect.

### config.yaml

These settings go under `platforms.api_server`. The [quick start](#1-enable-the-api-server) shows a complete configuration. Restart the gateway after you change them.

| Setting | Default | Description |
|---------|---------|-------------|
| `enabled` | `false` | Turns on the API server |
| `host` | `127.0.0.1` | IP address to listen on. A name such as `localhost` does not work. Write an IPv6 address in brackets, such as `"[::1]"` |
| `port` | `8090` | Port to listen on |
| `auth_token` | none | Token that clients send |
| `allowed_users` | empty | User names that the gateway answers. The client chooses the name it sends, so this does not prove who is connecting. The token controls access |

The server uses `platforms.api_server.token` first. If that value is blank, it uses `platforms.api_server.auth_token`. The gateway expands variables once. If the resulting token still contains `${`, the server refuses to start. Check that the variable is set and that the token itself does not contain this reserved sequence.

To choose the tools that API clients get, set `platform_toolsets.api_server` to a list of [toolsets](/reference/toolsets-reference). The default is `hermes-api-server`.

### Without an auth token

Without a token, the server accepts only a loopback bind. On every operating system it returns `403 Forbidden` in these cases.

- The request is addressed to a name other than `localhost` or a loopback IP address, such as `host.docker.internal` or the public name of a reverse proxy.
- The request comes from a web page that is not served from this computer, or from a browser extension or desktop app that sends its own origin.

On macOS and Windows, any user on the computer can connect. On Linux the server also checks which user owns each connecting socket, and returns `403 Forbidden` in these cases.

- The client runs as another user, including a monitoring service, a container health check or root when the gateway runs as a different user.
- The gateway cannot read the kernel socket table, for example with systemd's `ProcSubset=pid`.
- The gateway runs as the kernel overflow user (`nobody`, typically UID 65534).

The same checks apply to `/health`. To allow these clients, configure a token and send it in the `Authorization` header. Without a token, a process with the same user ID in the same network namespace can connect, including a sidecar container.

## Errors

Errors use this format:

```json
{"error": {"message": "Unauthorized", "type": "auth_error", "code": "401"}}
```

| Status | Meaning |
|--------|---------|
| `400` | The request is not valid. The message gives the reason. The server also refuses `Transfer-Encoding`, so send a `Content-Length` header |
| `401` | The token is missing or wrong |
| `403` | See [Without an auth token](#without-an-auth-token) |
| `404` | The route, response, run or job does not exist |
| `408` | The request took too long to arrive. The limit is 10 seconds for headers and 30 seconds for the body |
| `409` | The request was stopped, or the job has already completed |
| `413` | The body is larger than 2 MiB |
| `431` | The headers are larger than 16 KiB |
| `502`, `503` | The gateway could not handle the request. Read the message and the gateway's log |
| `504` | The agent did not answer within 120 seconds. See [Limitations](#limitations) |

If the agent or the model provider fails, the status is still `200` and the answer starts with `Sorry, I encountered an error`.

If the answer is a pairing code, or every request ends with `504`, check that the request's `user` value is in `allowed_users`.

## Security Headers

All responses include these headers:

| Header | Value |
|--------|-------|
| `X-Content-Type-Options` | `nosniff` |
| `Referrer-Policy` | `no-referrer` |
| `Content-Security-Policy` | `default-src 'none'; frame-ancestors 'none'` |
| `Permissions-Policy` | `camera=(), microphone=(), geolocation=()` |
| `Strict-Transport-Security` | `max-age=31536000; includeSubDomains` |
| `X-Frame-Options` | `DENY` |
| `X-XSS-Protection` | `0` |

## CORS

The API does not set cross-origin response headers. Configure a server-side connection for browser frontends so the token stays on the server.

## Compatible Frontends

A client works with this server if it can:

- use a custom base URL and API key
- send Chat Completions requests
- send a model ID that you enter by hand, or no model ID

[Open WebUI](/user-guide/messaging/open-webui) has its own guide. With the OpenAI Python SDK:

```python
from openai import OpenAI

client = OpenAI(
    base_url="http://127.0.0.1:8642/v1",
    api_key="your-token",
    max_retries=0,
)
reply = client.chat.completions.create(
    model="openai:gpt-5.5",  # the output of `reformed config get model`
    messages=[{"role": "user", "content": "Hello!"}],
)
print(reply.choices[0].message.content)
```

The SDK repeats failed requests by default. `max_retries=0` turns that off, so that a request that times out does not run the agent again.

## Multi-User Setup with Profiles

To give people separate agents, use one [profile](/user-guide/profiles) each. Create a folder for each profile. On macOS and Linux:

```bash
mkdir -p ~/.reformed-agent/profiles/work ~/.reformed-agent/profiles/personal
```

In Windows PowerShell:

```powershell
New-Item -ItemType Directory -Force "$HOME\.reformed-agent\profiles\work", "$HOME\.reformed-agent\profiles\personal"
```

If `reformed config path` prints a `config.yaml` in a different folder, create `profiles` in that folder instead.

Then set up each profile's model provider:

```bash
reformed --profile work setup
reformed --profile personal setup
```

Add the API server to each profile's `config.yaml` as in the [quick start](#1-enable-the-api-server). Use a separate token for each profile and a different port, such as 8643 for work and 8644 for personal use. Then run each gateway in its own terminal:

```bash
reformed --profile work gateway run
```

```bash
reformed --profile personal gateway run
```

In your frontend, add separate connections for `http://127.0.0.1:8643/v1` and `http://127.0.0.1:8644/v1`. Label each connection with the profile name, because both servers list the same model IDs.

## Limitations

- **Text only**: the server ignores images and files in requests. An answer is text too: image links and `MEDIA:` paths stay in it as the model wrote them.
- **One at a time**: the gateway answers one request at a time, so other requests and runs wait.
- **120 seconds**: the gateway waits up to 120 seconds for an answer, including time in the queue. A request then returns `504` with the message `Gateway response timeout`, and a run becomes `failed`. The agent may keep working, so check what it did before you send the request again.
- **Approvals**: API clients cannot approve commands, so the terminal tool refuses those that need approval. This is not a sandbox. Anyone who can use the API can have the agent run code and change files with the gateway's permissions.
- **Response storage**: the server keeps up to 1,024 stored responses in memory and removes the least recently used first. They are lost when the gateway restarts.
