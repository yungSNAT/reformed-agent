---
title: "Hermes Agent — Configure, extend, or contribute to Hermes Agent"
sidebar_label: "Hermes Agent"
description: "Configure, extend, or contribute to Hermes Agent"
toc_max_heading_level: 2
---

{/* This page is auto-generated from the skill's SKILL.md by `cargo run -p hermes-parity-tools -- generate-skill-docs`. Edit the source SKILL.md, not this page. */}

# Hermes Agent

Configure, extend, or contribute to Hermes Agent.

## Skill metadata

| Field | Value |
|---|---|
| Source | Bundled — `reformed skills sync` copies it from a source checkout |
| Path | `skills/autonomous-ai-agents/hermes-agent` |
| Version | `2.2.0` |
| Author | Hermes Agent + Teknium |
| License | MIT |
| Platforms | linux, macos, windows |
| Tags | `hermes`, `setup`, `configuration`, `multi-agent`, `spawning`, `cli`, `gateway`, `development` |
| Related skills | [`claude-code`](/user-guide/skills/bundled/autonomous-ai-agents/autonomous-ai-agents-claude-code), [`codex`](/user-guide/skills/bundled/autonomous-ai-agents/autonomous-ai-agents-codex), [`opencode`](/user-guide/skills/bundled/autonomous-ai-agents/autonomous-ai-agents-opencode) |

## Reference: full SKILL.md

:::info
The following is the complete skill definition that Reformed Agent loads when this skill is triggered. This is what the agent sees as instructions when the skill is active.
:::

The commands, `~/.hermes` paths and Python below are the skill's own instructions, written for upstream Hermes Agent.

Hermes Agent is an open-source AI agent framework by Nous Research that runs in your terminal, messaging platforms, and IDEs. It belongs to the same category as Claude Code (Anthropic), Codex (OpenAI), and OpenClaw — autonomous coding and task-execution agents that use tool calling to interact with your system. Hermes works with any LLM provider (OpenRouter, Anthropic, OpenAI, DeepSeek, local models, and 15+ others) and runs on Linux, macOS, and WSL.

What makes Hermes different:

- **Self-improving through skills** — Hermes learns from experience by saving reusable procedures as skills. When it solves a complex problem, discovers a workflow, or gets corrected, it can persist that knowledge as a skill document that loads into future sessions. Skills accumulate over time, making the agent better at your specific tasks and environment.
- **Persistent memory across sessions** — remembers who you are, your preferences, environment details, and lessons learned. Pluggable memory backends (built-in, Honcho, Mem0, and more) let you choose how memory works.
- **Multi-platform gateway** — the same agent answers on Telegram, DingTalk, Weixin, WeCom (callback app), IRC and ntfy with full tool access, not just chat, and can act on Home Assistant device changes. It can send to 14 more platforms, including Discord and Slack, but does not receive messages from them yet.
- **Provider-agnostic** — swap models and providers mid-workflow without changing anything else. Credential pools rotate across multiple API keys automatically.
- **Profiles** — run multiple independent Hermes instances with isolated configs, sessions, skills, and memory.
- **Extensible** — plugins, MCP servers, custom tools, webhook triggers, cron scheduling, and the full Python ecosystem.

People use Hermes for software development, research, system administration, data analysis, content creation, home automation, and anything else that benefits from an AI agent with persistent context and full system access.

**This skill helps you work with Hermes Agent effectively** — setting it up, configuring features, spawning additional agent instances, troubleshooting issues, finding the right commands and settings, and understanding how the system works when you need to extend or contribute to it.

**Docs:** https://hermes-agent.nousresearch.com/docs/

## Scope & Verification

This skill is a concise operating guide, not the complete source of truth for every Hermes feature. If a Hermes feature, command, or setting is not mentioned here, do not treat that absence as evidence that it does not exist. Check the live repository and official docs before giving a negative answer.

Good verification targets:

- CLI commands: `reformed --help`, `reformed <command> --help`, and `crates/hermes-cli/src/cli.rs`
- User documentation: https://hermes-agent.nousresearch.com/docs/
- Source tree: https://github.com/NousResearch/hermes-agent

## Quick Start

```bash
# Source installation (published archives are available from GitHub Releases)
cargo install --git https://github.com/yungSNAT/reformed-agent hermes-cli --locked --bin reformed

# Interactive chat (default)
reformed

# Single query
reformed chat -q "What is the capital of France?"

# Setup wizard
reformed setup

# Change model/provider
reformed model openrouter:anthropic/claude-sonnet-4

# Check health
reformed doctor
```

---

## CLI Reference

### Global Flags

```
reformed [flags] [command]

  --version, -V             Show version
  --worktree, -w            Isolated git worktree mode (parallel agents)
  --profile NAME            Use the home folder profiles/NAME ('default' is the root home)
```

With no subcommand, `reformed` starts an interactive session.

### Chat

```
reformed chat [flags]
  -q, --query TEXT          Single query, non-interactive
  -m, --model MODEL         Model (e.g. anthropic/claude-sonnet-4)
  --provider PROVIDER       Force provider (openrouter, anthropic, nous, etc.)
  -v, --verbose             Verbose output
```

