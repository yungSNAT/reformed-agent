---
sidebar_position: 1
title: "CLI Interface"
description: "Master the Hermes Agent terminal interface — commands, keybindings, personalities, and more"
---

# CLI Interface

Hermes Agent's CLI is a full terminal user interface (TUI) — not a web UI. It features multiline editing, slash-command autocomplete, conversation history, interrupt-and-redirect, and streaming tool output. Built for people who live in the terminal.

:::tip
Hermes also ships a modern TUI with modal overlays, mouse selection, and non-blocking input. To build and launch it, see the [TUI](tui.md) guide.
:::

## Running the CLI

```bash
# Start an interactive session (default)
hermes

# Single query mode (non-interactive)
hermes chat -q "Hello"

# With a specific model
hermes --model "anthropic/claude-sonnet-4"

# With a specific provider
hermes --provider nous        # Use Nous Portal
hermes --provider openrouter  # Force OpenRouter

# Resume previous sessions
hermes resume               # Resume the most recent session
hermes resume <session_id>  # Resume a specific session by ID

# Verbose mode (debug output)
hermes chat --verbose -q "Hello"

# Isolated git worktree (for running multiple agents in parallel)
hermes -w                          # Interactive mode in a new worktree
hermes -w=fix-login                # Name the worktree, or return to it
hermes -w chat -q "Fix issue #123" # Single query in a new worktree
```

## Interface Layout

<img className="docs-terminal-figure" src={require("@site/static/img/docs/cli-layout.svg").default} alt="Stylized preview of the Hermes CLI layout showing the banner, conversation area, and fixed input prompt." />
<p className="docs-figure-caption">The Hermes CLI banner, conversation stream, and fixed input prompt rendered as a stable docs figure instead of fragile text art.</p>

The header shows the session and the main key bindings. A session with a random ID shows the first 8 characters of it, and one with a name, such as `march-bas`, shows the whole name. If the terminal is too narrow for the name, its end is cut and marked with `…`.

Each message in the conversation is indented, and text that is too long for a line continues at the same indent. A word that is longer than a line, such as a file path, is split.

### Status Bar

A persistent status bar sits below the input area, updating in real time:

```
✓ INSERT | anthropic:claude-sonnet-4 | 12 msgs | 3f2a9c1e | detailed | lane:on (live) | mouse:off
```

| Element | Description |
|---------|-------------|
| State | `✓ INSERT` when idle. During a turn, `PROCESSING` with the elapsed time, a progress bar and the current stage |
| Model name | Current model (not shown during a turn) |
| Message count | Messages in the conversation |
| Session | First 8 characters of a random session ID, or the session's name. A name of up to 12 columns shows whole. A longer one uses the room that the rest of the bar leaves, and ends in `…` if it is cut |
| View | `compact` or `detailed` chat, `ts:on` when timestamps show and the state of the activity lane |
| Jobs | `bg:N` for running background jobs and `⛓:N` for running subagents, shown only when there are any |
| Mouse | Whether mouse scrolling is on (see `/mouse`) |

The bar is cut off at the width of the terminal.

Use `/usage` for message counts, estimated tokens and the token counts your provider reported.

### To-do List

When the agent uses its `todo` tool, the list shows above the input box. It holds only the items that the agent created or updated in this chat, although all chats of a profile share 1 saved list.

- During a turn, it shows up to 6 items around the first open one. `[ ]` is pending, `[>]` is in progress and `[x]` is completed
- Between turns, it shrinks to 1 line that counts the items
- A finished list goes when the next turn starts, and most commands remove it too. An open one stays until you change the session, empty the conversation, as with `/new` or `/reset`, or close the CLI. Resuming a session does not bring it back
- In a short window, the conversation keeps its space and the list shows fewer items or none

### Folder and Branch

The top border of the conversation shows the folder that `/diff` starts from, then the Git branch in brackets. With the local terminal backend, relative file paths start there too. With a remote one, the border and `/diff` still treat the folder as a path on this computer, even if `terminal.cwd` names one that exists only on the remote side. The folder is `terminal.cwd` if you set it, else the one you started the CLI in. With `hermes -w` it is the worktree, even if you set `terminal.cwd`. A long folder or branch loses its start.

No branch shows outside a Git repository or when a commit is checked out without a branch. Neither shows when the conversation is narrower than 56 columns. A change of branch shows within a few seconds.

### Tab Title

The CLI names the terminal tab with a mark, the session title, the model and the folder:

```
✓ Garden plan · claude-sonnet-4 · ~/projects/garden
```

