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

Type `/` to open the completion menu. Type command names in lower case. You can also run a single command without opening the screen, for example `reformed chat --query "/status"`. There, only commands that show information run: `/about`, `/approvals`, `/bundles`, `/commands`, `/config`, `/context`, `/cron`, `/diff`, `/help`, `/log`, `/mcp`, `/memory`, `/platforms`, `/plugins`, `/policy`, `/profile`, `/provider`, `/skills`, `/status`, `/tools`, `/toolsets`, `/usage`, `/version` and `/worktree`. Only `/diff` and `/worktree prune` take options. `/init` and installed skills work too. The other built-in commands, and quick commands that run a program, stop with an error. An alias works if its target does.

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
| `/compress [topic]` (alias: `/compact`) | Compresses earlier turns, with an optional topic to favour. `/compress rules [status\|recommend\|autotune\|apply\|set <user\|project> <key> <value>\|clear <user\|project>]` manages how much of long replies and tool output the screen shows. |
| `/autocompact [status\|now\|governance [off\|advisory\|enforce]]` (alias: `/autocompress`) | Shows whether automatic compression is on or paused, compresses now or sets the governance mode. |
| `/title [name]` (alias: `/topic`) | Shows or saves the title of this session. The session needs at least 1 saved message. |
| `/branch [label]` (alias: `/fork`) | Saves a branch checkpoint of the session. `/branch list` and `/branch diff <left> [right]` show saved branches. `/branch merge <source> [target]` replaces the current conversation with the merged messages. |
| `/timetravel [list\|latest\|goto <snapshot>\|undo [n]\|branch [label]]` (alias: `/tt`) | Lists session snapshots, undoes turns or saves a branch. `latest` and `goto` replace the current conversation with a snapshot. |
| `/snapshot [list\|save [name] [--force]]` (alias: `/snap`) | Lists up to 20 session snapshots or saves one. Any other word is taken as a name to save under. If the name is in use, nothing is saved. Add `--force` to replace it. |
| `/rollback [list\|undo [n]\|latest\|load <name>]` | Lists session snapshots or undoes turns. `latest` and `load` replace the current conversation with a snapshot. It does not change your files. |
| `/save [name] [--force]` | Saves the session to disk. If the name is in use, nothing is saved. Add `--force` to replace it. |
| `/load [name]` | Replaces the current conversation with the messages, model and personality from a saved session, and gives it a new session ID, so your earlier conversation is not overwritten. Without a name it lists saved sessions. |
| `/resume [name]` | Resumes the latest saved session, or the named one, under its own ID. A copy that you saved under a name gets a new ID, so the original is not overwritten. |
| `/sessions [name\|doctor]` (aliases: `/session`, `/switch`) | Lists saved sessions, resumes one by name or checks the saved files for faults. |
| `/backup <snapshot\|storage\|export\|import>` | Manages state snapshots, prints storage use and moves profiles to and from files. `/backup snapshot restore <id>` replaces the current state, so run `/backup snapshot create` first. Stop the gateway before you restore and restart Reformed Agent afterwards. `create` keeps only the newest 20 snapshots. |
| `/steer [text\|clear]` | Shows, sets or clears an instruction that is added to later turns. Whilst a reply runs, `/steer <text>` redirects that reply instead. |
| `/experiment [text\|clear]` | Works like `/steer`, but labels the instruction as an experiment. |
| `/stop` | Stops the running reply or tool as `Ctrl+C` does and keeps the chat open. |
| `/copy` | Copies the latest reply to the clipboard. Over SSH it goes to the clipboard of the computer you are sitting at, if your terminal allows programs to set it (OSC 52). |
| `/paste [show]` | Saves the clipboard text to a file and prints a preview. It does not attach images. |
| `/image [<path> [<question>]\|clear]` | Sends a picture with your question, or adds the picture to your next prompt. `clear` removes it. |
| `/prompt [text]` (alias: `/compose`) | Opens your editor on the whole terminal, with any text you give, and sends the saved text as the next turn. In the full screen, a saved command waits in the input box for `Enter`. |
| `/ask <question> \| <option> \| <option>` (alias: `/question`) | Opens a picker with the options you give. Write `label::detail` to add detail to an option. |

`/reset` and `/branch merge` keep the current session ID, so the next save overwrites the conversation you were in. To keep that conversation, run `/save <name>` first.

### Configuration