### Configuration

```
reformed setup                Interactive wizard
reformed model [PROVIDER:MODEL]  Show the current model and providers, or switch model
reformed config               View current config (secret values show as ***)
reformed config edit          Open config.yaml in $EDITOR
reformed config set KEY VAL   Set a config value
reformed config path          Print config.yaml path
reformed config env-path      Print .env path
reformed config check         Validate config.yaml
reformed config migrate       Convert an older config.json to config.yaml
reformed login [PROVIDER]     OAuth login (nous, openai-codex)
reformed logout [PROVIDER]    Clear stored auth
reformed doctor [--self-heal] Check dependencies and config
reformed status               Show component status
```

### Tools & Skills

```
reformed tools                Show all tools and status (same as `list`)
reformed tools list           Show all tools and status
reformed tools enable NAME    Enable a tool or toolset
reformed tools disable NAME   Disable a tool (by tool name, not toolset name)

reformed skills list          List installed skills
reformed skills search QUERY  Search the skills hub
reformed skills install ID    Install a skill (ID can be a hub identifier, owner/repo/path, OR a https://github.com/owner/repo/tree/branch/path URL)
reformed skills inspect NAME  Print an installed skill's SKILL.md
reformed skills config NAME   Show a skill's config, or set a value with --extra key=value
reformed skills check [NAME]  Check installed skills for a missing or empty SKILL.md
reformed skills update [NAME] --apply  Install available updates (--apply or --force installs; without either, only lists them)
reformed skills uninstall N   Remove a hub skill. Asks first; without a terminal it needs --yes, to be added only after the user agrees to the removal
reformed skills publish NAME  Publish an installed skill to the registry
reformed skills browse        List installed skills by category
reformed skills tap add --extra REPO  Add a GitHub repo as skill source
```

### MCP Servers

```
reformed mcp serve            Run Hermes as an MCP server
reformed mcp add NAME         Add an MCP server (--url or --command)
reformed mcp remove NAME      Remove an MCP server
reformed mcp list             List configured servers
reformed mcp test NAME        Test connection
reformed mcp configure NAME   Show a server's config and the file to edit
```

### Gateway (Messaging Platforms)

```
reformed gateway run          Start gateway foreground
reformed gateway install      Install as background service (macOS only)
reformed gateway start/stop   Start (in the foreground, or the installed macOS service) or stop the gateway
reformed gateway restart      Stop the gateway, then start it again
reformed gateway status       Check status
reformed gateway setup        Configure platforms
```

Receive and send: Telegram, DingTalk, Weixin (WeChat), WeCom (callback app), Home Assistant (device changes you choose), IRC, ntfy, API Server, Webhooks. Send only for now: Discord, Slack, WhatsApp, WhatsApp Cloud, Google Chat, LINE, Signal, Email, SMS, Matrix, Mattermost, Feishu, QQ Bot, BlueBubbles (iMessage). Open WebUI connects via the API Server adapter.

Platform docs: https://hermes-agent.nousresearch.com/docs/user-guide/messaging/

### Sessions

```
reformed sessions list        List recent sessions
reformed sessions browse      Print a table of saved sessions
reformed sessions export OUT  Export to a file (--format json|jsonl|md|html)
reformed sessions rename --id ID --name NEW  Rename a session
reformed resume [ID]          Resume a session by ID, or the most recent one
reformed sessions delete ID   Delete a session
reformed sessions prune       Clean up old sessions (--older-than N days)
reformed sessions stats       Session store statistics
```

### Cron Jobs

```
reformed cron list            List jobs (--all for completed)
reformed cron create --schedule '0 9 * * *' --prompt '...'  Create a job (cron expression, UTC)
reformed cron edit ID         Edit schedule, prompt, delivery
reformed cron pause/resume ID Control job state
reformed cron run ID          Run the job now
reformed cron remove ID       Delete a job
reformed cron status          Scheduler status
```

### Webhooks

```
reformed webhook subscribe N  Create route at /webhooks/<name>
reformed webhook list         List subscriptions
reformed webhook remove NAME  Remove a subscription
reformed webhook test NAME    Send a test POST
```

### Profiles

```
reformed profile list         List all profiles
reformed profile create NAME  Create (--clone, --clone-all, --clone-from)
reformed profile use NAME     Copy the profile's model, personality and max turns into config.yaml
reformed profile delete NAME  Delete a profile
reformed profile show NAME    Show details
reformed profile alias NAME --name ALIAS  Add another name for a profile (--remove ALIAS deletes it)
reformed profile rename A B   Rename a profile
reformed profile export NAME  Export to NAME.profile.yaml (or --output FILE)
reformed profile import FILE  Import an exported profile
```

### Credential Pools

```
reformed auth add [PROVIDER]  Add a pooled credential (--type oauth|api-key, --label NAME)
reformed auth list [PROVIDER] List pooled credentials
reformed auth remove P INDEX  Remove by provider + index
reformed auth reset PROVIDER  Clear exhaustion status
```

