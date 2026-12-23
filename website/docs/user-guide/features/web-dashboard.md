---
sidebar_position: 15
title: "Web Dashboard"
description: "Run reformed dashboard to check the gateway, model and enabled platforms in a browser on this machine."
---

# Web Dashboard

Run `reformed dashboard` to check the gateway, model and enabled platforms in a browser on this machine. The read-only dashboard works offline. Every page ships inside `reformed`, so there is nothing else to install.

## Quick Start

```bash
reformed dashboard
```

The dashboard listens on `http://127.0.0.1:9119` by default. `reformed serve` is an alias for the same command.

1. On Linux outside WSL, the command tries to open your browser. On other systems, or if the launcher fails or `--no-open` or `HERMES_NO_BROWSER` turns it off, open the printed sign-in link within 60 seconds. You need JavaScript for this step.
2. Keep the sign-in link private. It works once and signs the browser in as you.
3. Check that the **Status** page shows the agent version and home folder. Leave the command running whilst you use the dashboard. Press Ctrl+C to stop it.

If the browser never opens or the link expires, stop the command and run `reformed dashboard --no-open`. Open the new link.

### Options

| Flag | Default | Description |
|------|---------|-------------|
| `--port` | `9119` | Port to serve on |
| `--host` | `127.0.0.1` | Loopback address to bind: `127.0.0.1`, `::1` or `localhost`. Any other host is refused. |
| `--no-open` | off | Print the sign-in link instead of opening a browser |
| `--insecure` | off | No effect. The dashboard still refuses non-loopback addresses. |

```bash
# Custom port
reformed dashboard --port 8080

# Print the link instead of opening a browser
reformed dashboard --no-open
```

## Pages

### Status

- Agent version and home folder
- Whether the gateway is running and its process ID (PID)
- The model and enabled platforms from `config.yaml`

The page shows these values as they were when it loaded. Reload it to update them.

Environment variables can change what the gateway uses. For example, `HERMES_MODEL` replaces the model and `TELEGRAM_BOT_TOKEN` turns Telegram on. The page does not show these changes because the gateway can run with a different environment from the dashboard.

If there is no `config.yaml` yet, the page asks you to run `reformed setup`. If the file cannot be read or is larger than 1 MiB, the page shows a warning and hides the model and platforms. Run `reformed doctor` to check a file that cannot be read. If the page cannot tell whether the gateway is running, it says so. Run `reformed doctor --deep` to check the gateway's PID file.

The page follows your browser's light or dark theme. There are no plugin tabs, model controls or dashboard REST API. Use the desktop app for chat.

Pages for sessions, scheduled jobs, logs and configuration are planned.

## Signing In and Security

- The dashboard binds loopback only, so only this machine can reach it.
- The browser holds an `HttpOnly`, `SameSite=Strict` session cookie. Select **Sign out** in the header to end the session immediately. Otherwise it expires after 30 minutes without use, 8 hours after sign-in or when the dashboard stops. Time the computer is asleep counts.
- To sign in again, stop `reformed dashboard` and run it again for a new link. This also signs out any other browser.
- Every request must name loopback and the dashboard's port in its `Host` header, and every form must come from the dashboard's own address. Responses carry a strict Content-Security-Policy, stop other sites loading them and have no CORS headers.
- The dashboard omits credential settings and `.env` values from the status page.

Use a machine you trust. Cookies are scoped by host, so the browser can send the cookie to another service you visit on the same host at a different port. The dashboard does not protect against a hostile local program.

## The API Server

`reformed dashboard` leaves `config.yaml` unchanged and starts neither the gateway nor the API server. If you used the command to start the API server in an earlier version, enable it in the existing `platforms` section of `config.yaml`.

```yaml
platforms:
  api_server:
    enabled: true
```

Then start the gateway.

```bash
reformed gateway run
```

## Docker

On Linux, use host networking so the host browser can reach the loopback listener. With `--no-open`, the sign-in link appears in the container's output. Keep that output private. For a dashboard that runs as a Compose service, see [how to get a new link](https://github.com/yungSNAT/reformed-agent/blob/main/website/docs/user-guide/docker.md#docker-compose-example).
