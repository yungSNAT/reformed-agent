---
sidebar_position: 19
title: "IRC"
description: "Chat with Reformed Agent in IRC channels and private messages"
---

# IRC Setup

Reformed Agent can join IRC channels, answer people who address it there and answer private messages. It connects to 1 server.

The adapter was tested against recorded server replies, not against a public IRC network. This guide assumes that you have already run `reformed setup`.

:::warning[Decide who can use the agent]
By default, the people you allow can have the agent run commands on the gateway's computer. Keep the list of allowed users short and read Step 3 before you start the gateway.
:::

## Step 1: Choose a Server and Nickname

1. Choose the server and channel. Check that the network and the channel's owner allow bots.
2. Choose a nickname for the bot.
3. If the network has NickServ, register the nickname with an ordinary IRC client and keep the password.

## Step 2: Add the Connection Settings

Add the settings to the profile's `config.yaml`. `enabled`, `server` and `channel` are required. Merge this into any existing `platforms` section. `reformed gateway setup` does not offer IRC.

```yaml
platforms:
  irc:
    enabled: true
    server: irc.example.org
    nickname: reformed-bot
    channel: "#agents"
```

Quote the channel, because `#` starts a comment in YAML. To join several channels, separate them with commas, such as `"#agents,#ops"`. Each name must start with `#` or `&`.

If you registered the nickname, add the password to `~/.reformed-agent/.env`. If you use a named profile, edit `~/.reformed-agent/profiles/<name>/.env` instead, and add `--profile <name>` straight after `reformed` in every command in this guide.

```bash
IRC_NICKSERV_PASSWORD=your-nickserv-password
```

The connection uses TLS on port 6697 unless you change it. Do not turn TLS off on a public network, because passwords and messages would then travel without encryption.

## Step 3: Choose Who Can Use the Agent

Add 2 entries for each person: their mask and their nickname.

```yaml
platforms:
  irc:
    allowed_users:
      - "alice!*@staff.example.org"
      - "alice"
```

Both are needed because the message passes 2 checks:

1. **The IRC adapter checks the mask.** A mask has the form `nick!user@host`. `*` matches any number of characters and `?` matches 1. Case does not matter. Without a matching mask, the message is dropped.
2. **The gateway checks the nickname.** It does not see the user or host. If the nickname is missing, the message is dropped here.

The nickname on its own lets nobody in, because anyone can take a nickname that is not in use. The gateway's log warns at startup about entries `without a nick!user@host mask`. That warning is expected for the nickname entries.

To find a person's mask, use `/whois alice` in an IRC client. Use a host that only that person can have, such as the cloak that some networks give registered users. A mask such as `alice!*@*` is no safer than a nickname.

:::warning[Settings that let more people in]
- `allow_unverified_nicks: true` lets the adapter accept a nickname without a mask. Anyone who takes that nickname can then use the agent.
- `allow_all_users: true` lets everyone on the server use the agent.
:::

## Step 4: Start the Gateway

```bash
reformed gateway run
```

If you set a NickServ password, the bot waits up to about 5 seconds for NickServ to answer before it joins its channels. Otherwise it joins straight away. If IRC is the only platform and the first connection fails, the gateway does not start. If the connection drops later, the gateway tries to reconnect.

## Step 5: Talk to the Bot

- **In a channel**, start the message with the bot's nickname, such as `reformed-bot: what is the time in Perth?`. A colon, comma or space can follow the nickname. The bot ignores other messages and answers in the channel.
- **In a private message**, write as normal. The bot answers every message from an allowed user.

## Step 6: Send the Results of a Scheduled Job

Leave the gateway running. In another terminal, create a job that names a channel that the bot has joined:

```bash
reformed cron create --schedule '0 9 * * *' --prompt 'Summarise the latest technology news.' --deliver 'irc:#agents'
```

This job runs at 9 am UTC each day. To send a private message, use a nickname, such as `irc:alice`. Anyone can take a nickname that is not in use, so do not send private results this way. `--deliver irc` on its own sends to `IRC_HOME_CHANNEL`. If that is not set, it sends to the first channel in `channel`.

Do not test with `reformed cron run`, which prints the result in the terminal and does not send it.

## Settings

Put these keys directly under `irc`. An environment variable takes priority over the value in `config.yaml`.

| Key | Environment variable | Purpose |
|-----|----------------------|---------|
| `server` | `IRC_SERVER` | Server's host name. Required |
| `port` | `IRC_PORT` | The default is 6697, or 6667 if TLS is off |
| `channel` | `IRC_CHANNEL` | Channels to join, separated by commas. Required |
| `home_channel` | `IRC_HOME_CHANNEL` | Channel or nickname for a scheduled job that names none. The default is the first channel in `channel` |
| `nickname` | `IRC_NICKNAME` | The default is `hermes-bot` |
| `use_tls` | `IRC_USE_TLS` | The default is `true`. Set to `false` to turn TLS off |
| `server_password` | `IRC_SERVER_PASSWORD` | Password for the server itself, if it has one |
| `nickserv_password` | `IRC_NICKSERV_PASSWORD` | Password for the bot's registered nickname |
| `allowed_users` | `IRC_ALLOWED_USERS` | Masks of the people who can use the agent. See the note below |
| `allow_unverified_nicks` | `IRC_ALLOW_UNVERIFIED_NICKS` | Accept nicknames without a mask. The default is `false` |
| `allow_all_users` | `IRC_ALLOW_ALL_USERS` | Accept everyone. The default is `false` |
| `max_message_length` | None | Longest line to send, in bytes. The default is 450, but the adapter lowers it to fit the IRC limit, usually to about 400. Only a smaller value has an effect |

Keep `allowed_users` and `allow_all_users` in `config.yaml`. The environment variables change only the adapter's check, not the gateway's.

## Limits

- **Text only.** The bot cannot send or receive files. A file on the gateway's computer is sent as a line with its path.
- **Markdown** symbols in replies appear as written. An image is sent as its link if the URL ends in an image extension such as `.png` or `.jpg`. Otherwise its Markdown is usually sent as written.
- **Long replies** arrive slowly. Each line is a separate message, and long lines are split. The bot sends 5 lines at once, then 1 every 2 seconds to avoid the server's flood limits.
- **No edits.** IRC messages cannot be changed after they are sent. Leave `streaming` off, which is the default, or a reply can arrive as several partial messages.

The bot also posts a short message in the chat when it uses a tool. To turn these messages off, add this to `config.yaml`:

```yaml
display:
  platforms:
    irc:
      tool_progress: "off"
```

## Troubleshooting

### 'IRC enabled but failed to initialize'

The gateway prints this at startup with the reason, then skips IRC. Check the server name, the nickname and that each channel starts with `#` or `&`. A channel without quotes in `config.yaml` is read as empty.

If no other platform starts, the gateway stops with `Gateway startup failed: platforms are enabled but no adapters registered.`

### 'IRC server refused registration'

The value in brackets is the server's reason code, or `ERROR` if the server closed the connection. Check the nickname and whether the server needs a password. The server may also have banned the bot or reached its connection limit.

### The bot does not reply

Check these in order.

1. In a channel, the message starts with the bot's current nickname. If the nickname was taken, the bot adds `_` to it, or `_` and a number. It does not then send the NickServ password.
2. The person has both a mask and a nickname in `allowed_users`, and the mask matches what `/whois` shows now.
3. The bot is in the channel. Some channels admit only registered users or need an invitation.
4. You restarted the gateway after the last change.

### 'IRC channel is not joined'

The server has not confirmed that the bot joined the channel, or it refused. Check that the channel admits the bot, then restart the gateway.
