---
sidebar_position: 8
sidebar_label: "Undo and rollback"
title: "Undo and rollback"
description: "Undo turns, save and reload conversations, and undo file changes with Git"
---

# Undo and rollback

`/undo` and `/rollback` change the conversation only. **Reformed Agent keeps no copy of your files before it edits or deletes them, so neither command can bring a file back.** Use Git for that.

## Undo file changes with Git

Work in a Git repository and commit before you ask for a large change. Git can then show and undo what the agent did:

```bash
git status                        # files that changed
git diff HEAD                     # what changed since the last commit
git restore --staged --worktree path/to/file  # put one file back
git restore --staged --worktree .             # put back every tracked file under this folder
```

- `git restore` also discards your own uncommitted edits to those files, and Git cannot bring them back. Read the diff first.
- Git does not track new files until you add them. `git clean -n` lists the ones it would delete, and `git clean -f` deletes them for good.
- Files outside the repository, and files Git ignores, are not covered. Back them up yourself.

The commands in the next 2 sections are for the terminal chat that `reformed` opens. [Other interfaces](#other-interfaces) have fewer.

## Undo turns

| Command | What it does |
|---------|--------------|
| `/undo [N]` | Removes your last N turns (default 1) and puts the prompt back in the composer. |
| `/rollback undo [N]` | Removes the last N turns. |
| `/retry` | Sends your last message again and drops what followed it. |

## Save and reload a conversation

| Command | What it does |
|---------|--------------|
| `/snapshot save [name] [--force]` | Saves the conversation. If the name is in use, nothing is saved. Add `--force` to replace it. |
| `/snapshot list` | Lists up to 20 saved conversations. |
| `/rollback latest` | Replaces the current conversation with the newest one saved. |
| `/rollback load <name>` | Replaces the current conversation with the one you name. |

`/rollback latest` and `/rollback load` open the saved conversation as a copy with a new session ID and save it at once. The conversation you were in and the saved one are not overwritten.

The [slash command reference](../reference/slash-commands.md) lists every command.

## Other interfaces

- **The Node.js interface in `ui-tui`:** `/undo` removes the last exchange. `/rollback` does not work there.
- **Chat apps:** `/undo` removes the last exchange and `/retry` sends your last message again. `/rollback [steps]` removes the last messages from the conversation (default 2).

## Settings from another agent

Hermes Agent can save files before it changes them. Its `checkpoints` settings, `--checkpoints` option and `hermes checkpoints` command do not exist here. A `checkpoints` section copied into your `config.yaml` has no effect.
