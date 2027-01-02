---
sidebar_position: 7
title: "Sessions"
description: "Session persistence, resume, search, management, and per-platform session tracking"
---

# Sessions

Hermes Agent automatically saves every conversation as a session. Sessions enable conversation resume, cross-session search, and full conversation history management.

## How Sessions Work

Every conversation — whether from the CLI, Telegram, DingTalk, Weixin or any other platform that can receive messages — is stored as a session with full message history. Sessions are tracked in two complementary systems:

1. **SQLite database** (`~/.reformed-agent/sessions.db`) — structured session metadata with FTS5 full-text search
2. **JSON session files** (`~/.reformed-agent/sessions/`) — a snapshot of each CLI session, used by `hermes resume` and `hermes sessions`

The SQLite database stores:
- Session ID and source platform
- **Session title** (human-readable name)
- Model name and configuration
- System prompt snapshot
- Full message history (role, content, tool calls, tool results)
- Token counts (input/output)
- Timestamps (created_at, updated_at, ended_at)
- Parent session ID (for compression-triggered session splitting)

### Session Sources

Each session is tagged with its source platform:

| Source | Description |
|--------|-------------|
| `cli` | Interactive CLI (`hermes`) |
| `telegram` | Telegram messenger |
| `discord` | Discord server/DM |
| `slack` | Slack workspace |
| `whatsapp` | WhatsApp messenger |
| `signal` | Signal messenger |
| `matrix` | Matrix rooms and DMs |
| `mattermost` | Mattermost channels |
| `email` | Email (IMAP/SMTP) |
| `sms` | SMS via Twilio |
| `dingtalk` | DingTalk messenger |
| `feishu` | Feishu/Lark messenger |
| `wecom` | WeCom (WeChat Work) |
| `weixin` | Weixin (personal WeChat) |
| `bluebubbles` | Apple iMessage via BlueBubbles macOS server |
| `qqbot` | QQ Bot (Tencent QQ) via Official API v2 |
| `homeassistant` | Home Assistant conversation |
| `webhook` | Incoming webhooks |
| `api_server` | API server requests |

## CLI Session Resume

Resume previous conversations from the CLI using `hermes resume`:

### Continue Last Session

```bash
# Resume the most recent session
hermes resume

# The same, spelled out
hermes resume latest
```

This finds the most recently saved session and loads its full conversation history. It skips single queries, such as `hermes chat -q`. It opens a renamed session or a named copy only when no session is saved under its own ID, so resume those by name.

### Resume by Name

If you've saved a session under a name (see [Session Naming](#session-naming) below), you can resume it by name:

```bash
# Resume a named session
hermes resume my-project
```

The copy gets a new session ID, so neither the original session nor the named copy is overwritten. Later turns are saved under the new ID and not under the name. To go on from them, use `hermes resume latest` or the new ID. A session that you renamed with `hermes sessions rename` works the same way.

### Resume Specific Session

```bash
# Resume a specific session by ID
hermes resume 3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3

# Or by the start of its ID
hermes resume 3f2a9c1e
```

The header and the status bar show the first 8 characters of the current session's ID, or its name if the ID is a name, such as `march-bas`. Full IDs can be found with `hermes sessions list`, which shows a renamed session by its new name instead.

### Conversation Recap on Resume

When you resume a session, the chat shows its full conversation history, followed by a line that names the session, its file and its message count:

```
Resumed session `3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3` from /home/you/.reformed-agent/sessions/3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3.json (28 messages).
```

:::tip
CLI session IDs are UUIDs (e.g. `3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3`). You can resume by ID (full or the start of it) or by name.
:::

## Session Naming

Give sessions human-readable names so you can find and resume them easily.

### Naming a CLI Session

Use the `/save` slash command inside a CLI chat to save a copy of the session under a name:

```
/save my-research
```

Use a name without spaces, as only the first word is read. If the name is in use, nothing is saved. Add `--force` to replace it.

You can also rename existing sessions from the command line:

```bash
hermes sessions rename --id 3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3 --name auth-refactor
```