### Other

```
reformed insights [--days N]  Usage analytics
reformed update               Check for a new version (--apply installs it)
reformed pairing list/approve/revoke  Device pairing (approve and revoke need --device-id ID)
reformed plugins list/install/remove  Plugin management
reformed memory setup honcho  Configure Honcho memory
reformed memory setup/status/off  Memory provider config
reformed completion bash|zsh  Shell completions
reformed acp                  ACP server (IDE integration)
reformed claw migrate         Migrate from OpenClaw
reformed uninstall            Uninstall Hermes. It needs --yes, to be added only after the user agrees to the removal
```

---

## Slash Commands (In-Session)

Type these during an interactive chat session. New commands land fairly
often; if something below looks stale, run `/help` in-session for the
authoritative list or see the [live slash commands reference](https://hermes-agent.nousresearch.com/docs/reference/slash-commands).
The CLI commands are listed in `crates/hermes-cli/src/commands/command_catalog.rs`
and the messaging commands in `crates/hermes-gateway/src/commands.rs`.

### Session Control
```
/new (/clear)        Fresh session
/reset               Clear the messages, keep the session ID (CLI) or start fresh (messaging)
/retry               Resend last message
/undo                Remove last exchange
/title [name]        Name the session
/compress            Manually compress context
/stop                Stop the running agent turn
/rollback [N]        Remove the last exchanges (CLI) or messages (messaging). Files are not changed
/snapshot [list|save [name]]  List or save session snapshots (CLI)
/backup snapshot create|restore <id>  Create or restore a snapshot of Hermes state (CLI)
/background <prompt> Run prompt in background
/queue <prompt>      Run as a background job (CLI) or hold until the running turn ends (messaging)
/steer <prompt>      Redirect the running turn, or add an instruction to later turns (CLI)
/agents [status]     List this chat's subagents. With status, show background jobs and delegation state (CLI)
/resume [name]       Resume the latest or a named session (CLI)
/sessions [id]       List saved sessions, or load one
/goal [text|sub]     Set a standing goal Hermes works on across turns until achieved (CLI)
                     (subcommands: status, pause, resume, clear)
```

### Configuration
```
/config              Show config (CLI)
/model [name]        Show or change model
/personality [name]  Set personality
/reasoning [show|hide]  Show or hide reasoning (CLI)
/reasoning set <level>  Set effort: none|minimal|low|medium|high|xhigh|auto (CLI)
/verbose             Cycle: off → new → all → verbose (messaging, needs display.tool_progress_command: true)
/approvals [manual|off]  Show or save the approval mode (CLI)
/yolo                Toggle approval bypass for the chat (messaging, admin in a direct message)
/skin [name]         Change theme (CLI)
```

### Tools & Skills
```
/tools [list|enable NAME|disable NAME]  Manage tools (CLI)
/toolsets            List toolsets (CLI)
/skills              Search/install skills (CLI)
/<skill-name> [text]  Load an installed skill and send your text with it
/reload skills       Re-scan ~/.reformed-agent/skills/ for added/removed skills
/reload              Reload the environment (CLI) or list subcommands (messaging)
/reload mcp          Refresh registered tools (CLI) or record a request (messaging)
                     Restart the CLI to reconnect MCP servers. Chats do not connect to them.
/cron                List scheduled jobs (CLI)
/kanban [sub]        Kanban board (CLI, same subcommands as `reformed kanban`)
/plugins             List plugins (CLI)
```

### Gateway
```
/approve             Approve a pending command (gateway)
/deny                Deny a pending command (gateway)
/update              Check for a newer version (CLI)
/topic [off|help|session-id]  Telegram topic help, or load a previous session (messaging)
/platforms (/gateway) List configured platforms (CLI)
```

### Utility
```
/branch (/fork)      Save a branch checkpoint of the session (CLI)
/fast [fast|off]     Turn priority processing on or off
/browser [status|connect|launch|disconnect]  Manage the CDP browser connection (CLI)
/history             Show conversation history (CLI)
/save                Save conversation to file (CLI)
/copy                Copy the last assistant response to clipboard (CLI)
/paste               Save clipboard text to a file (CLI)
/image <path>        Attach local image file, or /image clear (CLI)
```

### Info
```
/help                Show commands
/commands [term]     Browse all commands, filtered by a term (CLI)
/usage               Token usage
/insights            Message counts for this session (CLI)
/gquota              Show Google Gemini credential status (CLI)
/status              Session info
/profile             Active profile info
/debug               Save a snapshot of this session on this computer (CLI)
```

### Exit
```
/quit (/exit)        Exit CLI
```

---

## Key Paths & Config

```
~/.reformed-agent/config.yaml       Main configuration
~/.reformed-agent/.env              API keys and secrets (under $HERMES_HOME if set)
$HERMES_HOME/skills/        Installed skills
~/.reformed-agent/sessions/         Session transcripts
~/.reformed-agent/logs/             Gateway and error logs
~/.reformed-agent/auth.json         OAuth tokens
~/.reformed-agent/auth/pool.json    Pooled credentials
Your Git checkout           Source code (if built locally)
```

`--profile NAME` uses `~/.reformed-agent/profiles/<name>/` with the same layout. `reformed profile create NAME` saves the current model, personality and max turns in `~/.reformed-agent/profiles/<name>.yaml`, so `reformed profile use NAME` can bring them back later.

### Config Sections

Edit with `reformed config edit` or `reformed config set section.key value`.

| Section | Key options |
|---------|-------------|
| `model` | `default`, `provider`, `base_url`, `api_key` |
| `agent` | `max_turns` (250) |
| `terminal` | `backend` (local/docker/ssh/modal), `cwd`, `timeout` (120) |
| `display` | `skin`, `tool_progress`, `show_reasoning`, `show_cost` |
| `tts` | `provider` (elevenlabs/openai/minimax/piper) |
| `security` | `allow_private_urls`, `website_blocklist` |
| `delegation` | `model`, `provider`, `base_url`, `api_key`, `max_iterations`, `max_spawn_depth` |

Full config reference: https://hermes-agent.nousresearch.com/docs/user-guide/configuration

### Providers

20+ providers supported. Set via `reformed model` or `reformed setup`.

| Provider | Auth | Key env var |
|----------|------|-------------|
| OpenRouter | API key | `OPENROUTER_API_KEY` |
| Anthropic | API key | `ANTHROPIC_API_KEY` |
| Nous Portal | OAuth | `reformed login nous` |
| OpenAI Codex | OAuth | `reformed login openai-codex` |
| GitHub Copilot | Token | `COPILOT_GITHUB_TOKEN` |
| Google Gemini | API key | `GOOGLE_API_KEY` or `GEMINI_API_KEY` |
| DeepSeek | API key | `DEEPSEEK_API_KEY` |
| xAI / Grok | API key | `XAI_API_KEY` |
| Hugging Face | Token | `HF_TOKEN` |
| Z.AI / GLM | API key | `GLM_API_KEY` |
| MiniMax | API key | `MINIMAX_API_KEY` |
| MiniMax CN | API key | `MINIMAX_CN_API_KEY` |
| Kimi / Moonshot | API key | `KIMI_API_KEY` |
| Alibaba / DashScope | API key | `DASHSCOPE_API_KEY` |
| Xiaomi MiMo | API key | `XIAOMI_API_KEY` |
| Kilo Code | API key | `KILOCODE_API_KEY` |
| AI Gateway (Vercel) | API key | `AI_GATEWAY_API_KEY` |
| OpenCode Zen | API key | `OPENCODE_ZEN_API_KEY` |
| OpenCode Go | API key | `OPENCODE_GO_API_KEY` |
| Qwen OAuth | OAuth | `reformed login qwen-oauth` |
| Custom endpoint | Config | `model.base_url` + `model.api_key` in config.yaml |
| GitHub Copilot ACP | External | `COPILOT_CLI_PATH` or Copilot CLI |

Full provider docs: https://hermes-agent.nousresearch.com/docs/integrations/providers

### Toolsets

Enable a toolset with `reformed tools enable NAME`. `reformed tools disable NAME` takes a tool name from `reformed tools list`.

| Toolset | What it provides |
|---------|-----------------|
| `web` | Web search and content extraction |
| `browser` | Browser automation (Browserbase, Camofox, or local Chromium) |
| `terminal` | Shell commands and process management |
| `file` | File read/write/search/patch |
| `code_execution` | Nothing in this release: its only tool, `execute_code`, is withheld |
| `vision` | Image and video analysis |
| `image_gen` | AI image generation |
| `video_gen` | Video generation |
| `tts` | Text-to-speech |
| `skills` | Skill browsing and management |
| `memory` | Persistent cross-session memory |
| `session_search` | Search past conversations |
| `delegation` | Subagent task delegation |
| `cronjob` | Scheduled task management |
| `clarify` | Ask user clarifying questions |
| `messaging` | Cross-platform message sending |
| `todo` | In-session task planning and tracking |
| `kanban` | Multi-agent work-queue tools (workers, and CLI sessions whose `platform_toolsets.cli` list names `kanban`) |
| `spotify` | Spotify playback and playlist control |
| `homeassistant` | Smart home control (off by default) |
| `moa` | Mixture of Agents (off by default) |

Full enumeration lives in `crates/hermes-tools/src/toolset.rs`; `hermes-cli` is the default bundle most platforms inherit from.

Changes made with `reformed tools` take effect the next time `reformed` starts. `/tools enable NAME` and `/tools disable NAME` change the current CLI session and are saved.

---

## Project Context Files

Hermes injects project-level instructions into the system prompt by reading context files from the working directory. The discovery order is **first match wins** — only one project context source is loaded per session.

| File (in priority order) | Discovery | Use when |
|---|---|---|
| `.hermes.md` / `HERMES.md` | Walks parents up to the git root, stops at git root | You want hierarchical project rules (root + per-package overrides) |
| `AGENTS.md` / `agents.md` | Every copy from the git root down to the working directory, root first. An `AGENTS.override.md` replaces the one beside it | You want portable agent instructions that work the same in Hermes, Claude Code, Codex, etc. |
| `DESIGN.md` / `design.md` | Cwd only | The project keeps its instructions in a design file |
| `CLAUDE.md` | Cwd only | Same as AGENTS.md, Claude-flavored |
| `.cursorrules` / `.cursor/rules/*.mdc` | Cwd only | Migrating from Cursor |

`SOUL.md` (in `$HERMES_HOME`) is independent and always loaded when present — it sets the agent's identity, not project rules.

### Pick the right one

- **Use `.hermes.md`** when you want Hermes-specific behavior that lives above the cwd (root + subtree), or when you want rules to inherit from a parent directory. The parent walk stops at the git root, so a home-level `.hermes.md` won't leak into every project (a git repo's root is the boundary).
- **Use `AGENTS.md`** when the same project will also be worked on by other agents (Codex, Claude Code, OpenCode). Those tools all have their own conventions for `AGENTS.md`.
- **Don't put project rules in `~/.reformed-agent/AGENTS.md`** (or any other home-level location). When Hermes runs with that directory as cwd, the file loads — but only for that one directory. For cross-project context, use `SOUL.md` (in `$HERMES_HOME`, identity-only) or install a skill via `reformed skills install`.

