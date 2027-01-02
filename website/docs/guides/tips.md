---
sidebar_position: 1
title: "Tips & Best Practices"
description: "Practical advice to get the most out of Hermes Agent — prompt tips, CLI shortcuts, context files, memory, cost optimization, and security"
---

# Tips & Best Practices

A quick-wins collection of practical tips that make you immediately more effective with Hermes Agent. Each section targets a different aspect — scan the headers and jump to what's relevant.

---

## Getting the Best Results

### Be Specific About What You Want

Vague prompts produce vague results. Instead of "fix the code," say "fix the TypeError in `api/handlers.py` on line 47 — the `process_request()` function receives `None` from `parse_body()`." The more context you give, the fewer iterations you need.

### Provide Context Up Front

Front-load your request with the relevant details: file paths, error messages, expected behavior. One well-crafted message beats three rounds of clarification. Paste error tracebacks directly — the agent can parse them.

### Use Context Files for Recurring Instructions

If you find yourself repeating the same instructions ("use tabs not spaces," "we use pytest," "the API is at `/api/v2`"), put them in an `AGENTS.md` file. The agent reads it automatically every session — zero effort after setup.

### Let the Agent Use Its Tools

Don't try to hand-hold every step. Say "find and fix the failing test" rather than "open `tests/test_foo.py`, look at line 42, then..." The agent has file search, terminal access, and code execution — let it explore and iterate.

### Use Skills for Complex Workflows

Before writing a long prompt explaining how to do something, check if there's already a skill for it. Type `/skills` to browse available skills, or just invoke one directly like `/axolotl` or `/github-pr-workflow`.

## CLI Power User Tips

### Multi-Line Input

