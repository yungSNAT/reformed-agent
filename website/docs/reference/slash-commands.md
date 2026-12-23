---
sidebar_position: 2
title: "Slash Commands Reference"
description: "Every slash command in the interactive command line and in messaging chats"
---

# Slash Commands Reference

Reformed Agent has 2 sets of slash commands:

- **Command line commands** work in the interactive screen that `reformed` opens. The names are listed in `crates/hermes-cli/src/commands/command_catalog.rs`.
- **Messaging commands** work in chats that the gateway serves. The names are listed in `crates/hermes-gateway/src/commands.rs`.

The same name can do different things in each set, so check the right table. Installed skills and your own quick commands also work as slash commands in both places.

In the tables, square brackets mark an optional argument, angle brackets mark a value you supply and a vertical bar separates choices.

## Interactive CLI slash commands

Type `/` to open the completion menu. Type command names in lower case. You can also run a single command without opening the screen, for example `reformed chat --query "/status"`.

### Session

| Command | Description |
|---------|-------------|
| `/start` | Accepts the start message that some chat apps send. It prints nothing. |
| `/new` (alias: `/clear`) | Starts a session with a new ID and an empty history. |
| `/reset` | Clears the messages but keeps the session ID. |
| `/restart` | Starts a new session, then prints its ID and model. It does not restart the program. |
| `/retry` | Sends your last message again and drops what followed it. |
| `/undo [N]` (alias: `/rewind`) | Removes your last N turns (default 1) and puts the prompt back in the composer. |
| `/history` | Prints the first line of each of the last 12 messages. |
| `/recap [count]` (alias: `/summary`) | Prints message counts and the latest messages from the last 24, or from the number you give, up to 200. |
| `/context [status\|breakdown\|compress]` | Prints context use. `breakdown` covers the last 20 messages and `compress` runs `/compress`. |
| `/compress [topic]` (alias: `/compact`) | Compresses earlier turns, with an optional topic to favour. `/compress rules [status\|recommend\|autotune\|apply\|set\|clear]` manages the compression settings. |
| `/autocompact [status\|now\|governance [off\|advisory\|enforce]]` (alias: `/autocompress`) | Prints the automatic compression policy, compresses now or sets the governance mode. |
| `/title <name>` (alias: `/topic`) | Prints the title you give. It does not save it. |
| `/branch [label]` (alias: `/fork`) | Saves a branch checkpoint of the session. `/branch list`, `/branch diff <left> [right]` and `/branch merge <source> [target]` work with saved branches. |
| `/timetravel [list\|latest\|goto <snapshot>\|undo [n]\|branch [label]]` (alias: `/tt`) | Lists session snapshots, loads one, undoes turns or saves a branch. |
| `/snapshot [list\|save [name]]` (alias: `/snap`) | Lists up to 20 session snapshots or saves one. A bare name also saves one. |
| `/rollback [list\|undo [n]\|latest\|load <name>]` | Lists session snapshots, undoes turns or loads a snapshot. It does not change your files. |
| `/save [name]` | Saves the session to disk. |
| `/load [name]` | Loads the messages, model and personality from a saved session and keeps the current session ID. Without a name it lists saved sessions. |
| `/resume [name]` | Resumes the latest saved session, or the named one, under its own ID. |
| `/sessions [name\|doctor]` (aliases: `/session`, `/switch`) | Lists saved sessions, resumes one by name or checks the saved files for faults. |
| `/backup <snapshot\|storage\|export\|import>` | Manages state snapshots, prints storage use and moves profiles to and from files. Restart after `/backup snapshot restore <id>`. |
| `/steer [text\|clear]` | Shows, sets or clears an instruction that is added to later turns. |
| `/experiment [text\|clear]` | Works like `/steer`, but labels the instruction as an experiment. |
| `/stop` | Sets the interrupt flag. You cannot submit it whilst a turn is running. |
| `/copy` | Copies the latest reply to the clipboard. |
| `/paste [show]` | Saves the clipboard text to a file and prints a preview. It does not attach images. |
| `/image [<path>\|clear]` | Adds an image path to your next prompt, or clears it. |
| `/prompt [text]` (alias: `/compose`) | Opens your editor and sends the saved text as the next turn. |
| `/ask <question> \| <option> \| <option>` (alias: `/question`) | Opens a picker with the options you give. Write `label::detail` to add detail to an option. |