### Size and truncation

Each context file is capped at 20,000 characters. Files longer than that get **head + tail** truncated (the middle is dropped, with a `[...truncated...]` marker). For large project rules, prefer splitting into multiple skills over cramming one file.

### Security

All context files pass through the threat-pattern scanner before reaching the system prompt. A file with a pattern matching prompt injection or promptware is replaced whole with a `[BLOCKED: ...]` placeholder. This means an `AGENTS.md` containing obvious injection attempts won't reach the model, and neither does the rest of that file.

### Disable for one session

`reformed --ignore-rules` skips auto-injection of all project context files (`.hermes.md`, `AGENTS.md`, `DESIGN.md`, `CLAUDE.md`, `.cursorrules`). `SOUL.md` still loads. `reformed --ignore-user-config` ignores `config.yaml`, `cli-config.yaml` and `gateway.json`. Use them to isolate whether a problem is your setup or Hermes itself.

### Example: a small `.hermes.md`

```markdown
# My Project

Hermes: when working in this repo, follow these rules.

## Build
- Always run `make test` before declaring a change done.
- Use `uv run` for Python, not `pip install`.

## Style
- Prefer `pathlib.Path` over `os.path`.
- No `print()` in production code — use the `logger`.
```

That file at `/home/me/projects/myrepo/.hermes.md` is auto-loaded when Hermes runs in any subdirectory of `/home/me/projects/myrepo`, but not when it runs in `/home/me/other-project`.