`/title My Research` gives the current session a title of up to 100 characters without changing its name. The desktop app and the TUI show it. `/title` alone prints it. In the desktop app, open the chat and choose **Rename**. The session needs at least 1 saved message.

### /title in Messaging Platforms

The `/title` command works in all gateway platforms that can receive messages (Telegram, DingTalk, Weixin, etc.):

- `/title My Research` — set the session title
- `/title` — show the current title

## Session Management Commands

Hermes provides a full set of session management commands via `hermes sessions`:

### List Sessions

```bash
# List all saved sessions
hermes sessions list

# List them with the most recent first
hermes sessions browse
```

`hermes sessions list` shows the name, size and message count of each session:

```
Saved sessions (3 total; 2 canonical; 1 artifacts):
  • 3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3 (48213 bytes, 64 msgs, session)
  • b81d04f7-52c6-4f19-8a3e-6c0f9d27e415 (9120 bytes, 12 msgs, session)
  • my-project (30718 bytes, 40 msgs, artifact)
```

`session` marks a session saved under its own ID, or under another name when no other file holds the same conversation, as after a rename. `artifact` marks any other file that Hermes can read as a session and `invalid` one that it cannot.

`hermes sessions browse` also shows when each session was last saved:

```
#   Session ID                         Size   Msgs  Modified
---------------------------------------------------------------------------
  1 3f2a9c1e-7b4d-4e0a-9c55-2d8e61     47KB     64  2h ago
  2 my-project                         29KB     40  1d ago
  3 b81d04f7-52c6-4f19-8a3e-6c0f9d      8KB     12  3d ago
```

### Export Sessions

```bash
# Export all sessions to a JSONL file
hermes sessions export backup.jsonl --format jsonl

# Export only single queries, such as `hermes chat -q`
hermes sessions export queries.jsonl --format jsonl --source oneshot

# Export a single session
hermes sessions export --session-id 3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3 --format jsonl --output session.jsonl
```

JSONL files contain one JSON object per line with full session metadata and all messages. The default format is `json`, and `md` and `html` also work.

### Delete a Session

```bash
# Delete a specific session (with confirmation)
hermes sessions delete 3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3

# Delete without confirmation
hermes sessions delete 3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3 --yes
```

This also deletes conversations held through the gateway, which are stored only in the database. Give their full ID: a unique prefix works only for sessions that `hermes sessions list` shows. The full ID of a conversation in the database always means that conversation, even if a saved session's name starts with it or differs only in capitals. A running gateway still holds a chat's current conversation and saves it again with the next message, so send `/new` in the chat or stop the gateway before you delete it.

If a conversation was compressed, its older turns are deleted with it, unless another session also continues from them.

Deleting a conversation by its ID keeps any renamed session or named copy of it. Deleting a renamed session or a copy made with `/save` removes that file but keeps the messages stored under the original ID, because the file does not show which of the 2 it is. If there are such messages, the command prints the `sessions delete` command that removes the original conversation too. In each case it names every other saved session that still holds the conversation, except a file that it cannot read.

### Rename a Session

```bash
# Change the name a session is saved under
hermes sessions rename --id 3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3 --name debugging-auth-flow
```

Give the name that `hermes sessions list` shows, or the start of it. The new name must be a plain file name that Windows also accepts: without `/ \ : < > " | ? *`, not ending in a full stop, and not a reserved name such as `con` or `nul`. It cannot be `latest`, which `resume` uses for the most recent session, or end in `.json`. If another session already has that name, in any mix of capitals, nothing is renamed. A conversation stored only in the database has no file, so it cannot be renamed.

### Prune Old Sessions

```bash
# Delete ended sessions older than 90 days (default)
hermes sessions prune

# Custom age threshold
hermes sessions prune --older-than 30

# Skip confirmation
hermes sessions prune --older-than 30 --yes
```

:::info
This command only deletes **ended** sessions. Active sessions are never pruned.
:::

### Session Statistics

```bash
hermes sessions stats
```

Output:

```
Session statistics:
  Total sessions: 142
  Total size:     12697 KB
  Directory:      /home/you/.reformed-agent/sessions
```