### Configuration

| Command | Description |
|---------|-------------|
| `/config [get <key>\|set <key> <value>]` | Prints the configuration or one value. `set` accepts `model`, `personality` and `max_turns`, and lasts for this session only. |
| `/model [name\|provider:model]` | Opens the model picker, or switches model and saves it as the default. Other forms are `list`, `failover`, `backend`, `harness`, `refresh`, `explain` and `why-not`. |
| `/provider` | Prints the current model and the providers that have models. |
| `/auth [status\|verify\|refresh]` | Prints, checks or refreshes the sign-in for the current provider. |
| `/codex-runtime [auto\|codex_app_server]` (alias: `/codex_runtime`) | Shows or saves the runtime for OpenAI and Codex models. A change applies from the next session. |
| `/personality [list\|<name>]` | Opens a picker, or sets the personality name recorded for this session. |
| `/profile` (alias: `/whoami`) | Prints the profile name, home directory and session ID. |
| `/fast` | Only prints a note and the current model. |
| `/voice` | Only prints a note about voice mode. |
| `/verbose` | Only prints a note about log detail. |
| `/reasoning [status\|toggle\|on\|off\|full\|clamp\|set <level>]` | Shows or hides reasoning, or sets the effort to `minimal`, `low`, `medium`, `high`, `xhigh` or `auto`. With no argument it toggles the display. |
| `/timestamps [on\|off\|toggle\|status]` (alias: `/ts`) | Turns transcript times on or off and saves the choice. |
| `/skin [<name>\|set <name>]` (alias: `/skins`) | Opens a picker, or switches the theme for this session. |
| `/statusbar` (aliases: `/sb`, `/footer`, `/indicator`) | Only prints that the status bar is always on. `/statusbar battery` is the same as `/battery`. |
| `/battery [on\|off\|status]` | Shows or hides the battery level in the status bar and saves the choice. With no argument it toggles. |
| `/mouse [on\|off\|toggle\|status]` | Turns mouse scrolling on or off for this session. |
| `/redraw` | Only prints a note about redrawing the screen. |
| `/pet [status\|on\|off\|toggle\|list\|set <species>]` | Controls the animated companion. It also accepts `wake`, `sleep`, `tuck`, `mood <mood>`, `dock <left\|right>` and `speed <ms>`. |
| `/hatch <description>` (alias: `/generate-pet`) | Turns the companion on, picks its species and mood from your words and adds a design note to the next turn. |
| `/yolo` | Toggles this session's approval preference, which `/ops status` prints. Use `/approvals` to change when dangerous commands need approval. |
| `/approvals [manual\|off]` | Shows or saves the approval mode for dangerous commands. `off` applies only to attended command line sessions, and hardline blocks still apply. |
| `/policy [status\|list\|strict\|standard\|dev]` | Shows the tool policy and its counters, or switches the policy profile. |
| `/autoprune [on\|off\|status]` | Shows or saves automatic deletion of old sessions at start-up. Sessions go after `sessions.retention_days` (default 90) without activity. |
| `/raw [status\|on\|off\|toggle\|once\|trace]` | Controls whether tool output skips the output filter. `/raw trace` shows, checks and exports the tool trace. |

### Tools & Skills