## Security & Privacy Toggles

Common "why is Hermes doing X to my output / tool calls / commands?" toggles — and the exact commands to change them. Most of these need a fresh session (start a new `reformed` invocation) because they're read once at startup.

### Secret redaction in tool output

Secret redaction is **always on** — tool output (terminal stdout, `read_file`, web content, subagent summaries, etc.) is scanned for strings that look like API keys, tokens, and secrets before it enters the conversation context and logs.

### PII redaction in gateway messages

The gateway ignores `privacy.redact_pii`. User IDs, phone numbers and chat IDs may reach the model in the system prompt. If these details must stay private, verify what the gateway sends before using it.

### Command approval prompts

By default (`approvals.mode: manual`), Hermes prompts the user before running shell commands flagged as destructive (`rm -rf`, `git reset --hard`, etc.). The modes are:

- `manual` — always prompt (default)
- `off` — skip approval prompts in command line sessions started with `HERMES_INTERACTIVE=1` in the environment. Hardline blocks still apply, and gateway, cron and webhook sessions still need approval

```bash
reformed config set approvals.mode off         # needs HERMES_INTERACTIVE=1 in the environment (not recommended)
```

Per-invocation bypass without changing config:
- `export HERMES_YOLO_MODE=1 HERMES_INTERACTIVE=1`

Note: YOLO / `approvals.mode: off` does NOT turn off secret redaction. They are independent.

### Disabling the web/browser/image-gen tools

To keep the model away from network or media tools entirely, disable each tool by name, for example `reformed tools disable web_search`, or list whole toolsets under `agent.disabled_toolsets` in `config.yaml`, for example `[web, browser, image_gen]`. Takes effect the next time `reformed` starts. See the Tools & Skills section above.

---

## Voice & Transcription

### STT (Voice → Text)

Incoming voice messages from messaging platforms are not transcribed yet. The settings below apply to the agent's `transcription` tool.

Provider priority (auto-detected):
1. **OpenAI Whisper** — paid: set `VOICE_TOOLS_OPENAI_KEY`
2. **Groq Whisper** — free tier: set `GROQ_API_KEY`
3. **Mistral Voxtral** — set `MISTRAL_API_KEY`