| Command | Description |
|---------|-------------|
| `/config [get <key>\|set <key> <value>]` | Prints the configuration or one value. Keys and header values show as `***`. `set` accepts `model`, `personality` and `max_turns`, and lasts until you quit or use `/reload`. |
| `/model [name\|provider:model]` | Opens the model picker, or switches model and saves it as the default. A name without a provider keeps the current one. See [Which provider a model name uses](https://github.com/yungSNAT/reformed-agent/blob/main/website/docs/user-guide/configuring-models.md#which-provider-a-model-name-uses). Other forms are `failover`, `backend`, `harness`, `refresh`, `explain` and `why-not`. |
| `/provider` | Prints the current model and the providers that have models. |
| `/auth [status\|verify\|refresh]` | Prints, checks or refreshes the sign-in for the current provider. |
| `/codex-runtime [auto\|codex_app_server]` (alias: `/codex_runtime`) | Shows or saves the runtime for OpenAI and Codex models. A change applies from the next session. |
| `/personality [list\|<name>]` | Opens a picker, or sets how the agent talks. Use a name from the list, a file in `personalities`, your own words or `none`. |
| `/profile` (alias: `/whoami`) | Prints the profile name, home directory and session ID. |
| `/fast` | Shows the service tier that requests ask for. To ask for priority processing, set `agent.service_tier` to `priority` in `config.yaml`, then use `/reload`. Some providers refuse it, and it can cost more. |
| `/voice` | Only prints a note about voice mode. |
| `/verbose` | Shows whether detailed logging is on. `reformed -v` turns it on. |
| `/reasoning [status\|toggle\|on\|off\|full\|clamp\|set <level>]` | Shows or hides reasoning, or sets the effort to `none`, `minimal`, `low`, `medium`, `high`, `xhigh` or `auto`. `none` turns reasoning off where the model allows it. With no argument it toggles the display. |
| `/timestamps [on\|off\|toggle\|status]` (alias: `/ts`) | Turns transcript times on or off and saves the choice. |
| `/skin [<name>\|set <name>]` (alias: `/skins`) | Opens a picker, or switches the theme for this session. |
| `/battery [on\|off\|status]` | Shows or hides the battery level in the status bar and saves the choice. With no argument it toggles. |
| `/mouse [on\|off\|toggle\|status]` | Turns mouse scrolling on or off for this session. |
| `/redraw` | Clears the screen and draws it again. |
| `/pet [status\|on\|off\|toggle\|list\|set <species>]` | Controls the animated companion. It also accepts `wake`, `sleep`, `tuck`, `mood <mood>`, `dock <left\|right>` and `speed <ms>`. |
| `/hatch <description>` (alias: `/generate-pet`) | Turns the companion on, picks its species and mood from your words and adds a design note to the next turn. |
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
| `/skills [subcommand]` (aliases: `/skill`, `/curator`) | Lists installed skills. Subcommands include `browse`, `search`, `inspect`, `install`, `uninstall`, `check` and `update`. `update` only lists updates unless you add `--apply` or `--force`, and keeps skills you have edited unless you add `--force`. `uninstall` and `reset` delete nothing unless you add `--yes`. |
| `/bundles` | Lists skill bundles, which load several skills at once. |
| `/learn <text>` | Records a lesson in the learning ledger and adds it to the next turn. |
| `/refine [focus]` | Reviews this conversation in the background and saves lessons to memory and skills. |
| `/memory [status\|pending]` | Only prints the memory status. |
| `/plugins` | Lists plugins and their status. |
| `/mcp` | Lists the configured MCP servers. |
| `/reload [mcp\|skills]` | Reads the environment file and configuration again. `mcp` refreshes the list of registered tools, and only a restart of the CLI reconnects MCP servers. `skills` scans for installed skills again and tells the agent on the next turn. |
| `/browser [status\|connect [url]\|launch [port]\|disconnect]` | Manages the connection to a local Chromium-based browser and saves its address. |
| `/disk-cleanup [status\|dry-run\|quick\|deep]` | Manages temporary files. `dry-run` shows which files would go. `quick` and `deep` delete at once without asking, and `deep` then lists items to review by hand. `track <path> <category>` marks a path for clean-up, and the next `quick` or `deep` deletes a path tracked as `test` whatever its age. `forget <path>` removes the mark. |
| `/init [notes]` | Asks the agent to write or update `AGENTS.md` from a scan of the project. |
| `/diff [staged\|all] [--stat] [path...]` | Prints the git changes in the working directory. |
| `/worktree [new [name]\|list\|prune [--dry-run]]` | Shows whether the session is in a [git worktree](../user-guide/git-worktrees.md#using-worktree-in-a-session) that the program made. `new` creates one and prints the command that continues the conversation there. `prune` removes those that are clean and merged. |
| `/lsp [status]` | Prints the code index and LSP context settings. |
| `/graph [status\|embeddings\|repo [path] [--max-files N]]` | Prints the memory graph, embedding or repository graph status. |
| `/heatmap [repo-path]` | Prints which files in a repository the recorded evidence covers. |
| `/specpatch <verify> \| <candidate> \| <candidate>` | Runs each candidate command and then the verify command. It stops at the first candidate that passes. Changes from failed candidates stay in place, so commit your work first. Commands run with `bash`. Put quotes around a command that contains a vertical bar. The outer quotes are removed, so a program path with spaces needs a second pair. |

### Planning and background work

| Command | Description |
|---------|-------------|
| `/background <prompt>` (aliases: `/bg`, `/scheduler`) | Runs a prompt as a separate background job. Use `status`, `list`, `tail [job-id] [N]` or `stop [job-id]` to manage jobs. `event <source> <payload>` does the same as `/triage queue`. Jobs stop when you close the program. `stop` ends the job and, on Windows, the programs it started. |
| `/queue <prompt>` (alias: `/q`) | Starts a background job, as `/background` does. `/queue status` lists the jobs. |
| `/clear-queue` | Stops running jobs and removes all background job records except cancelled ones. A job that cannot be stopped is kept. |
| `/btw <question>` | Asks a side question in a background job. The job does not see this conversation. |
| `/review [instructions]` | Starts a background review of the recent work in this conversation. |
| `/plan <task>` | Starts a planning job in the background. `status` and `list` print job counts and settings. `clear` does the same as `/clear-queue`, so it affects every background job. `caps` and `depth` show or set planning options. |
| `/agents [list\|status\|pause\|resume\|doctor]` | `/agents` or `/agents list` opens a list of this chat's subagents: the running ones, then those that ended last, up to 20. It also opens whilst a reply runs. You can only look at it, and `Esc` closes it. `status` prints background jobs. `pause` and `resume` stop and allow the start of new subagents. `doctor` checks the background job records. |
| `/objective [text]` (alias: `/goal`) | Shows or sets the session's objective. Subcommands include `status`, `verify`, `plan`, `constraints`, `wait`, `unwait`, `lifecycle`, `ledger` and `clear`. |
| `/subgoal [show\|<text>\|complete <n>\|impossible <n>\|undo <n>\|remove <n>\|clear]` | Manages a checklist for this session. |
| `/kanban [subcommand]` (alias: `/tasks`) | Manages the task board. Subcommands include `status`, `boards`, `use`, `add`, `move`, `claim`, `block`, `done`, `dispatch` and `help`. |
| `/claims [status\|on\|off]` | Shows or saves whether repository reviews must tag their claims with evidence. |
| `/quorum [status\|on\|off\|voters <2..8>\|models <a,b>\|run]` | Sets up answers from several models. A name without a provider keeps the current one. `run` applies it to your next prompt and needs `on` first. |
| `/moa <prompt>` | Runs one prompt through the default Mixture of Agents preset, then restores your model. |
| `/swarm [status\|on\|off\|plan [mode]\|run [passes]\|cancel\|artifact]` (alias: `/swarms`) | `plan` only prints a plan. `run` applies several models to your next prompt, as `/quorum run` does, and needs `/swarm on` first. |
| `/sethome [status\|<text>\|clear]` (alias: `/set-home`) | Shows, saves or clears a home marker. Nothing uses the marker yet. |

### Automation and operations

| Command | Description |
|---------|-------------|
| `/cron` | Lists the scheduled jobs. To change them, use `reformed cron` in your shell. |
| `/blueprint [name] [slot=value...]` (alias: `/bp`) | Lists automation blueprints, prints one or schedules it with the values you give. |
| `/suggestions [accept <n>\|dismiss <n>\|catalog\|clear]` (alias: `/suggest`) | Lists suggested automations, accepts or dismisses one, or clears the records of accepted ones. |
| `/triage [status\|list\|eval <source> <payload>\|queue <source> <payload>]` | Scores an outside event. `eval` only prints the score. `queue` holds a medium or high score in `/subconscious` until you approve it. Read the text before you approve it. A low score starts nothing. `feedback <source> <outcome> <payload>` records how it went. |
| `/subconscious [status\|add <prompt>\|approve <id>\|reject <id>\|run [n\|id]\|clear]` | Manages a queue of background prompts. Prompts that match a short list of risky words wait for `approve`. `run [n]` starts up to n of the others without asking (default 1, at most 8), and `run <id>` starts only that one. `run --dry-run` shows what would run. `profile` shows or sets which risk levels can run, and the default profile blocks high-risk prompts even after approval. To run one of those, use `run <id> profile=dev`. |
| `/mission [status\|init\|recover\|replay [limit]\|enqueue ...\|trading ...]` | Shows and manages the mission board and its event log. `init` writes any missing mission files and keeps the rest. `init --force` resets them all, which clears the event queue, the trading settings, the objective and quorum settings and the lessons that `/learn` recorded. |
| `/ops [status\|help\|<control>]` | Prints the operator status. Controls such as `model`, `mouse`, `budget`, `tool-profile`, `skills-tier` and `gate` change or check one area. |
| `/evolve [status\|run\|recommend]` | Runs or prints the self-evolution checks. It needs a source checkout. |
| `/autopilot [status\|run\|recommend\|apply\|profile\|mode\|clear]` (alias: `/pilot`) | Runs performance checks and prints or applies the result. It needs a source checkout. |
| `/eval [status\|run\|latest]` | Scores up to 25 saved sessions and prints the report. |
| `/qos [status\|health\|autotune [plan\|apply]]` | Prints provider routing health. `autotune plan` prints tuning values and `autotune apply` saves them. |
| `/dashboard [status\|on\|off\|url] [host] [port]` | Prints the API server's address, or saves whether the API server is on and where it listens. It does not start or stop a running process, and it does not open the web dashboard. For that, run `reformed dashboard` in a shell. |
| `/platforms` (alias: `/gateway`) | Lists the configured messaging platforms. |
| `/platform [list]` | Lists the gateway platforms and whether each is set up. |
| `/integrations [status\|all\|auth\|providers\|gateway\|memory\|repair\|snapshot]` | Prints the state of each integration. `repair` only prints steps and `snapshot` writes a file. |
| `/approve [list\|<device-id>\|all]` | Lists devices waiting to pair, or approves them. |
| `/deny [list\|<device-id>\|pending]` | Lists all devices with their pairing status. `<device-id>` revokes that device, even if it is already approved. `pending` deletes every waiting request. |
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
| `/log` | Lists the 12 newest log files. |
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
- `alias` runs the target, with any extra words added to the end.
- Avoid the names of built-in commands. A quick command replaces most built-in commands of the same name, but the interactive screen handles `/quit`, `/exit`, `/ask`, `/question`, `/timestamps`, `/ts`, `/toolcards export` and commands that open a picker first.
- In chats, leave out the bot name. `/disk@MyBot` does not find the quick command `disk`.

A plain string is not a valid quick command. Put a long prompt that you reuse in a skill.

### Custom model aliases

There is no separate setting for model aliases. Use a quick command that points at `/model`:

```yaml
quick_commands:
  fav:
    type: alias
    target: /model anthropic:claude-sonnet-4-6
```

Then type `/fav`. The switch is saved as your default model, as it is when you type `/model` yourself.

### Alias Resolution

Commands do not support prefix matching, so `/h` does not run `/help`. As you type, the menu suggests matching commands. Press Tab to accept the highlighted one, then Enter to run it.

Apart from the commands that the interactive screen handles itself, the command line looks for a quick command first, then a built-in command or alias, then an installed skill or bundle.

## Messaging slash commands

The messaging gateway supports the following built-in commands in chats on the platforms that can receive messages, such as Telegram, DingTalk, Weixin and WeCom Callback:

| Command | Description |
|---------|-------------|
| `/start` | Accepts the start message that some chat apps send. It does not reply. |
| `/new` | Starts a new conversation. |
| `/reset` (alias: `/clear`) | Clears the conversation. It does the same as `/new`. |
| `/topic [help\|off\|<session-id>]` | Prints how Telegram topics work, or replaces this chat's conversation and title with those of a previous session. `off` only prints a note. |
| `/model <name> [--session\|--global] [--provider <name>] [--refresh]` | Switches model. The switch is saved as the default unless you add `--session` or turn off `model_switch.persist_switch_by_default`. |
| `/provider <name>` | Switches provider for this chat. |
| `/profile <name>` | Applies a profile's model, provider, personality and home directory to this chat. |
| `/personality <name>` (alias: `/persona`) | Sets the personality for this chat. |
| `/fast [fast\|off]` | Turns priority processing on or off for this chat. With no argument it turns it on. |
| `/reasoning` (alias: `/think`) | Toggles the reasoning setting that `/status` shows. |
| `/verbose` | Moves tool progress messages to the next setting: off, new, all, then verbose. It works only when `display.tool_progress_command` is `true`. |
| `/yolo` | Turns automatic approval on or off for this chat. Only an admin can turn it on, and only in a direct message. |
| `/approve [user-id]` | Approves your command that is waiting in this chat, once, and runs it. Command approval works only on Telegram, and only for the person whose request is waiting. With a user ID, an admin lets that person send direct messages. |
| `/deny [user-id]` | Refuses your command that is waiting in this chat, with the same limits as `/approve`. With a user ID, an admin removes that person's access to direct messages. |
| `/retry` | Runs the last message again. |
| `/undo` | Removes the last turn from the conversation. |
| `/rollback [steps]` | Removes the last messages from the conversation (default 2). It does not change your files. |
| `/compress` | Shortens a conversation of more than 24 messages. It keeps recent messages and short extracts from up to 6 older ones, and drops the rest. |
| `/stop` (alias: `/cancel`) | Interrupts the running turn and this chat's running background tasks. For a custom message handler registered without an interruption control, cancellation suppresses its eventual reply whilst the handler finishes and frees its task slot. |
| `/background <prompt>` (alias: `/bg`) | Runs a prompt in the background and replies here when it finishes. `list` and `status <task-id>` show this chat's tasks until 1 hour after they finish, and `cancel <task-id>` stops one, which then posts no answer (a custom message handler without an interruption control still finishes before freeing its task slot). People in one group share its tasks, except in Slack channels, where each person has their own. At most 8 tasks run at once across all chats, including those that `/btw` starts and cancelled tasks that have not stopped yet. At the limit, a new task does not start and a reply says what to do next. |
| `/btw <prompt>` | Asks a side question in the background, using this conversation as context. |
| `/queue <prompt>` (alias: `/q`) | Holds a prompt until the running turn ends. If nothing is running, it asks you to send the prompt normally. |
| `/steer <prompt>` | Passes an instruction to the running turn, or queues it if the turn cannot take it. |
| `/agents` (alias: `/tasks`) | Only prints a pointer to `/background list`. |
| `/learn <text>` | Asks the agent to write a skill from your text. |
| `/title [title]` | Shows or sets the session title. |
| `/sessions [<id>\|search <query>]` | Lists or searches your sessions, or replaces this chat's conversation and title with those of the session you name. |
| `/resume` | Only prints a note about resuming. Use `/sessions <id>` to load a session. |
| `/branch [name]` | Shows or sets the branch label that `/status` shows. |
| `/tools [list [filter]\|enable <name>\|disable <name>]` | Only prints a reply. It does not list the tools or change them. |
| `/reload <mcp\|skills>` | `mcp` raises the MCP generation number that `/status` shows, but chats do not connect to MCP servers. `skills` scans for installed skills again and tells the agent on the next turn. |
| `/mute [duration]` | Ignores ordinary messages in this chat for a time such as `30m`, `2h` or `1d`. With no argument it mutes the chat, or lifts the mute that is on. |
| `/voice` | Only prints a note about voice routes. |
| `/status` | Shows the settings and message count for this chat, and the number of its running background tasks. |
| `/usage` (alias: `/cost`) | Shows message counts and estimated tokens for this chat. |
| `/budget [amount]` | Shows or records a budget figure for this chat. |
| `/insights` | Only prints a note. |
| `/update` | Only prints an update notice. It does not check for a new version or install one. |
| `/version` | Shows the version. |
| `/help` (alias: `/commands`) | Lists the commands. |
| `/<skill-name> [text]` | Loads an installed skill and sends your text with it. |

## Notes

- In chats, commands ignore case. They also accept a bot name at the end, as in `/status@MyBot`.
- Whilst a turn is running, the command line queues plain messages, accepts `/steer <text>` and `/stop` and opens the `/agents` list, but refuses other commands. Press Ctrl+C or send `/stop` to stop the turn. The chat stays open. Ctrl+C also stops a reply that a slash command such as `/retry` or `/moa` started. Other keys are handled after that command ends.
- In chats, most commands run straight away, even whilst the agent is working. `/compress` declines whilst a turn is running, so send it again after the turn ends.
- Commands still work in a muted chat.
- A platform can limit commands to the people on its allowlist with `slash_requires_allowlist`.
- Commands that do different things in the command line and in chats include `/agents`, `/approve`, `/background`, `/branch`, `/btw`, `/deny`, `/fast`, `/learn`, `/mute`, `/profile`, `/provider`, `/queue`, `/reasoning`, `/resume`, `/rollback`, `/steer`, `/tasks`, `/title`, `/tools`, `/topic`, `/update` and `/verbose`.
- The command line has no `/handoff`, `/statusbar` or `/yolo`. If you type one of them, it tells you what to use instead. `/statusbar battery` still works and is the same as `/battery`.
- To see the commands you can run from your shell instead, read the [CLI Commands Reference](/reference/cli-commands).