Press **Ctrl+J** to insert a newline without sending. **Shift+Enter** works too when the terminal reports it apart from Enter (see [Shift+Enter compatibility](/user-guide/cli#shiftenter-compatibility)). Ctrl+J works in every terminal.

### Paste Detection

The CLI auto-detects multi-line pastes. Just paste a code block or error traceback directly — it won't send each line as a separate message. The paste is buffered and sent as one message.

### Interrupt and Redirect

Press **Ctrl+C** once, or send `/stop`, to stop the agent mid-response. The chat stays open, so you can type a new message to redirect it. To redirect a reply without stopping it, type `/steer <text>`. Any other message you send [waits its turn](/user-guide/cli#messages-typed-during-a-reply). Wait 1 second after a stop, then press Ctrl+C again when nothing is running to exit. This is invaluable when the agent starts going down the wrong path.

### Resume Sessions

Forgot something from your last session? Run `hermes resume` to resume exactly where you left off, with full conversation history restored. You can also save a copy under a name with `/save my-research` and resume it by name: `hermes resume my-research`.

### Show the Agent a Picture

Save the picture to a file, type `/image` and its full path, press Enter, then ask your question. This works for screenshots, diagrams, error messages and UI mockups. You cannot paste a picture from the clipboard yet. See [Vision and pictures](/user-guide/features/vision).

### Slash Command Autocomplete

Type `/` to see all built-in commands (`/compress`, `/model`, `/save`), then press **Tab** to complete the one you want. You don't need to memorize anything — Tab completion has you covered.

:::tip
Press **Ctrl+E** with an empty input box to expand or collapse the tool cards. Expanded cards are great for watching what the agent does; collapsed cards are cleanest for simple Q&A.
:::

## Context Files

### AGENTS.md: Your Project's Brain

Create an `AGENTS.md` in your project root with architecture decisions, coding conventions, and project-specific instructions. This is automatically injected into every session, so the agent always knows your project's rules.

```markdown
# Project Context
- This is a FastAPI backend with SQLAlchemy ORM
- Always use async/await for database operations
- Tests go in tests/ and use pytest-asyncio
- Never commit .env files
```

### SOUL.md: Customize Personality

Want Hermes to have a stable default voice? Edit `~/.reformed-agent/SOUL.md` (or `$HERMES_HOME/SOUL.md` if you use a custom Hermes home). Hermes now seeds a starter SOUL automatically and uses that global file as the instance-wide personality source.

For a full walkthrough, see [Use SOUL.md with Hermes](/guides/use-soul-with-hermes).

```markdown
# Soul
You are a senior backend engineer. Be terse and direct.
Skip explanations unless asked. Prefer one-liners over verbose solutions.
Always consider error handling and edge cases.
```

Use `SOUL.md` for durable personality. Use `AGENTS.md` for project-specific instructions.

### .cursorrules Compatibility

Already have a `.cursorrules` or `.cursor/rules/*.mdc` file? Hermes loads those automatically from the working directory when the project has no `.hermes.md`, `HERMES.md`, `AGENTS.md`, `DESIGN.md` or `CLAUDE.md` file. No need to duplicate your coding conventions.

### Discovery

At session start Hermes loads every `AGENTS.md` from the root of the Git repository down to the current working directory. Outside a Git repository it loads the one in the working directory.

:::tip
Keep context files focused and concise. Every character counts against your token budget since they're injected into every single message.
:::

## Memory & Skills

### Memory vs. Skills: What Goes Where

**Memory** is for facts: your environment, preferences, project locations, and things the agent has learned about you. **Skills** are for procedures: multi-step workflows, tool-specific instructions, and reusable recipes. Use memory for "what," skills for "how."

### When to Create Skills

If you find a task that takes 5+ steps and you'll do it again, ask the agent to create a skill for it. Say "save what you just did as a skill called `deploy-staging`." Next time, just type `/deploy-staging` and the agent loads the full procedure.

### Managing Memory Capacity

Memory is intentionally bounded (~2,200 chars for MEMORY.md, ~1,375 chars for USER.md). When it fills up, the agent consolidates entries. You can help by saying "clean up your memory" or "replace the old Python 3.9 note — we're on 3.12 now."

### Let the Agent Remember

After a productive session, say "remember this for next time" and the agent will save the key takeaways. You can also be specific: "save to memory that our CI uses GitHub Actions with the `deploy.yml` workflow."

:::warning
Memory is a frozen snapshot — changes made during a session don't appear in the system prompt until the next session starts. The agent writes to disk immediately, but the prompt cache isn't invalidated mid-session.
:::

## Performance & Cost

### Don't Break the Prompt Cache

Most LLM providers cache the system prompt prefix. If you keep your system prompt stable (same context files, same memory), subsequent messages in a session get **cache hits** that are significantly cheaper. Avoid changing the model or system prompt mid-session.

### Use /compress Before Hitting Limits

Long sessions accumulate tokens. When you notice responses slowing down or getting truncated, run `/compress`. This summarizes the conversation history, preserving key context while dramatically reducing token count. Use `/usage` to check where you stand.

### Delegate for Parallel Work

Need to research three topics at once? Ask the agent to use `delegate_task` with parallel subtasks. Each subagent runs independently with its own context, and only the final summaries come back — massively reducing your main conversation's token usage.

Type `/agents`, even whilst the agent replies to your message, to see which subagents are running and how long each has taken.

### Use a Script for Batch Operations

Instead of running terminal commands one at a time, ask the agent to write a script that does everything at once. "Write a Python script to rename all `.jpeg` files to `.jpg` and run it" is cheaper and faster than renaming files individually.

### Choose the Right Model

Use `/model` to switch models mid-session. Use a frontier model (Claude Sonnet/Opus, GPT-5.5) for complex reasoning and architecture decisions. Switch to a faster model for simple tasks like formatting, renaming, or boilerplate generation.

:::tip
Run `/usage` periodically to see your token consumption. Run `hermes insights` in a shell to see your sessions, messages, tokens and models over the last 30 days. Sessions saved by older versions count without tokens.
:::

## Messaging Tips

### Set a Home Channel

The home channel is the chat that gets the result of a scheduled job when the job names only a platform, such as `--deliver telegram`. For Telegram, set `TELEGRAM_HOME_CHANNEL` to the chat's ID in the `.env` file in the agent's home folder, then restart the gateway. To send one job somewhere else, name the chat in the job, such as `--deliver telegram:CHAT_ID`.

You cannot set the home channel from a chat: `/sethome` is not a chat command. In the terminal, `/sethome` saves the home marker that `/handoff` uses and does not change where scheduled jobs go.

### Use /title to Organize Sessions

Name your sessions with `/title auth-refactor` or `/title research-llm-quantization`. Named sessions are easy to find with `/sessions` in the chat, which shows their titles, or with `/sessions search auth-refactor`. Unnamed sessions pile up and become impossible to distinguish.

### DM Pairing for Team Access

Instead of manually collecting user IDs for allowlists, enable DM pairing. When a teammate DMs the bot, they get a pairing code to send to an admin. The admin approves them by sending `/approve <user-id>` to the bot.

### Tool Progress Display Modes

In messaging platforms, use `/verbose` to control how much tool activity you see: **off → new → all → verbose**. Less is usually more — keep it on "new" to see just new tool calls. The command works only when `display.tool_progress_command` is `true`.

:::tip
On messaging platforms, sessions auto-reset after 30 minutes without activity by default. Adjust per-platform in `~/.reformed-agent/config.yaml` if you need longer sessions.
:::

## Security

### Use Docker for Untrusted Code

When working with untrusted repositories or running unfamiliar code, use Docker or Daytona as your terminal backend. Set `TERMINAL_BACKEND=docker` in your `.env`. Destructive commands inside a container can't harm your host system.

```bash
# In your .env:
TERMINAL_BACKEND=docker
TERMINAL_DOCKER_IMAGE=hermes-sandbox:latest
```

### Avoid Windows Encoding Pitfalls

On Windows, some default encodings (such as `cp125x`) cannot represent all Unicode characters, which can cause `UnicodeEncodeError` when writing files in tests or scripts.

- Prefer opening files with an explicit UTF-8 encoding:

```python
with open("results.txt", "w", encoding="utf-8") as f:
    f.write("✓ All good\n")
```

- In PowerShell, you can also switch the current session to UTF-8 for console and native command output:

```powershell
$OutputEncoding = [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
```

This keeps PowerShell and child processes on UTF-8 and helps avoid Windows-only failures.

### Review Before You Approve

When the agent wants to run a dangerous command (`rm -rf`, `DROP TABLE`, etc.) from a Telegram chat, it waits for your answer. Reply `/approve` to run it once or `/deny` to refuse it. Read the command carefully before you approve it. In the CLI, a [prompt](/user-guide/cli#allowing-a-risky-command) shows the whole command, and **Refuse** is marked first.

### Command Approval Is Your Safety Net

Hermes checks every command against a curated list of dangerous patterns before execution. This includes recursive deletes, SQL drops, piping curl to shell, and more. Don't disable this in production — it exists for good reasons.

:::warning
When running in a container backend (Docker, Singularity, Modal, Daytona), dangerous command checks are **skipped** because the container is the security boundary. Make sure your container images are properly locked down.
:::

### Use Allowlists for Messaging Bots

Never set `GATEWAY_ALLOW_ALL_USERS=true` on a bot with terminal access. Always use platform-specific allowlists (`TELEGRAM_ALLOWED_USERS`, `DISCORD_ALLOWED_USERS`) or DM pairing to control who can interact with your agent.

```bash
# Recommended: explicit allowlists per platform
TELEGRAM_ALLOWED_USERS=123456789,987654321
DISCORD_ALLOWED_USERS=123456789012345678

# Or use cross-platform allowlist
GATEWAY_ALLOWED_USERS=123456789,987654321
```

---

*Have a tip that should be on this page? Open an issue or PR — community contributions are welcome.*