Set `HERMES_STT_PROVIDER` to `openai`, `groq` or `mistral` to choose one.

### TTS (Text → Voice)

| Provider | Env var | Free? |
|----------|---------|-------|
| ElevenLabs | `ELEVENLABS_API_KEY` | Free tier (default when the key is set) |
| OpenAI | `VOICE_TOOLS_OPENAI_KEY` | Paid (default otherwise) |
| MiniMax | `MINIMAX_API_KEY` | Paid |
| Piper (local) | `PIPER_MODEL` (needs the `piper` program) | Free |

---

## Spawning Additional Hermes Instances

Run additional Hermes processes as fully independent subprocesses — separate sessions, tools, and environments.

### When to Use This vs delegate_task

| | `delegate_task` | Spawning `reformed` process |
|-|-----------------|--------------------------|
| Isolation | Separate conversation, shared process | Fully independent process |
| Duration | Minutes (bounded by parent loop) | Hours/days |
| Tool access | Subset of parent's tools | Full tool access |
| Interactive | No | Yes (PTY mode) |
| Use case | Quick parallel subtasks | Long autonomous missions |

### One-Shot Mode

```
terminal(command="reformed chat -q 'Research GRPO papers and write summary to ~/research/grpo.md'", timeout=300)

# Background for long tasks:
terminal(command="reformed chat -q 'Set up CI/CD for ~/myapp'", background=true)
```

### Interactive PTY Mode (via tmux)

The interactive session requires a real terminal. Use tmux for interactive spawning:

```
# Start
terminal(command="tmux new-session -d -s agent1 -x 120 -y 40 'reformed'", timeout=10)

# Wait for startup, then send a message
terminal(command="sleep 8 && tmux send-keys -t agent1 'Build a FastAPI auth service' Enter", timeout=15)

# Read output
terminal(command="sleep 20 && tmux capture-pane -t agent1 -p", timeout=5)

# Send follow-up
terminal(command="tmux send-keys -t agent1 'Add rate limiting middleware' Enter", timeout=5)

# Exit
terminal(command="tmux send-keys -t agent1 '/exit' Enter && sleep 2 && tmux kill-session -t agent1", timeout=10)
```

### Multi-Agent Coordination

```
# Agent A: backend
terminal(command="tmux new-session -d -s backend -x 120 -y 40 'reformed -w'", timeout=10)
terminal(command="sleep 8 && tmux send-keys -t backend 'Build REST API for user management' Enter", timeout=15)

# Agent B: frontend
terminal(command="tmux new-session -d -s frontend -x 120 -y 40 'reformed -w'", timeout=10)
terminal(command="sleep 8 && tmux send-keys -t frontend 'Build React dashboard for user management' Enter", timeout=15)

# Check progress, relay context between them
terminal(command="tmux capture-pane -t backend -p | tail -30", timeout=5)
terminal(command="tmux send-keys -t frontend 'Here is the API schema from the backend agent: ...' Enter", timeout=5)
```

### Session Resume

```
# Resume most recent session
terminal(command="tmux new-session -d -s resumed 'reformed resume'", timeout=10)

# Resume specific session
terminal(command="tmux new-session -d -s resumed 'reformed resume 20260225_143052_a1b2c3'", timeout=10)
```

### Tips

- **Prefer `delegate_task` for quick subtasks** — less overhead than spawning a full process
- **Use `-w` (worktree mode)** when spawning agents that edit code — prevents git conflicts
- **Set timeouts** for one-shot mode — complex tasks can take 5-10 minutes
- **Use `reformed chat -q` for fire-and-forget** — no PTY needed
- **Use tmux for interactive sessions** — they require a real terminal
- **For scheduled tasks**, use the `cronjob` tool instead of spawning

---

## Durable & Background Systems

Three systems run alongside the main conversation loop. Quick reference
here; full developer notes live in `AGENTS.md`, user-facing docs under
`website/docs/user-guide/features/`.

### Delegation (`delegate_task`)

Subagent spawn. By default the parent waits for the child's summary
before continuing its own loop. The child gets an isolated context and
inherits the parent's enabled tools.

- **Call:** `delegate_task(task, context)`. `model` picks another model.
- **Background:** `delegate_task(task, background=true)` returns a handle
  immediately.
- **Depth:** bounded by `delegation.max_spawn_depth`.
- **Not durable.** If the parent is interrupted, the child is
  cancelled. For work that must outlive the turn, use `cronjob` or
  `terminal(background=true)`.

Config: `delegation.*` in `config.yaml`.

### Cron (scheduled jobs)

Durable scheduler — `crates/hermes-cron/src/job.rs` +
`crates/hermes-cron/src/scheduler.rs`. Drive it via the `cronjob` tool or
the `reformed cron` CLI (`list`, `add`, `edit`, `pause`, `resume`, `run`,
`remove`).

