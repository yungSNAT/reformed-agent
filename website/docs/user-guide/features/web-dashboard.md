---
sidebar_position: 15
title: "Web Dashboard"
description: "Run reformed dashboard to check the gateway, model, enabled platforms and scheduled jobs in a browser on this machine."
---

# Web Dashboard

Run `reformed dashboard` to check the gateway, model, enabled platforms and scheduled jobs in a browser on this machine. The read-only dashboard works offline. Every page ships inside `reformed`, so there is nothing else to install.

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
- The enabled platforms from `config.yaml`
- 4 settings: the model, where terminal commands run, the usual time limit for a command and the most steps for 1 message

Each setting shows its value and where it came from. The `.env` file in your home folder beats `config.yaml`, and `reformed config set` writes some settings to both. If you later edit only `config.yaml`, the old value in the `.env` file still wins. For the terminal backend, `TERMINAL_ENV` overrides `config.yaml`, whilst `TERMINAL_BACKEND` only applies when `config.yaml` leaves the backend local.

The page cannot see the environment and options that the gateway was started with. They can replace a value that the `.env` file does not set. A variable such as `TELEGRAM_BOT_TOKEN` can also turn a platform on. If the model still looks wrong, send `/status` in the chat. The gateway can also use a fallback model, if you set one and the first model's provider has no key.

The page hides the 4 settings when it cannot tell which value wins: when the `.env` file cannot be read or is over 64 KiB, or when managed settings or `cli-config.yaml` are in use. If `config.yaml` cannot be read or is larger than 1 MiB, it hides the platforms too. Run `reformed doctor` to see why.

The page shows these values as they were when it loaded. Reload it to update them.

If there is no `config.yaml` yet, the page asks you to run `reformed setup`. If the page cannot tell whether the gateway is running, it says so. Run `reformed doctor --deep` to check the gateway's PID file.

### Scheduled jobs

The page answers 2 questions: has a job stopped, and does anything stop every job?

- Jobs come in groups: Stopped, Overdue, Needs a check, Active, Paused and Finished. A line at the top says whether any job is in the first 3 groups.
- A job is overdue when it has not started more than 6 minutes after it was due. A job needs a check when it has no next run, or when it started and has not finished whilst the gateway is off.
- A recurring job stays active after a failed scheduled run and runs again at its next scheduled time. A job stops if the failed run was its last, or if Reformed Agent stopped part way through a run. The page gives the commands that put a stopped job back on schedule or run it now. The reason for the failure is not stored in the job.
- Each job shows its next or missed run, last recorded run, schedule, number of scheduled runs and where it sends its result. Schedules are in UTC. Other times are in the time zone of the computer that runs the dashboard, with the offset.
- One job file that cannot be read stops every scheduled job and every `reformed cron` command except `reformed cron inbox`. The gateway, terminal chats and editor sessions (`reformed acp`) cannot start either. The page names the file and its folder. Fix the file or move it out of that folder. The error from `reformed cron list` gives the reason.
- If 2 job files have the same job ID, only 1 of them is used. The page warns you, but it cannot tell which one.

A run can succeed when its message did not arrive. The page cannot tell, because delivery is not recorded. Only the gateway sends results to a chat platform. A run started by a terminal chat, an editor session or `reformed cron run` does not.

The page never shows a job's prompt, last result, script, working folder, owner or delivery address. `reformed cron history <id>` prints the prompt and result.

The page shows at most 100 jobs, stopped jobs first. `reformed cron list --all` prints every job. The page does not show a job file over 1 MiB, or a name or schedule over 1,000 bytes. It stops after 1,000 files, 32 MiB or 5 seconds and says so.

### Appearance

The pages follow your browser's light or dark theme. There are no plugin tabs, model controls or dashboard REST API. Use the desktop app for chat.

No other pages are planned for now. Read conversations in the app you had them in, and read the gateway's output where you started it.

## Signing In and Security

- The dashboard binds loopback only, so only this machine can reach it.
- The browser holds an `HttpOnly`, `SameSite=Strict` session cookie. Select **Sign out** in the header to end the session immediately. Otherwise it expires after 30 minutes without use, 8 hours after sign-in or when the dashboard stops. Time the computer is asleep counts.
- To sign in again, stop `reformed dashboard` and run it again for a new link. This also signs out any other browser.
- Every request must name loopback and the dashboard's port in its `Host` header, and every form must come from the dashboard's own address. Responses carry a strict Content-Security-Policy, stop other sites loading them and have no CORS headers.
- The Status page leaves out every key and token setting. From the `.env` file it shows only the 4 settings above. It masks the model in the same way as the names on the jobs page.
- The jobs page masks secrets in job names, schedules and file names. It hides the secrets that the dashboard knows. A key recognised only by its shape can keep its first 6 and last 4 characters, and some phone numbers keep up to 4 at each end.
- Restart the dashboard after you change a key. It learns the known keys when it starts.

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