For sessions, messages, tokens, models and estimated cost over a period, use [`hermes insights`](/reference/cli-commands#commands).

## Session Search Tool

The agent has a built-in `session_search` tool that performs full-text search across all past conversations using SQLite's FTS5 engine.

### How It Works

1. FTS5 searches matching messages ranked by relevance
2. Groups results by session, takes the top N unique sessions (default 3)
3. Loads each session's conversation, truncates to ~100K chars centered on matches
4. Summarises each conversation with a model when an API key for it is set, such as `OPENAI_API_KEY`, or returns a plain extract
5. Returns per-session summaries with metadata and surrounding context

### Search Queries

The search looks for messages that contain every word of the query, such as `docker deployment`.

### When It's Used

The agent is prompted to use session search automatically:

> *"When the user references something from a past conversation or you suspect relevant cross-session context exists, use session_search to recall it before asking them to repeat themselves."*

## Per-Platform Session Tracking

### Gateway Sessions

On messaging platforms, sessions are keyed by a deterministic session key built from the message source:

| Chat Type | Key Format | Behavior |
|-----------|------------|----------|
| Direct message, group or channel | `<platform>:<chat_id>` | One session per chat |
| Telegram topic | `telegram:<chat_id>:<thread_id>` | One session per topic |
| Slack channel | `slack:<chat_id>:<user_id>` | One session per person in the channel |

When Hermes cannot get a participant identifier in a Slack channel, it falls back to one shared session for that channel.

### Shared vs Isolated Group Sessions

Everyone in a group chat shares one session, along with its context and token costs. In Slack channels each person has their own.

### Session Reset Policies

Gateway sessions are automatically reset based on configurable policies:

- **idle** — reset after N minutes of inactivity
- **daily** — reset at a specific hour each day
- **both** — reset on whichever comes first (idle or daily)
- **none** — never auto-reset

## Storage Locations

| What | Path | Description |
|------|------|-------------|
| SQLite database | `~/.reformed-agent/sessions.db` | All session metadata + messages with FTS5 |
| CLI session files | `~/.reformed-agent/sessions/` | One JSON file per session |

### Database Schema

Key tables in `sessions.db`:

- **sessions** — session metadata (id, platform, model, title, timestamps, message count, system prompt)
- **messages** — full message history (role, content, tool_calls, name, reasoning_content)
- **messages_fts** — FTS5 virtual table for full-text search across message content

## Session Expiry and Cleanup

### Automatic Cleanup

- Gateway sessions auto-reset based on the configured reset policy
- Opt-in auto-pruning: when `sessions.auto_prune` is `true`, sessions without activity for `sessions.retention_days` (default 90) are pruned at CLI/gateway startup
- After a prune that actually removed rows, `sessions.db` is `VACUUM`ed to reclaim disk space (SQLite does not shrink the file on plain DELETE)
- Pruning runs at most once per `sessions.min_interval_hours` (default 24); the last-run timestamp is tracked inside `sessions.db` itself so it's shared across every Hermes process in the same `HERMES_HOME`

Default is **off** — session history is valuable for `session_search` recall, and silently deleting it could surprise users. Enable in `~/.reformed-agent/config.yaml`:

```yaml
sessions:
  auto_prune: true          # opt in — default is false
  retention_days: 90        # keep sessions this many days after their last activity
  vacuum_after_prune: true  # reclaim disk space after a pruning sweep
  min_interval_hours: 24    # don't re-run the sweep more often than this
```

Sessions with activity in that time are never auto-pruned, regardless of age.

### Manual Cleanup

```bash
# Prune sessions older than 90 days
hermes sessions prune

# Delete a specific session
hermes sessions delete <session_id>

# Export before pruning (backup)
hermes sessions export backup.jsonl --format jsonl
hermes sessions prune --older-than 30 --yes
```

:::tip
The database grows slowly (typical: 10-15 MB for hundreds of sessions) and session history powers `session_search` recall across past conversations, so auto-prune ships disabled. Enable it if you're running a heavy gateway workload where `sessions.db` is meaningfully affecting performance (observed failure mode: a 384 MB database with ~1000 sessions slowing down FTS5 inserts).
:::