- **Schedules:** cron expressions only (`"0 9 * * *"`), evaluated in UTC.
- **Per-job knobs:** `skills`, `script`
  (pre-run data collection; `no_agent=True` makes the script the whole
  job), `context_from` (chain job A's output into job B), `workdir`
  (run in a specific dir with its `AGENTS.md` / `CLAUDE.md` loaded),
  one delivery target (`reformed cron create --deliver TARGET`).

User docs: https://hermes-agent.nousresearch.com/docs/user-guide/features/cron

### Kanban (multi-agent work queue)

Durable board for multi-profile / multi-worker collaboration.
Users drive it via `reformed kanban <verb>`; dispatcher-spawned workers
see a focused `kanban_*` toolset. Other sessions see `kanban_*` tools
only when their toolset list names `kanban`.

- **CLI verbs:** `status`, `view`, `boards`, `init`, `use`, `add`,
  `specify`, `attach`, `attachments`, `detach`, `move`, `claim`, `block`,
  `done`, `archive-done`, `dispatch`, `sync`.
- **Worker toolset:** `kanban_show`, `kanban_complete`, `kanban_block`,
  `kanban_create`, `kanban_link`, `kanban_attachments`.
- **Dispatch:** `reformed kanban dispatch <task>` starts a worker for that
  task.
- **Isolation:** board is the hard boundary (workers get
  `HERMES_KANBAN_BOARD` pinned in env); tenant is a label within a board
  that `view`, `specify --all` and `kanban_list` can filter by.

User docs: https://hermes-agent.nousresearch.com/docs/user-guide/features/kanban

---

## Windows-Specific Quirks

Hermes runs natively on Windows (PowerShell, cmd, Windows Terminal, git-bash
mintty, VS Code integrated terminal). Most of it just works, but a handful
of differences between Win32 and POSIX have bitten us — document new ones
here as you hit them so the next person (or the next session) doesn't
rediscover them from scratch.

### Input / Keybindings

**Alt+Enter doesn't insert a newline.** Windows Terminal intercepts Alt+Enter
at the terminal layer to toggle fullscreen. Use **Ctrl+J** instead, or
**Shift+Enter** where the terminal reports it as a distinct key. Ctrl+Enter
submits the message, as Enter does.

mintty / git-bash behaves the same (fullscreen on Alt+Enter). Use Ctrl+J
there too.

### Path / Filesystem

**Line endings.** Git may warn `LF will be replaced by CRLF the next time
Git touches it`. Cosmetic — the repo's `.gitattributes` normalizes. Don't
let editors auto-convert committed POSIX-newline files to CRLF.

**Forward slashes work almost everywhere.** `C:/Users/...` is accepted by
every Hermes tool and most Windows APIs. Prefer forward slashes in code
and logs — avoids shell-escaping backslashes in bash.

---

## Troubleshooting

### Voice not working
1. Set an API key for a provider: `VOICE_TOOLS_OPENAI_KEY`, `GROQ_API_KEY` or `MISTRAL_API_KEY`
2. For the gateway: `reformed gateway restart`. In CLI: exit and relaunch.

### Tool not available
1. `reformed tools list --platform NAME` — check if the tool is enabled for your platform
2. Some tools need env vars (check `.env`)
3. Restart `reformed` after enabling tools with `reformed tools enable`

### Model/provider issues
1. `reformed doctor` — check config and dependencies
2. `reformed login PROVIDER` — re-authenticate OAuth providers
3. Check `.env` has the right API key
4. **Copilot 403**: `gh auth login` tokens do NOT work for Copilot API. You must use the Copilot-specific OAuth device code flow via `reformed login copilot`.

### Changes not taking effect
- **Tools/skills:** Restart `reformed` to load the updated toolset
- **Config changes:** For the gateway: `reformed gateway restart`. In CLI: exit and relaunch.
- **Code changes:** Restart the CLI or gateway process

### Skills not showing
1. `reformed skills list` — verify installed
2. `reformed skills check` — check for a missing or empty SKILL.md
3. Load explicitly: `/<skill-name>`

### Gateway issues
Check logs first. `reformed gateway run` prints them in its terminal, and the macOS service writes them to files:
```bash
grep -i "failed to send\|error" ~/.reformed-agent/logs/gateway-service.err.log | tail -20
```

Common gateway problems:
- **Gateway dies on SSH logout**: Enable linger: `sudo loginctl enable-linger $USER`
- **Gateway dies on WSL2 close**: WSL2 requires `systemd=true` in `/etc/wsl.conf` for systemd services to work.

### Platform-specific issues
- **Discord bot silent**: Expected for now. Reformed Agent sends to Discord but does not receive messages from it.
- **Slack bot silent**: Expected for now. Reformed Agent sends to Slack but does not receive messages from it.
- **Windows-specific issues** (`Alt+Enter` newline, line endings): see the dedicated **Windows-Specific Quirks** section above.

### Auxiliary models not working
The `vision_analyze` tool uses a model of its own, not your chat model. It needs `OPENAI_API_KEY` unless you choose another provider. To choose one, put its API key and these lines in `~/.reformed-agent/.env`:
```bash
AUXILIARY_VISION_PROVIDER=<your_provider>
AUXILIARY_VISION_MODEL=<model_name>
```

---

## Where to Find Things

| Looking for... | Location |
|----------------|----------|
| Config options | `reformed config edit` or [Configuration docs](https://hermes-agent.nousresearch.com/docs/user-guide/configuration) |
| Available tools | `reformed tools list` or [Tools reference](https://hermes-agent.nousresearch.com/docs/reference/tools-reference) |
| Slash commands | `/help` in session or [Slash commands reference](https://hermes-agent.nousresearch.com/docs/reference/slash-commands) |
| Skills catalog | `reformed skills search QUERY` or [Skills catalog](https://hermes-agent.nousresearch.com/docs/reference/skills-catalog) |
| Provider setup | `reformed model` or [Providers guide](https://hermes-agent.nousresearch.com/docs/integrations/providers) |
| Platform setup | `reformed gateway setup` or [Messaging docs](https://hermes-agent.nousresearch.com/docs/user-guide/messaging/) |
| MCP servers | `reformed mcp list` or [MCP guide](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp) |
| Profiles | `reformed profile list` or [Profiles docs](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |
| Cron jobs | `reformed cron list` or [Cron docs](https://hermes-agent.nousresearch.com/docs/user-guide/features/cron) |
| Memory | `reformed memory status` or [Memory docs](https://hermes-agent.nousresearch.com/docs/user-guide/features/memory) |
| Env variables | `reformed config env-path` or [Env vars reference](https://hermes-agent.nousresearch.com/docs/reference/environment-variables) |
| CLI commands | `reformed --help` or [CLI reference](https://hermes-agent.nousresearch.com/docs/reference/cli-commands) |
| Gateway logs | Terminal output of `reformed gateway run`, or `~/.reformed-agent/logs/gateway-service.log` and `gateway-service.err.log` for the macOS service |
| Session files | `~/.reformed-agent/sessions/` or `reformed sessions browse` |
| Source code | Your Git checkout |

---

## Contributor Quick Reference

For occasional contributors and PR authors. Full developer docs: https://hermes-agent.nousresearch.com/docs/developer-guide/

### Project Layout

<!-- ascii-guard-ignore -->
```
reformed-agent/
├── crates/
│   ├── hermes-agent/     # Agent loop, session store, context compression, subagents
│   ├── hermes-tools/     # Built-in tools, toolsets, command approval
│   ├── hermes-skills/    # SKILL.md parser and security scanner
│   ├── hermes-config/    # Configuration loader
│   ├── hermes-intelligence/  # Model metadata, redaction, routing, pricing
│   ├── hermes-gateway/   # Messaging gateway and platform adapters
│   ├── hermes-mcp/       # MCP client and server
│   ├── hermes-cron/      # Job scheduler
│   ├── hermes-cli/       # CLI subcommands, slash commands, setup
│   └── hermes-cli-ui/    # Terminal UI
├── desktop/              # Tauri desktop app
└── website/              # Docusaurus docs site
```
<!-- ascii-guard-ignore-end -->

Config: `~/.reformed-agent/config.yaml` (settings), `~/.reformed-agent/.env` (API keys) — both under `$HERMES_HOME` when it is set.

### Adding a Tool (3 files)

1. Create `crates/hermes-tools/src/tools/your_tool.rs` with a type that implements `ToolHandler` (`execute` and `schema`), and declare it in `crates/hermes-tools/src/tools/mod.rs`.
2. Register it in `crates/hermes-tools/src/register_builtins.rs`.
3. Add its name to a toolset in `crates/hermes-tools/src/toolset.rs`.

Use `hermes_config::hermes_home()` for paths, never hardcode `~/.reformed-agent`.

### Adding a Slash Command

1. Add it to `SLASH_COMMANDS` in `crates/hermes-cli/src/commands/command_catalog.rs`
2. Add a handler in `crates/hermes-cli/src/commands/command_dispatch_model/quick_dispatch.rs`
3. (Optional) Add the messaging command in `crates/hermes-gateway/src/commands.rs`

### Agent Loop (High Level)

```
crates/hermes-agent/src/agent_loop.rs:
  1. Build system prompt
  2. Loop while iterations < max:
     a. Call LLM (OpenAI-format messages + tool schemas)
     b. If tool_calls → dispatch each → append results → continue
     c. If text response → return
  3. Context compression triggers automatically near token limit
```

### Testing

```bash
cargo test --workspace         # Full suite
cargo test -p hermes-tools     # Specific area
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

- Run full suite before pushing any change

### Commit Conventions

```
type: concise subject line

Optional body.
```

Types: `fix:`, `feat:`, `refactor:`, `docs:`, `chore:`

### Key Rules

- **Never break prompt caching** — don't change context, tools, or system prompt mid-conversation
- **Message role alternation** — never two assistant or two user messages in a row
- Use `hermes_config::hermes_home()` for all paths (profile-safe)
- Config values go in `config.yaml`, secrets go in `.env`
- New tools need a check function so they only appear when requirements are met
