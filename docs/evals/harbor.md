# Harbor adapter and repository-graded evals

This document covers roadmap item 5.1: the Harbor installed-agent adapter for
Reformed Agent and the test-graded repository suite in `hermes-eval`.

## Harbor adapter

The adapter lives at `scripts/harbor/reformed_agent.py` and implements
`ReformedAgent`, a `BaseInstalledAgent` named `reformed-agent`. It was checked
against Harbor revision `47efc985451cfd9f2a8708ad6162c3f999cecc41` (Harbor
0.32.0). Pin that Harbor revision, the Reformed Agent version, the model, the
provider, the machine and the task set for every comparison run.

### Run a published dataset

Harbor imports custom agents from a Python module path, so make the adapter
directory importable and pass `-a reformed_agent:ReformedAgent`. Setting
`PYTHONPATH="$PWD"` and passing `-a scripts.harbor.reformed_agent:ReformedAgent`
also works when the repository root is on the import path:

```bash
PYTHONPATH="$PWD/scripts/harbor" harbor run \
  -d terminal-bench/terminal-bench-cpu@4.1.0 \
  -a reformed_agent:ReformedAgent \
  -m openai/gpt-5 \
  --ak version=v1.0.0 \
  --n-samples 5 \
  --n-concurrent 4 \
  --jobs-dir /tmp/harbor-5.1-reformed
```

Verify the dataset reference and resolved trial count first:

```bash
PYTHONPATH="$PWD/scripts/harbor" harbor run --dry-run \
  -d terminal-bench/terminal-bench-cpu@4.1.0 \
  -a reformed_agent:ReformedAgent \
  -m openai/gpt-5 \
  --ak version=v1.0.0 \
  --n-samples 5
```

The acceptance run for 5.1 uses 20 fixed Terminal-Bench 4.1 CPU tasks, chosen
and recorded before any trial starts. Select them with repeated
`--include-task-name` (`-i`) flags or a Harbor job config, and keep the same
task IDs for every agent and every repeat. Do not use the full 63-task set for
5.1; that is 5.2. Record the task IDs alongside the raw job output.

### Baselines

Use the same model, provider, machine, limits and task IDs for each agent:

```bash
# Hermes Agent (pin Harbor and record the installed Hermes revision)
PYTHONPATH="$PWD/scripts/harbor" harbor run \
  -d terminal-bench/terminal-bench-cpu@4.1.0 \
  -a hermes \
  -m openai/gpt-5 \
  --n-samples 5 \
  --jobs-dir /tmp/harbor-5.1-hermes

# Minimal control agent
PYTHONPATH="$PWD/scripts/harbor" harbor run \
  -d terminal-bench/terminal-bench-cpu@4.1.0 \
  -a nop \
  -m openai/gpt-5 \
  --n-samples 5 \
  --jobs-dir /tmp/harbor-5.1-nop
```

