---
sidebar_position: 7
title: "Subagent Delegation"
description: "Spawn isolated child agents for parallel workstreams with delegate_task"
---

# Subagent Delegation

The `delegate_task` tool spawns child agents with isolated context. Each child gets a fresh conversation and works independently — only its final summary enters the parent's context.

## Single Task

```python
delegate_task(
    task="Debug why tests fail",
    context="Error: assertion in test_foo.py line 42"
)
```

| Parameter | Required | Description |
|-----------|----------|-------------|
| `task` | Yes | What the subagent must do |
| `context` | No | Extra facts or instructions |
| `model` | No | Model for this subagent. The default is `delegation.model`, then the parent's model |
| `background` | No | When `true`, return a handle at once and deliver the result later. The default is `false` |

## Several Tasks

Hermes runs 1 `delegate_task` call from each model reply and drops any others in the same reply. To delegate several tasks, the agent calls the tool again in its next reply. You can't change this limit.

With `background=true` the agent gets a handle at once, so it can start the next task before the first one ends.

## How Subagent Context Works

:::warning Critical: Subagents Know Nothing
Subagents start with a **completely fresh conversation**. They have zero knowledge of the parent's conversation history, prior tool calls, or anything discussed before delegation. The subagent's only context comes from the `task` and `context` fields the parent agent populates when it calls `delegate_task`.
:::

This means the parent agent must pass **everything** the subagent needs in the call:

```python
# BAD - subagent has no idea what "the error" is
delegate_task(task="Fix the error")

# GOOD - subagent has all context it needs
delegate_task(
    task="Fix the TypeError in api/handlers.py",
    context="""The file api/handlers.py has a TypeError on line 47:
    'NoneType' object has no attribute 'get'.
    The function process_request() receives a dict from parse_body(),
    but parse_body() returns None when Content-Type is missing.
    The project is at /home/user/myproject and uses Python 3.11."""
)
```

The subagent receives the task and context as its first message.

## Practical Examples

### Research

Keep the pages the subagent reads out of the parent's context:

```python
delegate_task(
    task="Research the current state of WebAssembly in 2025",
    context="Focus on: browser support, non-browser runtimes, language support"
)
```

### Code Review + Fix

Delegate a review-and-fix workflow to a fresh context:

```python
delegate_task(
    task="Review the authentication module for security issues and fix any found",
    context="""Project at /home/user/webapp.
    Auth module files: src/auth/login.py, src/auth/jwt.py, src/auth/middleware.py.
    The project uses Flask, PyJWT, and bcrypt.
    Focus on: SQL injection, JWT validation, password handling, session management.
    Fix any issues found and run the test suite (pytest tests/auth/)."""
)
```

### Multi-File Refactoring

Delegate a large refactoring task that would flood the parent's context:

```python
delegate_task(
    task="Refactor all Python files in src/ to replace print() with proper logging",
    context="""Project at /home/user/myproject.
    Use the 'logging' module with logger = logging.getLogger(__name__).
    Replace print() calls with appropriate log levels:
    - print(f"Error: ...") -> logger.error(...)
    - print(f"Warning: ...") -> logger.warning(...)
    - print(f"Debug: ...") -> logger.debug(...)
    - Other prints -> logger.info(...)
    Don't change print() in test files or CLI output.
    Run pytest after to verify nothing broke."""
)
```

## Model Override

You can configure a different model for subagents via `config.yaml` — useful for delegating simple tasks to cheaper/faster models:

```yaml
# In ~/.reformed-agent/config.yaml
delegation:
  model: "google/gemini-flash-2.0"    # Cheaper model for subagents
  provider: "openrouter"              # Optional: route subagents to a different provider
```

If omitted, subagents use the same model as the parent.

## Tools

A subagent gets the tools that the parent has in that turn.

## Max Iterations

Each child has **no turn cap** by default, matching upstream v1.0. The parent's `max_turns` does not limit its children. **An uncapped child can make many model calls and incur unbounded spend unless capped.**

Set `delegation.max_iterations` in `config.yaml` to restore a turn cap for every child. Passing `max_iterations` to `delegate_task` has no effect.

```yaml
delegation:
  max_iterations: 30
```

Values of 1 or more round down to whole turns. Invalid values, including positive fractions below 1, floating-point zero (`0.0`) and non-finite numbers, log a warning and fall back to the uncapped default.

There is no cost cap by default. If you set `agent.max_session_cost_usd`, the child also respects the parent's remaining budget when known. What a child spends counts towards the parent's cap, even if the child fails or times out. The parent stops once the cap is reached. Missing usage counts as zero, so a budget cannot stop spending the provider does not report. The timeout and parent interrupts are cooperative.

