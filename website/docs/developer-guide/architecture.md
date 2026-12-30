---
sidebar_position: 1
title: "Architecture"
description: "Hermes Agent internals — major subsystems, execution paths, data flow, and where to read next"
---

# Architecture

This page is the top-level map of Hermes Agent internals. Use it to orient yourself in the codebase, then dive into subsystem-specific docs for implementation details.

## System Overview

```text
Entry points
  Command line and terminal interface   crates/hermes-cli
  Messaging gateway and API server      crates/hermes-gateway
  Editor integration (ACP)              crates/hermes-acp
  Desktop gateway                       crates/hermes-desktop-gateway
  Scheduled jobs                        crates/hermes-cron
        |
        v
Agent loop                              crates/hermes-agent
  System prompt      src/context.rs
  Model calls        src/provider.rs, built by crates/hermes-provider-runtime
  Tool calls         src/agent_loop/run_core/tool_step.rs
  Compaction         src/agent_loop/compaction_gate.rs
        |                               |
        v                               v
Session storage                         Tools: crates/hermes-tools
  hermes-agent/src/                       Terminal: crates/hermes-environments
  session_persistence.rs                  MCP: crates/hermes-mcp
  (SQLite)                                Skills: crates/hermes-skills
```

## Directory Structure

The repository is a Cargo workspace. These are the parts you are most likely to change:

```text
reformed-agent/
├── crates/
│   ├── hermes-core/              # Shared types and traits: Message, AgentResult, LlmProvider
│   ├── hermes-config/            # config.yaml, the home folder and message translations
│   ├── hermes-agent/             # The agent
│   │   └── src/
│   │       ├── agent_loop.rs     # AgentLoop; its parts are in agent_loop/
│   │       ├── context.rs        # System prompt, message history and compaction
│   │       ├── provider.rs       # Requests to model providers
│   │       ├── fallback.rs       # Chain of fallback providers
│   │       ├── interrupt.rs      # Stop requests
│   │       ├── memory_manager.rs # Memory; the providers are in memory_plugins/
│   │       ├── plugins.rs        # Plugin manifests and hook types
│   │       ├── session_persistence.rs
│   │       └── sub_agent_orchestrator.rs
│   ├── hermes-provider-runtime/  # Builds a provider from the configuration
│   ├── hermes-intelligence/      # Model metadata, prices and auxiliary model calls
│   ├── hermes-cli/               # The `reformed` program
│   │   └── src/
│   │       ├── cli.rs            # Commands and flags
│   │       ├── main.rs           # Runs each command
│   │       ├── tui.rs            # Terminal interface
│   │       ├── commands/         # Slash commands
│   │       └── kanban/           # Kanban board and its tools
│   ├── hermes-tools/             # Built-in tools
│   │   └── src/
│   │       ├── registry.rs       # Tool registry
│   │       ├── register_builtins.rs
│   │       ├── toolset.rs        # Toolsets
│   │       ├── approval.rs       # Checks for dangerous commands
│   │       ├── tools/            # The tools
│   │       └── backends/         # The services behind them
│   ├── hermes-environments/      # Terminal backends
│   ├── hermes-gateway/           # Messaging gateway
│   │   └── src/
│   │       ├── gateway.rs        # Message routing
│   │       ├── session.rs        # Chat sessions
│   │       ├── delivery.rs       # Outgoing messages
│   │       ├── pairing.rs        # Pairing codes for new users
│   │       ├── hooks.rs          # Gateway hooks
│   │       └── platforms/        # One adapter for each platform
│   ├── hermes-cron/              # Scheduler
│   ├── hermes-acp/               # ACP server for editors
│   ├── hermes-mcp/               # MCP client and server
│   ├── hermes-skills/            # Skills
│   └── hermes-desktop-gateway/   # Local service for the desktop app and ui-tui
├── desktop/                      # Desktop app
├── ui-tui/                       # TypeScript terminal interface, run from a checkout
├── skills/                       # Bundled skills
├── optional-skills/              # Skills that you install yourself
├── plugins/                      # Plugin files kept from the Python project; not run
└── website/                      # This site
```

Unit tests are beside the code that they test. The `hermes-*-parity-tests` crates compare the port with recorded behaviour and check that the guides match the code.

## Data Flow

### CLI Session

```text
Prompt
  → hermes-cli starts or resumes a session
  → AgentLoop::run_stream()
    → build the system prompt, or reuse the session's
    → call the model
    → tool calls? run them, add the results and call the model again
    → final answer
  → show the answer and save the session
```

### Gateway Message

```text
Message from a platform
  → adapter in hermes-gateway/src/platforms/
  → Gateway::route_message()
    → check that the sender is allowed
    → find or create the session
    → run the agent with that session's history
  → send the answer back through the adapter
```

### Cron Job

