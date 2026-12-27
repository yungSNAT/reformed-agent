---
sidebar_position: 7
title: "Docker"
description: "Running Hermes Agent in Docker and using Docker as a terminal backend"
---

# Hermes Agent — Docker

There are two distinct ways Docker intersects with Hermes Agent:

1. **Running Hermes IN Docker** — the agent itself runs inside a container (this page's primary focus)
2. **Docker as a terminal backend** — the agent runs on your host but executes every command inside a single, persistent Docker sandbox container that survives across tool calls, `/new`, and subagents for the life of the Hermes process (see [Configuration → Docker Backend](./configuration.md#docker-backend))

This page covers option 1. The Ultra container stores all user data (config, API keys, sessions, skills, memories) in a single directory mounted from the host at `/data`. The image itself is stateless and can be rebuilt or upgraded without losing any configuration.

## Quick start

Build the local Rust image, then create a data directory on the host and start the container interactively to run the setup wizard:

```sh
docker build -t reformed-agent .
mkdir -p ~/.reformed-agent
docker run -it --rm \
  -v ~/.reformed-agent:/data \
  reformed-agent reformed setup
```

This drops you into the setup wizard, which will prompt you for your provider credentials and write them under `~/.reformed-agent`. You only need to do this once. It is highly recommended to set up a chat system for the gateway to work with at this point.

## Running in gateway mode

Once configured, run the container in the background as a persistent gateway (Telegram, Discord, Slack, WhatsApp, etc.):

```sh
docker run -d \
  --name reformed-agent \
  --restart unless-stopped \
  --network host \
  -v ~/.reformed-agent:/data \
  -e HERMES_UID="$(id -u)" \
  -e HERMES_GID="$(id -g)" \
  reformed-agent reformed gateway run
```

To serve the [OpenAI-compatible API](./features/api-server.md) and health checks, add this block to the mounted profile's `config.yaml` before starting the gateway. Merge it into any existing `platforms` section.

```yaml
platforms:
  api_server:
    enabled: true
    host: 127.0.0.1
    port: 8642
    auth_token: ${API_SERVER_KEY}
```

Set `API_SERVER_KEY` in the profile's `.env` or pass an existing variable with `docker run -e API_SERVER_KEY`. The reference in `config.yaml` tells the gateway to read it. An unresolved reference prevents startup. Send the token as `Authorization: Bearer <key>` on every request, including `GET /health`.

If you omit the token, the API refuses requests addressed to a host other than `localhost` or a loopback IP address, and [Linux checks who owns the connection](./features/api-server.md#without-an-auth-token). With host networking the client must run as the gateway's user. Other users, including root when the gateway runs as a different user, get `403 Forbidden`.

The example uses port 8642. The gateway defaults to port 8090 if you omit `port`. Keep the API on loopback for local use.

## Running the dashboard

The read-only [web dashboard](./features/web-dashboard.md) binds to loopback, so use the host network. To see the status of the running `reformed-agent` container above, share its PID namespace too. This lets the dashboard see processes in that container.

```sh
docker run -it --rm \
  --network host \
  --pid=container:reformed-agent \
  -v ~/.reformed-agent:/data \
  -e HERMES_UID="$(id -u)" \
  -e HERMES_GID="$(id -g)" \
  reformed-agent reformed dashboard --host 127.0.0.1 --no-open
```

With `--no-open` the dashboard prints a one-use sign-in link. Open it in a browser on the same machine within 60 seconds. If the gateway is stopped, omit `--pid=container:reformed-agent` to run the dashboard alone.

The same command works on Linux beside the gateway from the repository's `docker-compose.yml`. That gateway has its own network but the same container name. Mount the same profile directory and use the same IDs as the gateway. Do not start the dashboard inside the gateway container with `docker compose exec` or `docker exec`. Your browser cannot reach that container's loopback, and without `--user hermes` the dashboard runs as root.

The dashboard refuses any host other than `127.0.0.1`, `::1` or `localhost`, with or without `--insecure`. It does not start the gateway or turn on the API server. The repository's `docker-compose.yml` runs `reformed gateway run`, and the API server is on only when `config.yaml` turns it on. For a network bind the API requires a token of 32 to 512 bytes.

:::note
The API token does not open the dashboard to the network. To use the dashboard from another computer, run `ssh -L 9119:127.0.0.1:9119 <docker-host>` there and open the sign-in link in its browser. Use the same port at both ends. Do not put the dashboard behind a proxy that rewrites the `Host` or `Origin` header, because that removes its protection against other websites.
:::

## Running interactively (CLI chat)

To open an interactive chat session against a running data directory:

```sh
docker run -it --rm \
  -v ~/.reformed-agent:/data \
  reformed-agent
```

To chat inside a container that is already running, name the `hermes` user. `docker exec` skips the entrypoint, so without `--user` the agent runs as root:

```sh
docker exec -it --user hermes reformed-agent reformed
```

## Persistent volumes

The `/data` volume is the single source of truth for all Hermes state. It maps to your host's `~/.reformed-agent/` directory in the examples above and contains:

| Path | Contents |
|------|----------|
| `.env` | API keys and secrets |
| `config.yaml` | All Hermes configuration |
| `SOUL.md` | Agent personality/identity |
| `sessions/` | Conversation history |
| `memories/` | Persistent memory store |
| `skills/` | Installed skills |
| `cron/` | Scheduled job definitions |
| `hooks/` | Event hooks |
| `logs/` | Runtime logs |

:::warning
Never run two Hermes **gateway** containers against the same data directory simultaneously — session files and memory stores are not designed for concurrent write access.
:::

## Multi-profile support

Use [one profile](../reference/profile-commands.md) per container. Mount a separate home at `/data` for each one. Never start 2 gateways against the same directory.

For the following port mappings, use the API block above in each profile with `host: 0.0.0.0` and port 8642 inside the container. Give each profile a different token of 32 to 512 bytes in its own `.env`. Both published ports bind to loopback on the host.

```sh
# Work profile
docker run -d \
  --name reformed-agent-work \
  --restart unless-stopped \
  -p 127.0.0.1:8642:8642 \
  -v ~/.reformed-agent-work:/data \
  -e HERMES_UID="$(id -u)" \
  -e HERMES_GID="$(id -g)" \
  reformed-agent reformed gateway run

# Personal profile
docker run -d \
  --name reformed-agent-personal \
  --restart unless-stopped \
  -p 127.0.0.1:8643:8642 \
  -v ~/.reformed-agent-personal:/data \
  -e HERMES_UID="$(id -u)" \
  -e HERMES_GID="$(id -g)" \
  reformed-agent reformed gateway run
```

Each container has its own network namespace. The work API is available on host loopback port 8642 and the personal API on port 8643.

The equivalent Compose configuration keeps the data directories and ports separate.

```yaml
services:
  hermes-work:
    image: reformed-agent
    container_name: reformed-agent-work
    restart: unless-stopped
    ports:
      - "127.0.0.1:8642:8642"
    volumes:
      - ~/.reformed-agent-work:/data
    environment:
      - HERMES_UID=${HERMES_UID:-10000}
      - HERMES_GID=${HERMES_GID:-10000}
    command: ["reformed", "gateway", "run"]

  hermes-personal:
    image: reformed-agent
    container_name: reformed-agent-personal
    restart: unless-stopped
    ports:
      - "127.0.0.1:8643:8642"
    volumes:
      - ~/.reformed-agent-personal:/data
    environment:
      - HERMES_UID=${HERMES_UID:-10000}
      - HERMES_GID=${HERMES_GID:-10000}
    command: ["reformed", "gateway", "run"]
```

## Environment variable forwarding

API keys are read from `/data/.env` inside the container. You can also pass environment variables directly:

```sh
docker run -it --rm \
  -v ~/.reformed-agent:/data \
  -e ANTHROPIC_API_KEY="sk-ant-..." \
  -e OPENAI_API_KEY="sk-..." \
  reformed-agent
```

Direct `-e` flags override values from `.env`. This is useful for CI/CD or secrets-manager integrations where you don't want keys on disk.

## Docker Compose example

The repository's `docker-compose.yml` runs the gateway alone, on its own network. The host's `localhost` does not reach the gateway's ports until you publish them. For the API server, set `host: 0.0.0.0` and a token of 32 to 512 bytes in `config.yaml`, then create `docker-compose.override.yml` next to the Compose file:

```yaml
services:
  gateway:
    ports:
      - "127.0.0.1:8642:8642"
```

To run the dashboard as well on Linux, use this example instead. Only the dashboard uses the host network, because it listens on loopback only. The dashboard shares the gateway's data volume and PID namespace so it can check the recorded gateway PID.

```yaml
x-hardening: &hardening
  cap_drop:
    - ALL
  cap_add:
    - CHOWN
    - DAC_OVERRIDE
    - FOWNER
    - KILL
    - SETGID
    - SETUID
  security_opt:
    - no-new-privileges:true

services:
  gateway:
    <<: *hardening
    build: .
    image: reformed-agent
    container_name: reformed-agent
    restart: unless-stopped
    volumes: &profile-volume
      - type: bind
        source: "${HERMES_HOME:-${REFORMED_AGENT_HOME:-${HERMES_AGENT_ULTRA_HOME:-~/.reformed-agent}}}"
        target: /data
        bind:
          create_host_path: false
    environment:
      - HERMES_UID=${HERMES_UID:-10000}
      - HERMES_GID=${HERMES_GID:-10000}
    command: ["reformed", "gateway", "run"]

  dashboard:
    <<: *hardening
    image: reformed-agent
    container_name: reformed-agent-dashboard
    restart: unless-stopped
    network_mode: host
    pid: "service:gateway"
    depends_on:
      - gateway
    volumes: *profile-volume
    environment:
      - HERMES_UID=${HERMES_UID:-10000}
      - HERMES_GID=${HERMES_GID:-10000}
    command: ["reformed", "dashboard", "--host", "127.0.0.1", "--no-open"]
```

Set `HERMES_HOME` to the existing host profile directory. Start with `HERMES_UID=$(id -u) HERMES_GID=$(id -g) docker compose up -d` and view logs with `docker compose logs -f`.

The dashboard prints one sign-in link when its container starts, and the link works for 60 seconds. To sign in, or to sign in again after the session ends, restart the dashboard and read its new link:

```sh
docker compose restart dashboard
docker compose logs --tail 5 dashboard
```

Open the last link shown. Restarting the dashboard signs out every browser and leaves the gateway running.

## Resource limits

The Hermes container needs moderate resources. Recommended minimums:

| Resource | Minimum | Recommended |
|----------|---------|-------------|
| Memory | 1 GB | 2–4 GB |
| CPU | 1 core | 2 cores |
| Disk (data volume) | 500 MB | 2+ GB (grows with sessions/skills) |

Browser automation (Playwright/Chromium) is the most memory-hungry feature. If you don't need browser tools, 1 GB is sufficient. With browser tools active, allocate at least 2 GB.

Set limits in Docker:

```sh
docker run -d \
  --name reformed-agent \
  --restart unless-stopped \
  --memory=4g --cpus=2 \
  --network host \
  -v ~/.reformed-agent:/data \
  reformed-agent reformed gateway run
```

## What the Dockerfile does

The Reformed Agent image uses a Rust multi-stage build and a slim Debian runtime. It includes:

- The compiled Rust `reformed` binary under `/usr/local/bin`.
- `tini` as PID 1 for signal handling and child reaping.
- `gosu` for dropping root to the configured runtime UID/GID.
- `ca-certificates` for HTTPS provider/API calls.
- MIT license metadata plus `LICENSE` and `NOTICE` under `/usr/share/doc/reformed-agent`.

The entrypoint (`/usr/local/bin/hermes-entrypoint`, built from `crates/hermes-entrypoint`) keeps runtime state separated from the immutable Rust image:
- Resolves `HERMES_HOME` to `/data` by default.
- Creates the data directory if it is missing, without write access for other users. It does not change the umask, so files that the agent creates later follow the container's umask.
- Remaps the `hermes` user/group to `HERMES_UID` / `HERMES_GID` when the container starts as root. A value that is not a whole number between `1` and `4294967294` stops the container with an error instead of being passed on.
- Recursively repairs ownership only for the mounted data directory when needed.
- Drops privileges with `gosu` before running the requested command.
- Stops with an error instead of running the command as root. This happens if it cannot read its own user ID, cannot give the `hermes` account the requested IDs or cannot find `gosu`.
- Refuses to start as a non-root user in the root group. With `docker run --user`, give both IDs, such as `--user 1000:1000`. It also refuses if root is one of the user's supplementary groups, as with `--group-add 0`.

:::warning
Do not override the image entrypoint unless you keep `/usr/local/bin/hermes-entrypoint` in the command chain. The entrypoint drops root privileges to the `hermes` user before gateway state files are created. Starting `reformed gateway run` as root can leave root-owned files in `/data` and break later dashboard or gateway starts.
:::

## Upgrading

Identify the gateway you are upgrading and check which host directory it mounts at `/data`.

```sh
docker ps -a --format 'table {{.Names}}\t{{.Image}}\t{{.Status}}'
```

Use the original Compose project or saved `docker run` configuration for this upgrade. If it names the CLI explicitly, set the first command argument to `reformed` in the replacement configuration. Keep the host path mounted at `/data`, the UID and GID, ports, networks, environment files, secrets and enabled services. Build or pull the replacement image before stopping the gateway. Retain the previous image ID and deployment configuration for rollback.

For Compose, set `HERMES_HOME` to the existing absolute bind path and recreate the same service in the same project with `docker compose up -d --build`. For a standalone container, choose an unused replacement name and prepare the original launch command with that name and the new image. Stop the original container, then run the prepared command. Keep the stopped original until verification succeeds.

Wait for the deployment's normal readiness check. For an enabled API server, use its configured address and confirm that `GET /health` returns `{"status":"ok"}`. For a messaging-only deployment, confirm a reply through its configured adapter. If the replacement fails to start or become ready, stop it. Restart the retained standalone container with `docker start`, or restore the previous image and configuration in the same Compose project and run `docker compose up -d` again.

### Compose no longer uses the host network

Earlier versions of the repository's `docker-compose.yml` used `network_mode: host`. The gateway now has its own network, where `127.0.0.1` and `localhost` mean the container. These stop working until you change them:

| What stops | What to do |
|------------|------------|
| Model servers, MCP servers and other services on the host that the profile reaches at `127.0.0.1` or `localhost`, such as `http://127.0.0.1:11434/v1` | Use `host.docker.internal`. See [A server on the host with Compose](#a-server-on-the-host-with-compose). |
| The API server and webhook ports, when opened from the host | Listen on `0.0.0.0` in the container and publish the port. The API server also needs a token. See [Docker Compose example](#docker-compose-example). |
| A dashboard started inside the gateway container | Run it in its own container. See [Running the dashboard](#running-the-dashboard). |

The `docker run` commands in this guide that use `--network host` still work as before.

### `HERMES_UID=0` is refused

The container no longer accepts `0` for `HERMES_UID` or `HERMES_GID`. If you run Docker as root on the host, `$(id -u)` is `0`, so give the IDs of an ordinary account or leave both unset.

With rootless Docker or Podman, `0` in the container was your own account on the host. Use one of these instead:

- **Rootless Podman**: keep your own IDs in the container and start as that user. The profile's files stay yours. Use this in place of the Compose service, and add your other options:

  ```sh
  podman run -d \
    --name reformed-agent \
    --userns=keep-id \
    --user "$(id -u):$(id -g)" \
    -v ~/.reformed-agent:/data \
    reformed-agent reformed gateway run
  ```

- **Rootless Docker**: leave `HERMES_UID` and `HERMES_GID` unset. The entrypoint gives the profile to user 10000 in the container. On the host that is one of your [subordinate IDs](https://docs.docker.com/engine/security/rootless/uid-gid-mapping/), so your account may not be able to read or change the files directly. Use `docker exec -it --user hermes reformed-agent sh` to work on them.

  To take the files back, stop the gateway and run this command. Use it with rootless Docker only. With Docker that runs as root, it gives the files to root.

  ```sh
  docker run --rm --entrypoint chown \
    -v ~/.reformed-agent:/data \
    reformed-agent -R 0:0 /data
  ```

## Skills and credential files

When using Docker as the execution environment (not the methods above, but when the agent runs commands inside a Docker sandbox — see [Configuration → Docker Backend](./configuration.md#docker-backend)), Hermes reuses a single long-lived container for all tool calls and automatically bind-mounts the skills directory (`~/.hermes/skills/`) and any credential files declared by skills into that container as read-only volumes. Skill scripts, templates, and references are available inside the sandbox without manual configuration, and because the container persists for the life of the Hermes process, any dependencies you install or files you write stay around for the next tool call.

The same syncing happens for SSH and Modal backends — skills and credential files are uploaded via rsync or the Modal mount API before each command.

## Connecting to local inference servers (vLLM, Ollama, etc.)

When running Hermes in Docker and your inference server (vLLM, Ollama, text-generation-inference, etc.) is also running on the host or in another container, networking requires extra attention.

### Docker Compose (recommended)

Put both services on the same Docker network. This is the most reliable approach:

```yaml
services:
  vllm:
    image: vllm/vllm-openai:latest
    container_name: vllm
    command: >
      --model Qwen/Qwen2.5-7B-Instruct
      --served-model-name my-model
      --host 0.0.0.0
      --port 8000
    ports:
      - "8000:8000"
    networks:
      - hermes-net
    deploy:
      resources:
        reservations:
          devices:
            - capabilities: [gpu]

  hermes:
    image: reformed-agent
    container_name: reformed-agent
    restart: unless-stopped
    volumes:
      - ~/.reformed-agent:/data
    networks:
      - hermes-net
    command: ["reformed", "gateway", "run"]

networks:
  hermes-net:
    driver: bridge
```

Then in your `~/.reformed-agent/config.yaml`, use the **container name** as the hostname:

```yaml
model:
  provider: custom
  model: my-model
  base_url: http://vllm:8000/v1
  api_key: "none"
```

:::tip Key points
- Use the **container name** (`vllm`) as the hostname — not `localhost` or `127.0.0.1`, which refer to the Hermes container itself.
- The `model` value must match the `--served-model-name` you passed to vLLM.
- Set `api_key` to any non-empty string (vLLM requires the header but doesn't validate it by default).
- Do **not** include a trailing slash in `base_url`.
:::

### A server on the host with Compose

The gateway in the repository's `docker-compose.yml` has its own network, so `127.0.0.1` in `config.yaml` means the container. Use the name `host.docker.internal` for the host. These steps are for Docker Desktop and for Docker Engine that runs as root on Linux.

1. Docker Desktop provides the name. With Docker Engine on Linux, add it in `docker-compose.override.yml` next to the Compose file. The entry also works on Docker Desktop.

   ```yaml
   services:
     gateway:
       extra_hosts:
         - "host.docker.internal:host-gateway"
   ```

2. With Docker Engine on Linux, make the server listen on Docker's bridge address. `host.docker.internal` leads there, so a server that listens only on `127.0.0.1` refuses the connection. `ip -4 addr show docker0` prints the address, usually `172.17.0.1`. For Ollama set `OLLAMA_HOST=172.17.0.1:11434`. For vLLM use `--host 172.17.0.1`. Start Docker before the server, and use the same address for other programs on the host. In the host's firewall, allow the port from Docker's networks and block it from other devices.

   On Docker Desktop the server can stay on `127.0.0.1`.

3. Change the address in `config.yaml`:

   ```yaml
   model:
     provider: custom
     model: my-model
     base_url: http://host.docker.internal:8000/v1
     api_key: "none"
   ```

4. Recreate the gateway:

   ```sh
   HERMES_UID=$(id -u) HERMES_GID=$(id -g) docker compose up -d --force-recreate gateway
   ```

### Standalone Docker run (no Compose)

If your inference server runs directly on the host (not in Docker), use `host.docker.internal` on macOS/Windows, or `--network host` on Linux:

**macOS / Windows:**

```sh
docker run -d \
  --name reformed-agent \
  -v ~/.reformed-agent:/data \
  reformed-agent reformed gateway run
```

```yaml
# config.yaml
model:
  provider: custom
  model: my-model
  base_url: http://host.docker.internal:8000/v1
  api_key: "none"
```

**Linux (host networking):**

```sh
docker run -d \
  --name reformed-agent \
  --network host \
  -v ~/.reformed-agent:/data \
  reformed-agent reformed gateway run
```

```yaml
# config.yaml
model:
  provider: custom
  model: my-model
  base_url: http://127.0.0.1:8000/v1
  api_key: "none"
```

:::warning With `--network host`, the `-p` flag is ignored — all container ports are directly exposed on the host.
:::

### Verifying connectivity

Run this from the host if the inference server publishes port 8000 on host loopback:

```sh
curl --fail http://127.0.0.1:8000/v1/models
```

You should see a JSON response listing your served model. If this fails, check:

1. Both containers are on the same Docker network (`docker network inspect hermes-net`)
2. The inference server is listening on `0.0.0.0`, not `127.0.0.1`
3. The port number matches

### Ollama

Ollama works the same way. If Ollama runs on the host, use `host.docker.internal:11434` (macOS/Windows) or `127.0.0.1:11434` (Linux with `--network host`). For the repository's Compose file, see [A server on the host with Compose](#a-server-on-the-host-with-compose). If Ollama runs in its own container on the same Docker network:

```yaml
model:
  provider: custom
  model: llama3
  base_url: http://ollama:11434/v1
  api_key: "none"
```

## Troubleshooting

### Container exits immediately

Check logs: `docker logs reformed-agent`. Common causes:
- Missing or invalid `.env` file — run interactively first to complete setup
- Port conflicts if running with exposed ports

### "Permission denied" errors

The container's entrypoint drops privileges to the non-root `hermes` user (UID 10000 by default) via `gosu`. If your host data directory is owned by your user, set `HERMES_UID`/`HERMES_GID` to match instead of recursively changing permissions:

```sh
HERMES_UID="$(id -u)" HERMES_GID="$(id -g)" docker compose up -d
```

### Browser tools not working

If you add browser tooling to a custom image, Chromium/Playwright typically needs shared memory. Add `--shm-size=1g` to that custom Docker run command:

```sh
docker run -d \
  --name reformed-agent \
  --shm-size=1g \
  -v ~/.reformed-agent:/data \
  reformed-agent reformed gateway run
```

### Gateway not reconnecting after network issues

The `--restart unless-stopped` flag handles most transient failures. If the gateway is stuck, restart the container:

```sh
docker restart reformed-agent
```

### Checking container health

```sh
docker logs --tail 50 reformed-agent       # Recent logs
docker run -it --rm reformed-agent reformed --version # Verify version
docker stats reformed-agent                # Resource usage
```