Setting `max_iterations` to `null`, the integer `0`, a finite negative number or `"unlimited"` also leaves child turns uncapped. Outside isolated sessions, `HERMES_MAX_TURNS_UNLIMITED=1` removes both parent and child turn caps.

## Child Timeout

Each subagent has **600** seconds (10 minutes) of wall-clock time from its start. This port does not read `delegation.child_timeout_seconds`, and the timer does not reset on activity. When the time is up the parent gets a `timeout` result and the child is told to stop; it stops at its next interrupt check, which can come only after a model or tool call in progress returns.

## Monitoring Running Subagents (`/agents`)

In the chat that the `hermes` command starts, `/agents` opens a list of this chat's subagents. It also opens whilst a reply runs. The running ones come first, then those that ended last, up to 20. Each row shows the status, the time, the task and the model.

You can only look at the list. Type to filter it and press `Esc` to close it. It has no keys to stop or pause a subagent, and it does not show cost, tokens, files or a turn history.

`/agents pause` stops the agent from starting new subagents, and `/agents resume` allows it again. Subagents that already run in the background carry on. `/agents status` prints the background jobs and whether delegation is paused. These 3 do not work whilst a reply runs, so wait for it to end. `Ctrl+C` stops the reply sooner, but it also cancels every running subagent.

The [TUI](/user-guide/tui#slash-commands) has its own `/agents` overlay, which stays empty with the built-in gateway.

## Depth Limit and Nested Orchestration

`delegation.max_spawn_depth` configures the maximum spawn depth (default **4**, minimum 1; `HERMES_MAX_DELEGATE_DEPTH` takes priority):

```yaml
delegation:
  max_spawn_depth: 1
```

In this revision, a child agent's loop is created without an orchestrator, so a child's `delegate_task` call reaches `SignalDelegationBackend` and returns a `delegation_request` JSON envelope with `"status": "pending"` instead of starting a grandchild subagent.

## Lifetime and Durability

:::warning Foreground delegation ends with the parent turn
By default, `delegate_task` waits for the children inside the parent's current turn. Interrupting the parent requests cancellation of active children. A cancelled child returns `status="cancelled"`, but the interrupted parent may never show that result. Cancellation does not undo changes a tool has already made.

For **durable long-running work** that must survive interrupts or outlive the current turn, use:

- `cronjob` (action=`create`) — schedules a separate agent run; immune to parent-turn interrupts.
- `terminal(background=True, notify_on_complete=True)` — long-running shell commands that keep running while the agent does other things.
:::

## Key Properties

- Each subagent gets its **own terminal session** (separate from the parent)
- **Child delegation is not executed in this revision** — child loops have no orchestrator attached, so nested `delegate_task` calls return a pending `delegation_request` envelope without spawning grandchildren (see Depth Limit above)
- **Interrupt propagation** — interrupting the parent interrupts all active children
- Only the final summary enters the parent's context, keeping token usage efficient
- Subagents inherit the parent's **API key, provider configuration, and credential pool** (enabling key rotation on rate limits)

## Delegation vs execute_code

`execute_code` is [withheld in this release](code-execution.md). For mechanical work, the agent runs a script through `terminal`.

| Factor | delegate_task | execute_code |
|--------|--------------|-------------|
| **Reasoning** | Full LLM reasoning loop | Just Python code execution |
| **Context** | Fresh isolated conversation | No conversation, just script |
| **Tool access** | The parent's tools, with reasoning | 7 tools via RPC, no reasoning |
| **Parallelism** | 1 `delegate_task` call from each model reply | Single script |
| **Best for** | Complex tasks needing judgment | Mechanical multi-step pipelines |
| **Token cost** | Higher (full LLM loop) | Lower (only stdout returned) |
| **User interaction** | None (subagents can't clarify) | None |

**Rule of thumb:** Use `delegate_task` when the subtask requires reasoning, judgment, or multi-step problem solving. Use a script run through `terminal` when you need mechanical data processing or scripted workflows.

## Configuration

```yaml
# In ~/.reformed-agent/config.yaml
delegation:
  # max_iterations: 50                      # Optional counted turn cap per child (uncapped by default)
  # max_spawn_depth: 4                      # Depth at which agents can no longer delegate (default: 4, lowest: 1)
  model: "google/gemini-3-flash-preview"             # Optional provider/model override
  provider: "openrouter"                             # Optional built-in provider

# Or use a direct custom endpoint instead of provider:
delegation:
  model: "qwen2.5-coder"
  base_url: "http://localhost:1234/v1"
  api_key: "local-key"
```

:::tip
The agent handles delegation automatically based on the task complexity. You don't need to explicitly ask it to delegate — it will do so when it makes sense.
:::