| Command | Description |
|---------|-------------|
| `/tools [list\|trust\|enable <name>\|disable <name>]` | Lists tools and their trust details, or turns one on or off. A change applies now and is saved. |
| `/toolsets` | Prints the toolsets configured for each platform. |
| `/toolcards export` | Writes the tool cards from this session to `logs/toolcards-export.txt`. |
| `/simulate [status\|<tool> [json]]` | Prints what the tool policy would decide for a call. It does not run the tool. |
| `/skills [subcommand]` (aliases: `/skill`, `/curator`) | Lists installed skills. Subcommands include `browse`, `search`, `inspect`, `install`, `uninstall`, `check` and `update`. |
| `/bundles` | Lists skill bundles, which load several skills at once. |
| `/learn <text>` | Records a lesson in the learning ledger and adds it to the next turn. |
| `/refine [focus]` | Reviews this conversation in the background and saves lessons to memory and skills. |
| `/memory [status\|pending]` | Only prints the memory status. |
| `/plugins` | Lists plugins and their status. |
| `/mcp` | Lists the configured MCP servers. |
| `/reload` | Reads the environment file and configuration again. |
| `/reload-skills` (alias: `/reload_skills`) | Scans for installed skills again and tells the agent on the next turn. |
| `/reload-mcp` (alias: `/reload_mcp`) | Refreshes the tools that the agent can use, including those from MCP servers. |
| `/browser [status\|connect [url]\|launch [port]\|disconnect]` | Manages the connection to a local Chromium-based browser and saves its address. |
| `/disk-cleanup [status\|dry-run\|quick\|deep]` | Finds and deletes temporary files. `track <path> <category>` and `forget <path>` change what it tracks. |
| `/init [notes]` | Asks the agent to write or update `AGENTS.md` from a scan of the project. |
| `/diff [staged\|all] [--stat] [path...]` | Prints the git changes in the working directory. |
| `/lsp [status\|refresh]` | Only prints the code index status. |
| `/graph [status\|embeddings\|repo [path] [--max-files N]]` | Prints the memory graph, embedding or repository graph status. |
| `/heatmap [repo-path]` | Prints which files in a repository the recorded evidence covers. |
| `/specpatch <verify> \| <candidate> \| <candidate>` | Runs each candidate command and then the verify command. It stops at the first candidate that passes. |

### Planning and background work

| Command | Description |
|---------|-------------|
| `/background <prompt>` (aliases: `/bg`, `/scheduler`) | Runs a prompt as a separate background job. Use `status`, `list`, `tail [job-id] [N]`, `stop [job-id]` or `event <source> <payload>` to manage jobs. |
| `/queue <prompt>` (alias: `/q`) | Starts a background job, as `/background` does. `/queue status` lists the jobs. |
| `/clear-queue` | Stops running background jobs and removes every job record. |
| `/btw <question>` | Asks a side question in a background job. |
| `/review [instructions]` | Starts a background review of the recent work in this conversation. |
| `/plan <task>` | Starts a planning job in the background. `status`, `list` and `clear` manage jobs, whilst `caps` and `depth` show or set planning options. |
| `/agents [status\|pause\|resume\|doctor]` | Prints background jobs, or pauses and resumes the start of new subagents. |
| `/objective [text]` (alias: `/goal`) | Shows or sets the session's objective. Subcommands include `status`, `verify`, `plan`, `constraints`, `wait`, `unwait`, `lifecycle`, `ledger` and `clear`. |
| `/subgoal [show\|<text>\|complete <n>\|impossible <n>\|undo <n>\|remove <n>\|clear]` | Manages a checklist for this session. |
| `/kanban [subcommand]` (alias: `/tasks`) | Manages the task board. Subcommands include `status`, `boards`, `use`, `add`, `move`, `claim`, `block`, `done`, `dispatch` and `help`. |
| `/claims [status\|on\|off]` | Shows or saves whether repository reviews must tag their claims with evidence. |
| `/quorum [status\|on\|off\|voters <2..8>\|models <a,b>\|run]` | Sets up answers from several models. `run` applies it to your next prompt and needs `on` first. |
| `/moa <prompt>` | Runs one prompt through the default Mixture of Agents preset, then restores your model. |
| `/swarm [status\|plan [mode]\|run [passes] [mode]\|cancel\|artifact]` (alias: `/swarms`) | `plan` only prints a plan. `run` applies a swarm to your next prompt, in `concurrent`, `sequential` or `graph` mode. |
| `/handoff <platform>` | Writes a handoff request for this session to `handoff_requests` in the home directory. The platform needs a home channel. |
| `/sethome [status\|<text>\|clear]` (alias: `/set-home`) | Shows, saves or clears the home marker that `/handoff` uses. |