The Hermes adapter installs from `main` by default, so pin its Harbor revision
and record the Hermes version it installs. The `nop` control is Harbor's
built-in minimal agent. The 5.1 acceptance condition is that all three agents
complete 20 tasks x 5 samples with no harness errors; it supports no
performance claim. Follow the [comparison rules](../competitive/README.md#rules-for-comparisons)
and publish configuration, scripts and raw results with any table.

### Installation and configuration

`ReformedAgent.install()` requests `curl`, `bash`, `ca_certificates`,
`coreutils`, `tar` and `xz`, then installs the CLI into
`$HOME/.local/bin` with:

```bash
curl -fsSL https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/scripts/install.sh \
  | bash -s -- --skip-setup --dir "$HOME/.local/bin"
```

When `--ak version=<tag>` is supplied, `--version <tag>` is passed to the
installer. `get_version_command()` runs `reformed --version` and strips the
`Reformed Agent ` prefix.

At run time the adapter writes `/tmp/reformed-agent/config.yaml` with a
provider route selected from the Harbor API format:

| Harbor API format | Reformed Agent route | `api_mode` |
| --- | --- | --- |
| `openai_chat_completions` | `openai` | `chat_completions` |
| `anthropic_messages` | `anthropic` | `anthropic_messages` |
| `openai_responses` | `openai-codex` | `codex_responses` |

The config names `api_key_env: REFORMED_AGENT_API_KEY` and never contains the
API key itself. Harbor's auth resolution selects a key from provider variables
such as `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `OPENROUTER_API_KEY` or the
agent-specific `REFORMED_AGENT_API_KEY`, and projects it into
`REFORMED_AGENT_API_KEY` in the run environment. Base URLs come from
`--base-url`, provider URL variables or `REFORMED_AGENT_BASE_URL`; default
endpoints cover OpenAI Chat Completions/Responses, Anthropic Messages,
OpenRouter, DeepSeek, Gemini's OpenAI-compatible endpoint, Meta, MiniMax and
OpenAI Codex. Unknown providers require `--base-url`. An explicit
`--api-format` also requires a resolved endpoint. An empty selected key is
accepted for keyless local endpoints.

`run()` sends the instruction through `REFORMED_AGENT_INSTRUCTION`, not the
shell command line, runs:

```bash
export PATH="$HOME/.local/bin:$PATH" &&
unset HERMES_QUERY_DISABLE_TOOLS &&
reformed --oneshot="$REFORMED_AGENT_INSTRUCTION" \
  --model="$REFORMED_AGENT_MODEL" \
  --output-format=ndjson \
  2>&1 </dev/null | stdbuf -oL tee /logs/agent/reformed-agent.ndjson
```

and sets `HERMES_HOME=/tmp/reformed-agent`, `TERMINAL_ENV=local`,
`HERMES_YOLO_MODE=1`, `HERMES_INTERACTIVE=1` and
`HERMES_SKIP_MEMORY=1`. Turns are uncapped by default via
`HERMES_MAX_TURNS_UNLIMITED=1`; `--ak max_turns=N` adds
`--max-turns=N`. After the run, `populate_context_post_run()` reads the last
`{"type":"result",...}` line and records prompt tokens, completion tokens,
cache-read tokens and cost (`usage.estimated_cost`, falling back to
`session_cost_usd`).

### Local adapter self-check

`scripts/harbor/self_check.py` exercises metadata, version parsing, install
commands (including version pinning), auth routing and endpoints, generated
config (including that no secret is written), run command/environment, turn
limits and usage parsing. It uses the real Harbor classes when Harbor is
importable and bundled fallback classes otherwise:

```bash
python scripts/harbor/self_check.py
```

## Repository-graded `hermes-eval` suite

The phrase-graded seven-surface manifest has been replaced by
`crates/hermes-eval/benchmarks/repository-tasks.toml`, which contains 10
repository tasks. Each task has:

- a fixture under `crates/hermes-eval/benchmarks/repositories/<task_id>/`
  containing `lib.sh`, `tests/run.sh` and any data files;
- a solved reference under
  `crates/hermes-eval/benchmarks/solutions/<task_id>/lib.sh` used by local
  tests;
- manifest fields `repository = "repositories/<task_id>"` and
  `test_command = ["sh", "tests/run.sh"]`.

`RepositoryVerifier` copies the rollout's `workspace` (or the pristine fixture
when the rollout has no workspace) into a temporary directory, restores the
fixture's `tests/` directory over the workspace so test edits cannot hide
regressions, runs the `test_command` argv with a timeout, and grades the exit
status. Passing produces score 1.0 with metadata
`{"judge":"tests","command":[...],"exit_code":0}`; failure includes the exit
code and up to the last 4000 characters of output. Missing fixtures, invalid
commands, missing workspaces, spawn failures and timeouts return verification
errors.

Run the local suite checks:

```bash
cargo test -p hermes-eval --test repository_tasks
cargo run -p hermes-eval --bin hermes-bench -- \
  --benchmark crates/hermes-eval/benchmarks/repository-tasks.toml \
  --rollout smoke \
  --print-json
```

The smoke rollout returns no workspace, so the verifier grades the pristine
fixtures and reports their failing tests; the integration tests also overlay
each solved reference and verify it passes. The phrase-graded
`configured-smoke.toml` manifest remains for the existing smoke, judge and
linked-home tests.

## Status and limits

The adapter and repository tasks are verified locally with the Rust test suite,
the fallback self-check and a scratch self-check against the pinned Harbor
revision's classes. The external 20-task x 5-sample Terminal-Bench 4.1 CPU run
requires Harbor, Docker and the dataset images and has not been executed as
part of this change; no benchmark results are claimed here. Verify the dataset
reference with `harbor run --dry-run` before starting the acceptance run.