| Mark | Meaning |
|------|---------|
| `✓` | Idle |
| `⏳` | A turn or a command is running |
| `⚠` | An approval, or a question that you opened with `/ask`, waits for your answer |

When the agent asks you something in its reply, the turn has ended, so the mark is `✓`.

Use `/title` to set the session title. A session without one shows only the model and the folder. Closing the CLI clears the tab title. To turn it off, set `HERMES_TUI_TAB_STATUS=0` before you start the CLI.

### Session Resume Display

When resuming a previous session (`hermes resume` or `hermes resume <id>`), the chat shows the conversation history, followed by a line that names the session. See [Sessions — Conversation Recap on Resume](sessions.md#conversation-recap-on-resume) for details.

## Keybindings

`/help` lists the keys for the input box after the commands.

| Key | Action |
|-----|--------|
| `Enter` | Send message |
| `Ctrl+J` | New line (multi-line input). `Shift+Enter` adds one too where the terminal [reports it apart from `Enter`](#shiftenter-compatibility). `Alt+Enter` sends the message |
| `↑` / `↓` | On the first or last row of the input box, go back or forward through your earlier prompts. Unsent text is kept: it returns after the newest prompt, or when you send an earlier one |
| `Ctrl+Z` / `Ctrl+Y` | Undo or redo an edit in the input box, or bring back a message that you just sent. Undo starts afresh when the session changes, when an unsent draft returns and when a message joins the queue or is taken back from it |
| `Ctrl+A` / `Ctrl+E` | Go to the start or end of the line. With an empty input box, `Ctrl+E` expands or collapses the tool cards |
| `Alt+B` / `Alt+F` | Go back or forward 1 word. `←` and `→` do the same with `Alt` or `Ctrl` |
| `Ctrl+W` / `Alt+D` | Delete the word before or after the cursor. `Backspace` and `Delete` do the same with `Alt` or `Ctrl` where the terminal reports it |
| `Ctrl+U` / `Ctrl+K` | Delete to the start or end of the line |
| `Cmd+←` / `Cmd+→`, `Cmd+Backspace`, `Cmd+Z` / `Cmd+Shift+Z` | On a Mac: go to the start or end of the line, delete to its start, and undo or redo. They work only where the terminal passes `Cmd` on to the chat, which most do not by default |
| `Ctrl+G` | Jump to the latest message and redraw the chat |
| `Ctrl+X` | With an empty input box, take back the newest [waiting message](#messages-typed-during-a-reply) for editing |
| `Ctrl+C` | Stop the running reply or tool and keep the chat open. After a 1-second pause with nothing running, exit |
| `PgUp` / `PgDn`, `Ctrl+↑` / `Ctrl+↓` | Scroll the chat |
| `Home` / `End` | Go to the oldest or the latest message |
| `Ctrl+R` | Search earlier prompts. `Ctrl+U` clears the search text. `Esc` or `Ctrl+R` ends the search and keeps the prompt that it found |
| `Ctrl+L` | Show or hide the activity lane |
| `Ctrl+O` | Switch the activity lane between live and cockpit |
| `Ctrl+D` | Switch between the compact and the detailed chat |
| `Ctrl+T` | Show or hide timestamps |
| `Tab` | Autocomplete slash commands |
| `Esc` `Esc` | With text in the input box, clear it. One `Esc` keeps the text, and `Ctrl+Z` brings cleared text back |
| `Esc` `Esc` with an empty input box | Rewind to an earlier prompt. On an idle, empty prompt the first `Esc` shows `esc again to edit previous message` (any other key cancels it; there is no time limit) and the second opens a picker of this session's prompts, newest first. `Enter` puts the chosen prompt back in the input for editing and removes nothing yet. Sending the edit cuts the conversation back to just before that prompt (the later messages are archived, as with `/undo`) and sends the new text. If the saved session cannot be rewound, or the conversation changed after the pick, nothing is removed and the edit stays in the input. `Esc` `Esc` again, an empty submit or a slash command cancels and removes nothing. Ignored while the agent is running. Only the conversation rewinds; files are not restored. |

**Multiline paste.** When you paste a multi-line block, the whole text goes into the input box with its line breaks. Nothing is sent until you press `Enter`. An open picker ignores pasted text and says 'Paste ignored while picker is open'. The exception is 1 line pasted in a Windows console, which only filters the picker's list.

**Markdown in replies.** The chat formats headings, lists, task lists, quotes, tables and code blocks, and bold, italic, struck-through and code text. A link shows its label and then its full address. If the label is itself an address, only the real one shows. A single query (`hermes chat -q`) prints the reply as the model wrote it.

## Slash Commands

Type `/` to see the autocomplete dropdown. Hermes supports a large set of CLI slash commands, dynamic skill commands, and user-defined quick commands.

Common examples:

| Command | Description |
|---------|-------------|
| `/help` | Show command help |
| `/model` | Show or change the current model |
| `/tools` | List currently available tools |
| `/skills browse` | Browse your installed skills |
| `/background <prompt>` | Run a prompt in a separate background session |
| `/skin` | Show or switch the active CLI skin |
| `/reasoning high` | Increase reasoning effort |
| `/save my-session` | Save a copy of the current session under a name |

For the full built-in CLI and messaging lists, see [Slash Commands Reference](../reference/slash-commands.md).

For voice messages in the messaging apps, see [Voice Mode](features/voice-mode.md).

:::tip
Type command names in lower case. Installed skills also become slash commands automatically.
:::

## Quick Commands

You can define custom commands that run shell commands instantly without invoking the LLM. These work in both the CLI and messaging platforms (Telegram, DingTalk, etc.).

```yaml
# ~/.reformed-agent/config.yaml
quick_commands:
  status:
    type: exec
    command: systemctl status hermes-agent
  gpu:
    type: exec
    command: nvidia-smi --query-gpu=utilization.gpu,memory.used --format=csv,noheader
  fresh:
    type: alias
    target: /new
```

Then type `/status`, `/gpu`, or `/fresh` in any chat. See the [Configuration guide](/user-guide/configuration#quick-commands) for more examples.

## Skill Slash Commands

Every installed skill in `~/.reformed-agent/skills/` is automatically registered as a slash command. The skill name becomes the command:

```
/gif-search funny cats
/axolotl help me fine-tune Llama 3 on my dataset
/github-pr-workflow create a PR for the auth refactor

# Just the skill name loads it and lets the agent ask what you need:
/excalidraw
```

## Personalities

Set a predefined personality to change the agent's tone:

```
/personality technical
/personality creative
/personality concise
```

Built-in personalities include: `coder`, `writer`, `analyst`, `concise`, `creative`, `technical`, `companion`, `decision-coach`, `reflective`, `security-auditor`, `release-manager`, `ops-sre`, `mcp-integrator`, `quant-researcher`, `performance-engineer`, `research-scout`.

You can also define custom personalities. Save each one as a Markdown file in the `personalities` folder of your Hermes home, with a lower-case file name. For example, `personalities/pirate.md`:

```markdown
Arrr! Ye be talkin' to Captain Hermes...
```

Then type `/personality pirate`.

## Multi-line Input

Press `Ctrl+J` to add a line. `Shift+Enter` works too where the terminal reports it apart from `Enter`. You can also paste text with several lines. A long line wraps, and the input box grows with the text to 10 rows.

### Earlier Prompts

`↑` and `Ctrl+R` also find prompts from earlier chats. The last 1,000 prompts are kept in `.hermes_history` in the profile's folder, which only your user account can read. A prompt over 16 KB, a prompt in which a key or password is recognised and a command that names a credential are not saved there. Nor is one that you send whilst another program holds the file. `/new` and `/reset` clear the list of the running chat, not the file. Delete the file to forget the prompts.

### Shift+Enter compatibility

Most terminals send the same byte for `Enter` and `Shift+Enter`, so `Shift+Enter` sends the message there. `Ctrl+J` adds a line in every terminal.

| Terminal | `Shift+Enter` |
|---|---|
| Windows Terminal or the Windows console, with Hermes running on Windows itself | Adds a line |
| A terminal set to send `\x1b[13;2u` for `Shift+Enter` | Adds a line |
| Other terminals | Sends the message |

## Interrupting the Agent

- **`Ctrl+C`** stops the running reply or tool and keeps the conversation so far. Ctrl+C is then ignored until you leave it alone for a second, so a double press does not close the chat. After that, press it again to exit
- **`/stop`** does the same whilst a reply runs. It works only on its own, without other text. Unsent text and waiting messages are kept, and `Enter` rests for half a second so that a second press does not send them. Whilst a command waits for your approval, press `Ctrl+C` instead
- A terminal command that is still running is ended at once, along with the processes it started
- **A message typed whilst a reply runs** does not interrupt it. The message waits its turn

### Messages Typed During a Reply

Press `Enter` whilst a reply runs and your message joins a queue. The bottom border of the input box shows how many messages wait and the start of the next one.

- When the reply ends normally, the oldest message is sent as the next turn. The others wait for that reply, and so on
- After `Ctrl+C`, `/stop`, an error or a reply that was cut short, nothing is sent by itself. The border then says 'not sent'. Press `Enter` with an empty input box to send the oldest message. You can also type something else first: once a reply ends normally, the queue moves again
- If you close the chat, the waiting messages and any text in the input box are kept as 1 unsent draft. It returns to the input box when you resume that session
- Waiting messages and unsent text stay with their conversation. After `/new`, `/load`, `/resume` or another command that changes the session, they are the unsent draft of the earlier one. After `/reset` or another command that replaces the conversation but keeps the session, they return to the input box. They also return there if the draft cannot be saved. Nothing is sent. `Enter` and `Esc` then do nothing until you have not typed or pasted for half a second, so a key meant for the command does not send or clear that text
- `/undo` puts the undone prompt in the input box by itself, with the same half-second wait. The waiting messages keep waiting

With an empty input box, `Ctrl+X` takes back the newest waiting message for editing. Press it, clear the box and press it again to remove more than 1.

To redirect the running reply instead, type `/steer <text>`. The agent reads the text after its next tool call. If the reply ends first, the chat says so and the text becomes the next waiting message. If the agent read the text but the reply then failed, the conversation does not hold it. The chat says so, and the text waits first in line until you press `Enter`. If the reply cannot take it, as in a quorum turn, the status line says so and the text waits.

To see what this chat's subagents are doing, type `/agents`. The list also opens whilst a reply runs, and the reply goes on behind it. The running ones come first, then those that ended last, up to 20, each with its status, time, task and model. You can only look at the list. Press `Esc` to close it, and type `/agents` again for newer times.

Other slash commands are refused during a reply and stay in the input box. A slash command never joins the queue, so a waiting message cannot run as a command, but a message that starts with a file path, such as `/etc/hosts`, can wait. For a folder at the top level, type `/tmp/`, because `/tmp` reads as a command. A slash command that starts a reply itself, such as `/retry`, holds the keyboard: what you type, `/stop` included, is handled when it ends. Press `Ctrl+C` to stop that reply.

### Busy Input Mode

The `display.busy_input_mode` setting chooses what `Enter` does with plain text during a reply:

| Mode | What happens |
|------|--------------|
| `queue` | The message waits its turn. This is also what happens when the setting is missing or unknown |
| `steer` | The message redirects the running reply, as `/steer <text>` does |
| `interrupt` | Not available in this interface. It works as `queue`. To interrupt, press `Ctrl+C` or send `/stop`, and then send your message |

```yaml
# ~/.reformed-agent/config.yaml
display:
  busy_input_mode: steer   # or queue
```

The messaging gateway reads the same setting, but there a missing or unknown value means `interrupt`. The `HERMES_GATEWAY_BUSY_INPUT_MODE` environment variable overrides the setting in the chat as well as the gateway. In the chat, `/busy` only prints the session status. It does not change this setting.

## Allowing a Risky Command

When the agent wants to run a terminal command that needs your approval, such as `chmod 777` or a recursive delete, a prompt opens over the chat. It shows why the command was flagged, the folder, the whole command and every other setting the call uses. Control characters and invisible characters appear as escapes such as `\u{1b}`.

| Key | Action |
|-----|--------|
| `↑` / `↓`, `PgUp` / `PgDn` | Scroll |
| `Tab`, `←` / `→` | Switch between **Refuse** and **Allow once** |
| `Enter` | Confirm the marked choice |
| `Esc` | Refuse |
| `Ctrl+C` | Refuse every waiting command and stop the turn |

**Refuse** is marked first. You can choose **Allow once** only after every row of the prompt has been on the screen, so scroll to the end of a long command. It allows that one call. The same command asks again next time.

- Keys count only after the prompt has been on the screen and you have not typed for half a second. Wait half a second again between choosing **Allow once** and `Enter`. Any other key goes back to **Refuse**. Pasted text and held keys do not answer it
- After the last prompt closes, `Enter` and `Esc` do nothing until you leave them alone for half a second. A double press then neither sends nor clears the text in the input box
- Several commands wait in a queue and are shown one at a time
- A command is refused if you do not answer within 5 minutes, if you close the chat or if the window is smaller than 48 columns by 12 rows

Some commands are refused without a prompt:

- Commands that the security policy denies, such as wiping a disk or `git push`
- Commands over 3,000 characters, and commands that contain a backslash, a backtick, a tab, a character outside plain ASCII, a blank line, 3 spaces in a row, HTML-like markup or a credential
- Risky input to a process that is already running
- Risky commands in a turn that a slash command started, such as `/retry`
- Risky commands from a sub-agent

The prompt does not ask for passwords. A command that waits for a `sudo` password cannot get one from it.

## Tool Progress Display

The CLI shows animated feedback as the agent works:

**Status bar** (during a turn):
```
⟳⠴ PROCESSING 2.4s [··████······] phase-driven | INSERT | 12 msgs | 3f2a9c1e
```

**Tool calls in the chat** (with an empty input box, `Ctrl+E` expands or collapses the tool cards):
```
    ↳ 💻 terminal ls -la
    [tool card: collapsed | 12 lines | Ctrl+E toggles]
```

**Tool calls in a single query** (`hermes chat -q`):
```
┊ 💻 terminal         ls -la
┊ 💻 terminal         done: total 48...
```

In messaging platforms, `/verbose` cycles through display modes for tool progress: `off → new → all → verbose`. You must enable the command first — see [configuration](/user-guide/configuration#display-settings).

## Session Management

### Resuming Sessions

Resume options:

```bash
hermes resume                                       # Resume the most recent session
hermes resume latest                                # The same
hermes resume 3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3  # Resume a specific session by ID
hermes resume 3f2a9c1e                              # Resume by the start of the ID
hermes resume my-project                            # Resume a copy saved with /save my-project
```

Resuming restores the full conversation history from the saved session file. The agent sees all previous messages, tool calls, and responses — just as if you never left.

Use `/save my-session` inside a chat to save a copy of the current session under a name, or `hermes sessions rename --id <id> --name <new>` from the command line to rename a saved session. Use `hermes sessions list` to browse past sessions.

### Session Storage

CLI sessions are stored in Hermes's SQLite state database at `~/.reformed-agent/sessions.db`. The database keeps:

- session metadata (ID, title, timestamps, token counters)
- message history
- lineage across compressed/resumed sessions
- full-text search indexes used by `session_search`

The CLI also saves each session as a JSON file in the `sessions` folder of your Hermes home, and resumes from that file.

### Context Compression

Long conversations are automatically summarized when they pass 80% of the context budget. Use `/autocompact` to see the policy and `/compress` to compress at once.

When compression triggers, middle turns are summarized while the system prompt and the most recent messages are preserved.

## Background Sessions

Run a prompt in a separate background session while continuing to use the CLI for other work:

```
/background Analyze the logs in /var/log and summarize any errors from today
```

Hermes immediately confirms the task and gives you back the prompt:

```
[Background task queued: "Analyze the logs in /var/log and summarize any errors from today"]
Job ID: 20260225143022-5f0c2a7e9b1d4c38a6e2f4b7d9013c5a
Status: /home/you/.reformed-agent/background_jobs/20260225143022-5f0c2a7e9b1d4c38a6e2f4b7d9013c5a.json
Logs:   /home/you/.reformed-agent/background_jobs/20260225143022-5f0c2a7e9b1d4c38a6e2f4b7d9013c5a.log
This task runs in a detached `reformed chat --query ...` process.
```

### How It Works

Each `/background` prompt spawns a **completely separate agent session** in its own process:

- **Isolated conversation** — the background agent has no knowledge of your current session's history. It receives only the prompt you provide.
- **Same model** — the background agent uses the model and provider selected in your current session. Its toolsets come from your saved configuration.
- **Non-blocking** — your foreground session stays fully interactive. You can chat, run commands, or even start more background tasks.
- **Multiple tasks** — you can run several background tasks simultaneously. Each gets its own job ID.

### Results

The status bar shows how many background tasks are running, such as `bg:1`. List the tasks and their states, then read a result by its job ID or the start of it:

```
/background status
/background tail 20260225143022
```

If the task fails, `/background status` shows it as `failed`.

### Use Cases

- **Long-running research** — "/background research the latest developments in quantum error correction" while you work on code
- **File processing** — "/background analyze all Python files in this repo and list any security issues" while you continue a conversation
- **Parallel investigations** — start multiple background tasks to explore different angles simultaneously

:::info
Background sessions do not appear in your main conversation history. They are standalone sessions with their own job ID.
:::

## Quiet Mode

By default, the CLI runs in quiet mode which:
- Suppresses verbose logging from tools
- Keeps output clean and user-friendly

For debug output:
```bash
hermes chat --verbose -q "Hello"
```