### Automation and operations

| Command | Description |
|---------|-------------|
| `/cron` | Only prints the schedule directory and the number of jobs. |
| `/blueprint [name] [slot=value...]` (alias: `/bp`) | Lists automation blueprints, prints one or schedules it with the values you give. |
| `/suggestions [accept <n>\|dismiss <n>\|catalog\|clear]` (alias: `/suggest`) | Lists suggested automations, accepts or dismisses one, or clears the list. |
| `/triage [status\|list\|eval <source> <payload>\|queue <source> <payload>]` | Scores or queues an outside event. `feedback <source> <outcome> <payload>` records how it went. |
| `/subconscious [status\|add <prompt>\|approve <id>\|reject <id>\|run [n]\|clear]` | Manages a queue of background prompts that need approval. `run --dry-run` shows what would run, and `profile` shows or sets the profile. |
| `/mission [status\|init\|recover\|replay [limit]\|enqueue ...\|trading ...]` | Shows and manages the mission board and its event log. |
| `/ops [status\|help\|<control>]` | Prints the operator status. Controls such as `model`, `mouse`, `budget`, `tool-profile`, `skills-tier` and `gate` change or check one area. |
| `/evolve [status\|run\|recommend]` | Runs or prints the self-evolution checks. It needs a source checkout. |
| `/autopilot [status\|run\|recommend\|apply\|profile\|mode\|clear]` (alias: `/pilot`) | Runs performance checks and prints or applies the result. It needs a source checkout. |
| `/eval [status\|run\|latest]` | Scores up to 25 saved sessions and prints the report. |
| `/qos [status\|health\|autotune [plan\|apply]]` | Prints provider routing health. `autotune plan` prints tuning values and `autotune apply` saves them. |
| `/dashboard [status\|on\|off\|url] [host] [port]` | Prints the dashboard address, or saves whether it is on and where it listens. It does not start or stop a running process. |
| `/platforms` (alias: `/gateway`) | Lists the configured messaging platforms. |
| `/platform [list\|pause <name>\|resume <name>]` | Lists platforms. `pause` and `resume` only print advice. |
| `/integrations [status\|all\|auth\|providers\|gateway\|memory\|repair\|snapshot]` | Prints the state of each integration. `repair` only prints steps and `snapshot` writes a file. |
| `/approve [list\|<device-id>\|all]` | Lists devices waiting to pair, or approves them. |
| `/deny [list\|<device-id>\|pending]` | Lists devices waiting to pair, or refuses them. |
| `/mute` | Only prints that muting works in chats. |
| `/boot [quick\|profile [status\|list\|dev\|standard\|prod\|clear]]` | Prints start-up checks, or shows and sets how strictly they count warnings. |

### Info

| Command | Description |
|---------|-------------|
| `/help` | Lists the commands. |
| `/commands [term]` | Lists the commands by category, filtered by a term if you give one. |
| `/status` (aliases: `/agent`, `/busy`) | Prints the session status, including the model and message count. |
| `/usage` (alias: `/credits`) | Prints message counts and estimated tokens for this session, with the last known Nous credit figures. |
| `/billing [status\|portal\|limit\|step-up]` | Prints Nous billing details or asks for billing permission. `charge`, `charge-status` and `auto-reload` manage payments, and those that spend money need `--confirm`. |
| `/gquota` | Prints whether Gemini credentials are set up. It does not fetch your quota. |
| `/insights` | Prints message counts for this session. |
| `/about` | Prints the version, build and enabled features. |
| `/version` (alias: `/v`) | Prints the version. |
| `/update` | Checks for a newer version. It does not install it. |
| `/telemetry [status\|lane]` | Prints a snapshot of session, provider and check status. |
| `/harness [section] [json] [repo-path]` | Prints a report on skills, proof, objectives, onboarding and other areas. |
| `/journey [status\|graph\|ledger\|tail\|walkthrough\|timetravel]` (aliases: `/learning`, `/memory-graph`) | Prints a timeline of learning events and snapshots. |
| `/studio replay [status\|verify [path]\|diff <a.json> <b.json>]` | Prints the replay log status, checks a log or compares 2 exports. |
| `/walkthrough [status\|start [quick\|full]\|next\|done <step-id>\|reset\|insights]` (alias: `/onboard`) | Guides you through setup and records your progress. |
| `/runbook [list\|show <name>]` (alias: `/rb`) | Prints troubleshooting guides. |
| `/log` | Lists the 12 most recent log files. |
| `/debug-dump` (alias: `/debug`) | Saves a session snapshot on this computer and prints its location. It does not upload anything. |
| `/dump-format` | Prints the format of a session snapshot. |
| `/feedback <note>` | Adds a note to `logs/feedback.ndjson` in the home directory. It does not send it. |

