---
sidebar_position: 3
title: "Agent Loop Internals"
description: "How AgentLoop calls models, runs tools, reports progress, falls back and compacts"
---

# Agent Loop Internals

`AgentLoop` in `crates/hermes-agent/src/agent_loop.rs` runs a turn: it sends the conversation to the model, runs the tools that the model asks for and repeats until the model gives an answer. Its parts are in `crates/hermes-agent/src/agent_loop/`.

## Core Responsibilities

`AgentLoop`:

- builds the system prompt and the list of tools
- chooses the protocol for the provider
- calls the model, and stops the call if the user interrupts
- runs tool calls
- keeps the message history
- retries, falls back to another provider and compacts the history
- limits the number of model calls in a turn

## Two Entry Points

Both methods take the messages and an optional list of tools, and return `Result<AgentResult, AgentError>`:

| Method | File | Use |
|--------|------|-----|
| `run` | `agent_loop/methods_run.rs` | Returns the whole answer at the end |
| `run_stream` | `agent_loop/methods_run_stream.rs` | Also passes each part of the answer to a callback as it arrives |

Both call `run_unified` in `agent_loop/run_core/driver.rs`, so the steps are the same.

`AgentResult` is in `crates/hermes-core/src/types.rs`. It has the messages, the number of turns, token use and tool errors, and says whether the agent finished or was interrupted.

## API Modes

`ApiMode` in `crates/hermes-agent/src/smart_model_routing.rs` has 4 values:

| API mode | Used for |
|----------|----------|
| `chat_completions` | OpenAI-compatible endpoints, which is most providers and local servers |
| `codex_responses` | The OpenAI Responses API |
| `anthropic_messages` | The Anthropic Messages API |
| `bedrock_converse` | Amazon Bedrock |

The conversation has the same `Message` type in every mode. The provider code converts it to and from each protocol.

**The mode comes from the first of these that applies:**

1. The provider's configured `api_mode`
2. The provider's address, through `detect_api_mode_for_url`. For example, `api.anthropic.com` gives `anthropic_messages`.
3. The default, `chat_completions`

## Turn Lifecycle

```text
run_unified()
  1. Set up the turn and the system prompt                      run_core/setup.rs
  2. Stop here if the user interrupted
  3. Stop here if the turn has made its last allowed model call
  4. Call the model, with retries                               run_core/llm_step.rs
  5. Add the model's message to the history
  6. No tool calls? Go to step 8
  7. Run the tools, add the results and go back to step 2       run_core/tool_step.rs
  8. Finish and return the result                               run_core/finalize.rs
```

### Message Format

A `Message` has a `MessageRole`: `System`, `User`, `Assistant` or `Tool`. An assistant message can have tool calls. Each result is a `Tool` message whose `tool_call_id` names the call that it answers. Keep a call and its result together when you change the history, because providers refuse a request that has only one of them.

## Interruptible API Calls

`run_core/mode.rs` waits for the model and for an interrupt at the same time, with `tokio::select!`. If the interrupt comes first, the loop drops the request.

- `interrupt.rs` has the stop signal.
- `steer.rs` has messages that the user sends to guide a turn that is still running.

For what the user sees, see [CLI](/user-guide/cli).

## Tool Execution

### Sequential vs Concurrent

`execute_tool_calls` in `agent_loop/methods_tools_background.rs` runs a batch:

- `delegate_task` calls that the orchestrator handles run first, one at a time.
- The other calls run together as Tokio tasks, up to the concurrency limit.
- If the user stops the turn, calls that have not started are skipped. Each skipped call gets a result that says so.

### Execution Flow

```text
execute_tool_turn()
  1. Check that each tool exists and that its arguments are valid JSON
  2. Limit the number of delegate_task calls
  3. Fire the pre_tool_call hook and on_tool_start
  4. Run the batch through the registry in crates/hermes-tools/src/registry.rs
  5. Add the results to the history
```

The `terminal` tool checks a command against `crates/hermes-tools/src/approval.rs` before it runs it.

## Callback Surfaces

`AgentCallbacks` in `agent_loop/runtime_state.rs` lets each entry point show progress. Every callback is optional:

| Callback | When it runs |
|----------|--------------|
| `on_thinking` | The model sends reasoning text |
| `on_stream_delta` | A part of the answer arrives |
| `on_tool_start` | A tool call begins |
| `on_tool_complete` | A tool call finishes |
| `on_tool_outcome` | Straight after `on_tool_complete`, to say whether the call failed |
| `on_step_complete` | A model response is complete |
| `status_callback` | There is a notice, such as a retry or a nearly full context |
| `background_review_callback` | A background review of memory or skills ends |
| `background_delegation_callback` | A background subagent finishes |

## Budget and Fallback Behaviour

### Turn Limit

`max_turns` limits the model calls in a turn. The default is 250, and 0 means no limit. At the limit, `handle_max_iterations` asks the model for a summary of the work so far.

A subagent has its own limit, `delegation.max_iterations`. The default is 0, which means no limit. See [Delegation](/user-guide/features/delegation).

### Fallback Model

Set `fallback_model`, or a list in `fallback_models`, in `config.yaml`. When the main provider keeps failing, the loop tries each fallback in order. See [Fallback Providers](/user-guide/features/fallback-providers).

## Compaction and Persistence

### When Compaction Runs

- When the history is over 80% of the context budget
- When a provider refuses a request because it is too long

### What Happens

`agent_loop/compaction_gate.rs` first moves old tool results out of the history. If that is not enough, `ContextCompressor` in `context.rs` replaces older messages with a summary and keeps the recent ones. If the history fills again straight away, automatic compaction can pause and warn the user.

### Session Persistence

At the end of a turn, `session_persistence.rs` saves the conversation in SQLite. Continue it later with `/resume` or `reformed chat --resume`.

## Key Source Files

Paths are relative to `crates/hermes-agent/src/`:

| File | Purpose |
|------|---------|
| `agent_loop.rs` | `AgentLoop` and its modules |
| `agent_loop/run_core/` | The steps of a turn |
| `agent_loop/methods_tools_background.rs` | Runs tools and handles the turn limit |
| `agent_loop/methods_prompt_llm.rs` | Builds the system prompt and the model request |
| `agent_loop/compaction_gate.rs` | Decides when to compact |
| `context.rs` | `SystemPromptBuilder`, `ContextManager` and `ContextCompressor` |
| `provider.rs` | Provider clients |
| `fallback.rs` | Fallback chain |
| `sub_agent_orchestrator.rs` | Subagents |

## Related Docs

- [Provider Runtime Resolution](./provider-runtime.md)
- [Prompt Assembly](./prompt-assembly.md)
- [Context Compression & Prompt Caching](./context-compression-and-caching.md)
- [Tools Runtime](./tools-runtime.md)
- [Architecture Overview](./architecture.md)