```text
Scheduler finds a job that is due (hermes-cron/src/scheduler.rs)
  → start an agent with no history (hermes-cron/src/runner.rs)
  → add the skills attached to the job
  → run the prompt
  → deliver the answer
  → save the job's state and next run time
```

## Recommended Reading Order

If you are new to the codebase:

1. **This page** — orient yourself
2. **[Agent Loop Internals](./agent-loop.md)** — how `AgentLoop` works
3. **[Prompt Assembly](./prompt-assembly.md)** — system prompt construction
4. **[Provider Runtime Resolution](./provider-runtime.md)** — how providers are selected
5. **[Adding Providers](./adding-providers.md)** — practical guide to adding a new provider
6. **[Tools Runtime](./tools-runtime.md)** — tool registry, dispatch, environments
7. **[Session Storage](./session-storage.md)** — SQLite schema, FTS5, session lineage
8. **[Gateway Internals](./gateway-internals.md)** — messaging platform gateway
9. **[Context Compression & Prompt Caching](./context-compression-and-caching.md)** — compression and caching
10. **[ACP Internals](./acp-internals.md)** — IDE integration

## Major Subsystems

### Agent Loop

`AgentLoop` in `crates/hermes-agent/src/agent_loop.rs` is asynchronous and runs on Tokio. It calls the model, runs tools, retries, falls back to another provider, compacts the history and reports progress. It speaks 4 provider protocols.

→ [Agent Loop Internals](./agent-loop.md)

### Prompt System

`crates/hermes-agent/src/context.rs` has 2 main parts:

- **`SystemPromptBuilder`** joins the personality (`SOUL.md`), memory, skills and context files such as `AGENTS.md`.
- **`ContextManager`** holds the messages and shortens the history when it is near the limit.

→ [Prompt Assembly](./prompt-assembly.md), [Context Compression & Prompt Caching](./context-compression-and-caching.md)

### Provider Resolution

`crates/hermes-provider-runtime/src/lib.rs` turns the configured provider and model into a client with an address, a key and a protocol. Provider names, aliases and key variables are in `crates/hermes-core/src/providers.rs`.

→ [Provider Runtime Resolution](./provider-runtime.md), [Adding Providers](./adding-providers.md)

### Tool System

`crates/hermes-tools/src/registry.rs` holds the registered tools, their schemas and their availability checks. `register_builtins.rs` registers the built-in tools at start-up, and `toolset.rs` groups them. Terminal commands can run in 6 backends: local, Docker, SSH, Singularity, Modal and Daytona.

→ [Tools Runtime](./tools-runtime.md), [Toolsets Reference](/reference/toolsets-reference)

### Session Persistence

`crates/hermes-agent/src/session_persistence.rs` saves conversations in SQLite, with full-text search where it is available.

→ [Session Storage](./session-storage.md)

### Messaging Gateway

A long-running process that receives chat messages, checks who sent them, keeps a session for each chat, runs hooks and starts scheduled jobs. Some platforms can only send. The guide for each platform says so.

→ [Gateway Internals](./gateway-internals.md)

### Plugin System

Reformed Agent reads the `plugin.yaml` file of each plugin in the home folder's `plugins/` directory, but it does not run Python plugin code. Memory providers are compiled into `crates/hermes-agent/src/memory_plugins/`.

→ [Plugins](/user-guide/features/plugins)

### Cron

Each scheduled job is an agent task. `crates/hermes-cron/src/persistence.rs` saves each job in a JSON file.

→ [Cron Internals](./cron-internals.md)

### ACP Integration

`crates/hermes-acp` lets an editor use the agent through the Agent Client Protocol, which sends JSON-RPC over standard input and output.

→ [ACP Internals](./acp-internals.md)

## Design Principles

| Principle | What it means in practice |
|-----------|--------------------------|
| **Prompt stability** | A session reuses its system prompt, so that a provider can cache it. |
| **Observable execution** | The agent reports each tool call through `AgentCallbacks`. |
| **Interruptible** | You can stop a model call or a batch of tools before it finishes. |
| **Platform-agnostic core** | The CLI, gateway, API server, editors and scheduled jobs all use `AgentLoop`. Differences between platforms stay in the entry point. |
| **Loose coupling** | Optional tools have an availability check. If it fails, the model does not see the tool. |
| **Profile isolation** | Each profile (`reformed -p <name>`) has its own home folder, configuration, memory and sessions. |

## Crate Dependencies

```text
hermes-core, hermes-config       shared types and settings
        ↑
hermes-tools                     tools and their registry
        ↑
hermes-agent                     agent loop
        ↑
hermes-cli, hermes-gateway       entry points
```

To add a tool, implement `ToolHandler` from `hermes-core` and register it in `crates/hermes-tools/src/register_builtins.rs`. Nothing is found automatically.
