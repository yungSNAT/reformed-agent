---
sidebar_position: 8
title: "Open WebUI"
description: "Connect Open WebUI to Reformed Agent via the OpenAI-compatible API server"
---

# Open WebUI Integration

[Open WebUI](https://github.com/open-webui/open-webui) is a self-hosted chat interface that runs in your browser. Connect it to Reformed Agent's [API server](/user-guide/features/api-server) to chat with your agent there.

## Architecture

```mermaid
flowchart LR
    A["Open WebUI<br/>browser UI<br/>port 3000"]
    B["Reformed Agent<br/>gateway API server<br/>port 8642"]
    A -->|POST /v1/chat/completions| B
    B -->|reply| A
```

Open WebUI's server sends each message to the gateway, so you do not need any cross-origin (CORS) settings. The agent handles the message with its tools, such as the terminal, file operations, web search and memory, then returns its answer.

:::important Runtime location
Tools run on the computer that runs the gateway. If Open WebUI is on your laptop and the gateway is on a server, commands and file changes happen on the server.
:::

## Quick Setup

You need a working Reformed Agent with a model provider set up, and [Docker](https://docs.docker.com/get-docker/). To run Open WebUI without Docker, see [below](#without-docker).

### 1. Enable the API server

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

Then add this to `config.yaml`, merging it into any existing `platforms` section. `reformed config path` prints the file's location.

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

Requests from Open WebUI arrive as the user `api-client`, so that name goes in `allowed_users`. This guide uses port 8642. If you omit `port`, the gateway uses 8090.

### 2. Start the gateway

```bash
reformed gateway run
```

The output includes these lines:

```text
API server adapter enabled on 127.0.0.1:8642
Gateway is ready. Press Ctrl+C to stop.
```

Keep this terminal open. If the gateway was already running, use `reformed gateway restart` instead so that it reads the new settings.

On macOS you can run the gateway in the background instead. Press Ctrl+C, then run `reformed gateway install`. The service also starts when you log in.

### 3. Verify the API server is reachable

Run these on the computer that runs the gateway. In Windows PowerShell, type `curl.exe` instead of `curl`.

```bash
curl -H "Authorization: Bearer your-token" http://127.0.0.1:8642/health
curl -H "Authorization: Bearer your-token" http://127.0.0.1:8642/v1/models
```

The first reply contains `"status":"ok"`. The second lists `hermes-agent` and `hermes`. Every request needs the token, including `/health`.

### 4. Start Open WebUI

On Windows or macOS with Docker Desktop, run this as one line:

```bash
docker run -d -p 127.0.0.1:3000:8080 -e OPENAI_API_BASE_URL=http://host.docker.internal:8642/v1 -e OPENAI_API_KEY=your-token -e ENABLE_OLLAMA_API=false -e ENABLE_TITLE_GENERATION=false -e ENABLE_TAGS_GENERATION=false -e ENABLE_FOLLOW_UP_GENERATION=false -v open-webui:/app/backend/data --name open-webui --restart always ghcr.io/open-webui/open-webui:main
```

On Linux with Docker Engine, share the host's network:

```bash
docker run -d --network=host \
  -e HOST=127.0.0.1 \
  -e OPENAI_API_BASE_URL=http://127.0.0.1:8642/v1 \
  -e OPENAI_API_KEY=your-token \
  -e ENABLE_OLLAMA_API=false \
  -e ENABLE_TITLE_GENERATION=false \
  -e ENABLE_TAGS_GENERATION=false \
  -e ENABLE_FOLLOW_UP_GENERATION=false \
  -v open-webui:/app/backend/data \
  --name open-webui \
  --restart always \
  ghcr.io/open-webui/open-webui:main
```

Both commands keep the Open WebUI page private to this computer. `ENABLE_OLLAMA_API=false` turns off Open WebUI's Ollama connection. Omit it if you also use Ollama. The 3 `GENERATION` settings stop Open WebUI from running your agent again to write chat titles, tags and suggested questions.

Open WebUI is ready when `docker logs open-webui` shows `Uvicorn running on`.

### 5. Open the UI

1. Go to **http://localhost:3000**, or **http://localhost:8080** on Linux with host networking.
2. Create your account. The first account is the administrator.
3. Follow [the next section](#configuring-via-the-admin-ui) to add your model ID.
4. Start a new chat and select that model.

## Configuring via the Admin UI

The gateway passes the model ID that Open WebUI sends to your model provider. The listed IDs, `hermes-agent` and `hermes`, are not provider models, so add the ID of the model your agent uses. This command prints it, for example `openai:gpt-5.5`:

```bash
reformed config get model
```

If it prints `(not set)`, choose a model with `reformed model` first.

1. In Open WebUI, click your avatar, then go to **Settings > Connections** in the admin section.
2. Click **Configure** (the gear icon) on the gateway's connection. If there is none, click **+** and choose **OpenAI-Compatible (Chat Completions)**.
3. Check these values:
   - **URL**: the address for your setup in [Bind address](#bind-address), such as `http://host.docker.internal:8642/v1`
   - **API Key**: the token from step 1
   - **Model IDs**: type the ID that the command printed, then press **Enter**
4. Click **Verify Connection**, then **Save**.

Open WebUI now lists only the IDs you entered.

:::warning
Open WebUI saves its connection settings on the **first start**. After that, changing the variables in this guide that start with `OPENAI_` or `ENABLE_` has no effect on its own. Change the connection in **Settings > Connections** instead. To stop titles, tags and suggested questions, turn off **Title Generation**, **Tags Generation** and **Follow Up Generation** in **Settings > System Model**.
:::

## Bind address

`host` in `config.yaml` sets which computers and containers can reach the API. Use the narrowest address that works. It must be an IP address, not a name such as `localhost`.

| Where Open WebUI runs | `host` | URL in Open WebUI | What can reach the port |
|---|---|---|---|
| Docker Desktop on Windows or macOS | `127.0.0.1` | `http://host.docker.internal:8642/v1` | Programs on this computer and containers in Docker Desktop |
| Docker Engine on Linux, host networking | `127.0.0.1` | `http://127.0.0.1:8642/v1` | Programs on this computer and containers that use host networking |
| Docker Engine on Linux, bridge networking | Docker's bridge address, usually `172.17.0.1` | `http://host.docker.internal:8642/v1` | Programs and containers on this computer, and other devices unless a firewall blocks them |
| Same computer, without Docker | `127.0.0.1` | `http://127.0.0.1:8642/v1` | Programs on this computer |

The Docker Desktop row assumes that the gateway runs directly on Windows or macOS. This guide does not cover a gateway in WSL. For how WSL and Windows reach each other, see [WSL networking](/user-guide/windows-wsl-quickstart#networking-wsl--windows).

None of these setups needs `0.0.0.0`, which opens the port to every network the computer is on. Any address other than loopback (`127.0.0.1`) requires a token of 32 to 512 bytes. The API uses plain HTTP, so the token is not encrypted in transit.

:::warning
Anyone who has the token can use the agent's tools, including the terminal. Keep it private.
:::

## Docker Compose Setup

To keep the settings in a file, create a `docker-compose.yml`. Replace `your-token` and the model ID with your own. `OPENAI_API_CONFIGS` fills in **Model IDs**, so you can skip the admin steps on a new installation.

If you already started Open WebUI in step 4, remove that container first with `docker rm -f open-webui`. Compose creates its own volume, so accounts and chats from step 4 do not carry over.

For Docker Desktop on Windows or macOS:

```yaml
services:
  open-webui:
    image: ghcr.io/open-webui/open-webui:main
    container_name: open-webui
    ports:
      - "127.0.0.1:3000:8080"
    volumes:
      - open-webui:/app/backend/data
    environment:
      - OPENAI_API_BASE_URL=http://host.docker.internal:8642/v1
      - OPENAI_API_KEY=your-token
      - 'OPENAI_API_CONFIGS={"0": {"enable": true, "model_ids": ["openai:gpt-5.5"]}}'
      - ENABLE_OLLAMA_API=false
      - ENABLE_TITLE_GENERATION=false
      - ENABLE_TAGS_GENERATION=false
      - ENABLE_FOLLOW_UP_GENERATION=false
    restart: always

volumes:
  open-webui:
```

For Docker Engine on Linux:

```yaml
services:
  open-webui:
    image: ghcr.io/open-webui/open-webui:main
    container_name: open-webui
    network_mode: host
    volumes:
      - open-webui:/app/backend/data
    environment:
      - HOST=127.0.0.1
      - OPENAI_API_BASE_URL=http://127.0.0.1:8642/v1
      - OPENAI_API_KEY=your-token
      - 'OPENAI_API_CONFIGS={"0": {"enable": true, "model_ids": ["openai:gpt-5.5"]}}'
      - ENABLE_OLLAMA_API=false
      - ENABLE_TITLE_GENERATION=false
      - ENABLE_TAGS_GENERATION=false
      - ENABLE_FOLLOW_UP_GENERATION=false
    restart: always

volumes:
  open-webui:
```

Then start it:

```bash
docker compose up -d
```

## Linux Docker (no Docker Desktop)

On Linux, a container on Docker's bridge network cannot reach a service on the host's `127.0.0.1`. Adding `host.docker.internal` does not change that. Use host networking, as shown above, where you can.

If you need bridge networking:

1. Find the bridge address. It is the `inet` value, usually `172.17.0.1`.

   ```bash
   ip -4 addr show docker0
   ```

2. Set `host` under `platforms.api_server` to that address and restart the gateway.
3. If you already started Open WebUI in step 4, remove that container with `docker rm -f open-webui`. Your accounts and chats stay in the `open-webui` volume.
4. Start Open WebUI with a host mapping:

   ```bash
   docker run -d -p 127.0.0.1:3000:8080 \
     --add-host=host.docker.internal:host-gateway \
     -e OPENAI_API_BASE_URL=http://host.docker.internal:8642/v1 \
     -e OPENAI_API_KEY=your-token \
     -e ENABLE_OLLAMA_API=false \
     -e ENABLE_TITLE_GENERATION=false \
     -e ENABLE_TAGS_GENERATION=false \
     -e ENABLE_FOLLOW_UP_GENERATION=false \
     -v open-webui:/app/backend/data \
     --name open-webui \
     --restart always \
     ghcr.io/open-webui/open-webui:main
   ```

5. In your firewall, allow port 8642 from Docker's bridge and block it from other devices. If you use `ufw` and it blocks incoming connections by default, add this rule:

   ```bash
   sudo ufw allow in on docker0 to 172.17.0.1 port 8642 proto tcp
   ```

   Other firewalls need an equivalent rule.
6. Go to **http://localhost:3000**. If you kept the volume from step 4, change the connection's URL to `http://host.docker.internal:8642/v1` in **Settings > Connections**.

Docker must be running before the gateway starts, because Docker creates the bridge address. To test the gateway from the host, use the bridge address instead of `127.0.0.1`.

## Without Docker

You need Python 3.11 or 3.12. Install Open WebUI in its own virtual environment and keep it on loopback. On macOS and Linux:

```bash
python3.12 -m venv open-webui-env
open-webui-env/bin/python -m pip install open-webui
open-webui-env/bin/open-webui serve --host 127.0.0.1
```

In Windows PowerShell:

```powershell
py -3.12 -m venv open-webui-env
.\open-webui-env\Scripts\python.exe -m pip install open-webui
.\open-webui-env\Scripts\open-webui.exe serve --host 127.0.0.1
```

For Python 3.11, change the version in the first command. To start Open WebUI again later, run only the last command from the same folder.

Go to **http://localhost:8080**, create the administrator account and [add the connection](#configuring-via-the-admin-ui) with the URL `http://127.0.0.1:8642/v1`. Then turn off **Title Generation**, **Tags Generation** and **Follow Up Generation** in **Settings > System Model**, so that Open WebUI does not run your agent again for each of them.

## API Type: Chat Completions vs Responses

Keep **API Type** on **Chat Completions**, which is Open WebUI's default. With each message, Open WebUI sends the conversation so far.

Do not select **Responses** for this connection. The gateway has a `/v1/responses` endpoint, but its stream does not contain the typed `response.*` events that Open WebUI reads. Its output holds only the final message, without tool calls.

## How It Works

When you send a message in Open WebUI:

1. Open WebUI sends the message and the conversation so far to `/v1/chat/completions`.
2. The gateway runs your agent with its profile's configuration, memory, skills and tools.
3. The agent works on the request and may call tools on the gateway's computer.
4. When the agent has finished, the gateway returns the answer and Open WebUI displays it.

The answer arrives after the agent has finished, even with streaming on. Open WebUI does not show tool progress whilst the agent works.

- **One at a time**: the gateway answers one chat request at a time, so other requests wait, including those from other people.
- **Approvals**: Open WebUI cannot show approval prompts, so the gateway blocks terminal commands that need approval.
- **Images**: the gateway reads text only. It ignores images that you attach.

Everyone who uses the same connection shares one agent, including its memory. For separate agents, [use profiles](#multi-user-setup-with-profiles).

## Configuration Reference

### Reformed Agent (API server)

These settings go under `platforms.api_server` in `config.yaml`. Restart the gateway after you change them.

| Setting | Default | Description |
|---------|---------|-------------|
| `enabled` | `false` | Turns on the API server |
| `host` | `127.0.0.1` | IP address to listen on. See [Bind address](#bind-address) |
| `port` | `8090` | Port to listen on |
| `auth_token` | none | Token that clients send. `token` also works and takes priority |
| `allowed_users` | empty | User names for this API. Open WebUI's requests use `api-client` |

### Open WebUI

| Variable | Description |
|----------|-------------|
| `OPENAI_API_BASE_URL` | The gateway's address, ending in `/v1` |
| `OPENAI_API_KEY` | The same token as `auth_token` |
| `OPENAI_API_CONFIGS` | Settings for each connection as JSON, including `model_ids` |
| `ENABLE_OLLAMA_API` | Set to `false` to turn off the Ollama connection |
| `ENABLE_TITLE_GENERATION` | Set to `false` to stop automatic chat titles |
| `ENABLE_TAGS_GENERATION` | Set to `false` to stop automatic chat tags |
| `ENABLE_FOLLOW_UP_GENERATION` | Set to `false` to stop suggested questions |

## Troubleshooting

### No models appear in the dropdown

- **Check the URL**. It must end in `/v1`.
- **Check the gateway**. Run the 2 `curl` commands from [step 3](#3-verify-the-api-server-is-reachable).
- **Check the connection from the container**. This uses the Docker Desktop address, so change the URL to match your setup:

  ```bash
  docker exec open-webui curl -H "Authorization: Bearer your-token" http://host.docker.internal:8642/v1/models
  ```

  If this fails but step 3 works, compare `host` and the URL with the [Bind address](#bind-address) table.
- **Check the gateway's output**. `API server failed to bind` means that the port is in use or that the address does not exist on this computer.

### The reply is an error about the model

Select the model ID you added under **Model IDs**, not `hermes-agent` or `hermes`. The ID must match the output of `reformed config get model`.

### The reply is a pairing code

Add `api-client` to `allowed_users` under `platforms.api_server`, then restart the gateway.

### Response takes a long time

The agent may be calling several tools, or the gateway may still be working on an earlier request. The gateway waits up to 120 seconds for the answer, including time in the queue, then returns `Gateway response timeout`. Split long tasks into smaller requests.

The agent may keep working after the timeout. Check what it did before you send the request again, because it may repeat its actions.

### The agent says a command was blocked

The gateway refuses terminal commands that need approval, and the agent may report `BLOCKED`. No approval prompt will appear in Open WebUI. If you have checked the command and still want it, run it yourself in a terminal.

### 'Invalid API key' errors

The gateway returns `401 Unauthorized` when the token is missing or wrong. Make sure that **API Key** in Open WebUI matches `API_SERVER_KEY` in the profile's `.env`. If you changed the token, restart the gateway and update the connection in **Settings > Connections**.

### The gateway refuses to start

Read the error in the terminal. Common causes are a token shorter than 32 bytes with a network address, a token that contains spaces, an `API_SERVER_KEY` that is not set and a `host` that is not an IP address. If another platform starts, the gateway keeps running without the API server and logs the same error.

## Multi-User Setup with Profiles

To give people separate agents, use one [profile](/user-guide/profiles) each. Every profile has its own configuration, memory and skills, and runs its own API server on its own port. Their tools still run as the same operating system user, so profiles do not keep one person's files private from another.

### 1. Create profiles and configure API servers

Create a folder for each profile. On macOS and Linux:

```bash
mkdir -p ~/.reformed-agent/profiles/alice ~/.reformed-agent/profiles/bob
```

In Windows PowerShell:

```powershell
New-Item -ItemType Directory -Force "$HOME\.reformed-agent\profiles\alice", "$HOME\.reformed-agent\profiles\bob"
```

If `reformed config path` prints a `config.yaml` in a different folder, create `profiles` in that folder instead.

Then set up each profile's model provider:

```bash
reformed --profile alice setup
reformed --profile bob setup
```

Put a different token in each profile's `.env` as `API_SERVER_KEY`. Then add the API server to each profile's `config.yaml` with a different port. For `alice`:

```yaml
platforms:
  api_server:
    enabled: true
    host: 127.0.0.1
    port: 8650
    auth_token: ${API_SERVER_KEY}
    allowed_users:
      - api-client
```

Use port 8651 for `bob`.

### 2. Start each gateway

Run each command in its own terminal:

```bash
reformed --profile alice gateway run
```

```bash
reformed --profile bob gateway run
```

### 3. Add connections in Open WebUI

In **Settings > Connections**, add a connection for each profile. These URLs are for Docker Desktop.

| Connection | URL | API Key | Prefix ID | Model IDs |
|-----------|-----|---------|-----------|-----------|
| Alice | `http://host.docker.internal:8650/v1` | Alice's token | `alice` | Output of `reformed --profile alice config get model` |
| Bob | `http://host.docker.internal:8651/v1` | Bob's token | `bob` | Output of `reformed --profile bob config get model` |

Open WebUI puts the **Prefix ID** in front of each model ID, which keeps the 2 connections apart even if they use the same model. Set who can use each model in **Settings > Models** in the admin section.

### 4. Let other people open the page

The setups above keep the Open WebUI page private to this computer. To open it to other devices on a network you trust, create your administrator account first, then change the address that Open WebUI uses:

| Setup | Change | Address for other devices |
|-------|--------|---------------------------|
| Docker with `-p` or `ports` | `127.0.0.1:3000:8080` to `3000:8080` | `http://<this computer's IP address>:3000` |
| Docker with host networking | `HOST=127.0.0.1` to `HOST=0.0.0.0` | `http://<this computer's IP address>:8080` |
| Without Docker | `--host 127.0.0.1` to `--host 0.0.0.0` | `http://<this computer's IP address>:8080` |

For `docker run`, remove the container with `docker rm -f open-webui`, then run the changed command. For Compose, edit the file and run `docker compose up -d` again. If other devices still cannot connect, allow the port in this computer's firewall.

Keep the gateway's `host` as it is, because only Open WebUI needs to reach the gateway. The page uses plain HTTP, so passwords and chats are not encrypted in transit unless you put an HTTPS proxy in front of it.

Open WebUI turns off sign-up after the first account. Add an account for each person with **Add User** on the **Users** page in the admin section.
