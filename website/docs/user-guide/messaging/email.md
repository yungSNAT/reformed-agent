---
sidebar_position: 7
title: "Email"
description: "Send scheduled job results from Reformed Agent by email"
---

# Email Setup

Reformed Agent sends email through your provider's SMTP server.

:::warning Sending only
The gateway does not receive email messages. You cannot chat with the agent, run a command or approve an action from email. To chat, use a platform that can receive messages, such as [Telegram](telegram.md).
:::

## What it can send

- The results of scheduled jobs that deliver to `email`.
- Messages that the agent sends with its `send_message` tool, which is off by default. [Turn it on](whatsapp-cloud.md#step-3-let-the-agent-send-messages), then ask from a platform that can receive messages.
- Files from your computer, as attachments.
- For an image with a web address, the address as text.

A text message has the subject `Hermes Agent`. A file has its caption as the subject, or `Hermes Agent - Attachment` without one. No setting changes this. The text goes out as the agent wrote it, so Markdown symbols can appear.

## Set up the gateway

You need an email account for the agent. A separate account is safer than your own. Note:

- the address and the password. If the account uses 2-step verification, most providers need an app password. Google explains its own in [App Passwords](https://myaccount.google.com/apppasswords)
- the SMTP host, such as `smtp.gmail.com`, and its port, which is 587 unless you change it
- the IMAP host, such as `imap.gmail.com`. The adapter does not start without it, although the gateway reads no email

For Microsoft 365, the SMTP host is `smtp.office365.com` and the IMAP host is `outlook.office365.com`. Check that your account or organisation still allows a password for SMTP.

Run the gateway wizard, select Email and enter the values:

```bash
reformed gateway setup
```

The wizard saves the settings in `config.yaml` in the agent's home folder, which is `~/.reformed-agent` by default. You can also write them yourself:

```yaml
platforms:
  email:
    enabled: true
    username: "agent@example.com"
    password: ${EMAIL_PASSWORD}
    imap_host: "imap.example.com"
    smtp_host: "smtp.example.com"
    smtp_port: 587
```

Put the settings directly under `platforms.email`, not under `extra`. Put `EMAIL_PASSWORD` in the `.env` file in the same folder. The gateway reads it only because the `password` line names it. If the password is in `config.yaml` itself, as it is after the wizard, keep that file private.

If you use a named profile, its files are in `~/.reformed-agent/profiles/<name>/`. Add `--profile <name>` straight after `reformed` in every command.

Then start the gateway and leave it running. It runs the scheduled jobs and sends their results:

```bash
reformed gateway run
```

## Choose who gets scheduled results

In another terminal, create a job that names the address:

```bash
reformed cron create --schedule '0 9 * * *' --prompt 'Summarise the latest technology news.' --deliver email:you@example.com
```

This job runs at 9 am UTC each day. To use plain `email` as the target, set the address in the environment variable `EMAIL_HOME_CHANNEL` and restart the gateway.

Do not test with `reformed cron run`, which prints the result in the terminal and does not send it.

The gateway reads the address, the password and the 2 hosts from `config.yaml` only.

## Encryption

- SMTP on port 465 uses TLS from the start. On any other port, the server must offer STARTTLS, or the email is not sent.
- This computer must trust the mail server's certificate, and the certificate must match `smtp_host`.
- A server on this computer, such as a mail bridge at `127.0.0.1`, is used without encryption unless the port is 465.

## Troubleshooting

| Problem | What to do |
|---------|------------|
| `Email is enabled but imap/smtp/username/password is incomplete` | Set all 4 values under `platforms.email`, or run `reformed gateway setup`. |
| Your provider refuses the password | Use an app password, not the one you sign in with. |
| The connection fails | Check `smtp_host` and `smtp_port`. |
| The email does not arrive | Look in the spam folder, then check the address in the delivery target. |
| `Gateway startup failed: platforms are enabled but no adapters registered` | No platform could start. Correct the settings named in the message above this one. |