### Exit

| Command | Description |
|---------|-------------|
| `/quit` (alias: `/exit`) | Closes the interactive screen. |

### Dynamic CLI slash commands

| Command | Description |
|---------|-------------|
| `/<skill-name> [text]` | Loads an installed skill and sends your text with it. |
| `/<bundle-name> [text]` | Loads every skill in a bundle. |

A built-in command wins over a skill of the same name.

### Quick Commands

A quick command gives a short name to a shell command or to another slash command. Add yours to `~/.reformed-agent/config.yaml`:

```yaml
quick_commands:
  disk:
    type: exec
    command: df -h
  deploy:
    type: exec
    command: scripts/deploy.sh
    timeout_secs: 120
  recent:
    type: alias
    target: /recap 10
```

Then type `/disk`, `/deploy` or `/recent`.

- Write each name in lower case with underscores. `/my-task` and `/my_task` both find `my_task`.
- `exec` runs the command with `sh` and prints its output. It ignores extra words and stops after 30 seconds unless you set `timeout_secs`.
- `alias` runs the target in the command line, with any extra words added to the end. In chats it replies with text about the target and does not run it, so use `exec` there.
- A quick command replaces a built-in command of the same name.

A plain string is not a valid quick command. Put a long prompt that you reuse in a skill.

### Custom model aliases

There is no separate setting for model aliases. In the command line, use a quick command that points at `/model`:

```yaml
quick_commands:
  fav:
    type: alias
    target: /model anthropic:claude-sonnet-4-6
```

Then type `/fav`. The switch is saved as your default model, as it is when you type `/model` yourself.

### Alias Resolution

Commands do not support prefix matching, so `/h` does not run `/help`. As you type, the menu suggests matching commands. Press Tab to accept the highlighted one, then Enter to run it.

The command line looks for a quick command first, then a built-in command or alias, then an installed skill or bundle.

## Messaging slash commands

The messaging gateway supports the following built-in commands in chats on the platforms that can receive messages, such as Telegram, DingTalk, Weixin and WeCom Callback:

| Command | Description |
|---------|-------------|
| `/start` | Accepts the start message that some chat apps send. It does not reply. |
| `/new` | Starts a new conversation. |
| `/reset` (alias: `/clear`) | Clears the conversation. It does the same as `/new`. |
| `/topic [help\|off\|<session-id>]` | Prints how Telegram topics work, or loads a previous session into this one. `off` only prints a note. |
| `/model <name> [--session\|--global] [--provider <name>] [--refresh]` | Switches model. The switch is saved as the default unless you add `--session` or turn off `model_switch.persist_switch_by_default`. |
| `/provider <name>` | Switches provider for this chat. |
| `/profile <name>` | Applies a profile's model, provider, personality and home directory to this chat. |
| `/personality <name>` (alias: `/persona`) | Sets the personality for this chat. |
| `/fast [fast\|off]` | Turns priority processing on or off for this chat. With no argument it turns it on. |
| `/reasoning` (alias: `/think`) | Toggles the reasoning setting that `/status` shows. |
| `/verbose` | Moves tool progress messages to the next setting: off, new, all, then verbose. It works only when `display.tool_progress_command` is `true`. |
| `/yolo` | Turns automatic approval on or off for this chat. Only an admin can turn it on, and only in a direct message. |
| `/approve [user-id]` | Approves the command that is waiting in this chat, once, and runs it. With a user ID, an admin lets that person send direct messages. |
| `/deny [user-id]` | Refuses the command that is waiting in this chat. With a user ID, an admin removes that person's access to direct messages. |
| `/retry` | Runs the last message again. |
| `/undo` | Removes the last turn from the conversation. |
| `/rollback [steps]` | Removes the last messages from the conversation (default 2). It does not change your files. |
| `/compress` | Shortens a conversation of more than 24 messages. It keeps recent messages and lists key points from the rest. |
| `/stop` (alias: `/cancel`) | Interrupts the running turn and marks running background tasks as cancelled. |
| `/background <prompt>` (alias: `/bg`) | Runs a prompt in the background and replies here when it finishes. `list` and `status <task-id>` show tasks, and `cancel <task-id>` marks one as cancelled. |
| `/btw <prompt>` | Asks a side question in the background, using this conversation as context. |
| `/queue <prompt>` (alias: `/q`) | Holds a prompt until the running turn ends. If nothing is running, it asks you to send the prompt normally. |
| `/steer <prompt>` | Passes an instruction to the running turn, or queues it if the turn cannot take it. |
| `/agents` (alias: `/tasks`) | Only prints a pointer to `/background list`. |
| `/learn <text>` | Asks the agent to write a skill from your text. |
| `/title [title]` | Shows or sets the session title. In a Discord thread it also renames the thread. |
| `/sessions [<id>\|search <query>]` | Lists or searches your sessions, or copies the messages from one into this chat. |
| `/resume` | Only prints a note about resuming. Use `/sessions <id>` to load a session. |
| `/branch [name]` | Shows or sets the branch label that `/status` shows. |
| `/sethome <path>` | Sets the home directory for this chat. The directory must exist on the gateway's computer. |
| `/tools [list [filter]\|enable <name>\|disable <name>]` | Only prints a reply. It does not list the tools or change them. |
| `/reload_mcp` (alias: `/mcp_reload`) | Raises the MCP generation number that `/status` shows. |
| `/reload_skills` | Scans for installed skills again and tells the agent on the next turn. |
| `/mute [duration]` | Ignores ordinary messages in this chat for a time such as `30m`, `2h` or `1d`. With no argument it mutes the chat, or lifts the mute that is on. |
| `/voice` | Only prints a note about voice routes. |
| `/status` | Shows the settings, message count and running tasks for this chat. |
| `/usage` (alias: `/cost`) | Shows message counts and estimated tokens for this chat. |
| `/budget [amount]` | Shows or records a budget figure for this chat. |
| `/insights` | Only prints a note. |
| `/update` | Only prints an update notice. It does not check for a new version or install one. |
| `/version` | Shows the version. |
| `/help` (alias: `/commands`) | Lists the commands. |
| `/<skill-name> [text]` | Loads an installed skill and sends your text with it. |

## Notes

- In chats, commands ignore case and treat `-` and `_` as the same, so `/reload-skills` works too. They also accept a bot name at the end, as in `/status@MyBot`.
- The command line accepts no input whilst a turn is running. Press Ctrl+C to stop the turn and close the screen.
- In chats, most commands run straight away, even whilst the agent is working. `/compress` declines whilst a turn is running, so send it again after the turn ends.
- Commands still work in a muted chat.
- A platform can limit commands to the people on its allowlist with `slash_requires_allowlist`.
- `/queue`, `/steer`, `/branch`, `/sethome`, `/approve`, `/deny`, `/agents`, `/tasks`, `/topic`, `/title`, `/tools` and `/learn` do different things in the command line and in chats.
- To see the commands you can run from your shell instead, read the [CLI Commands Reference](/reference/cli-commands).
