# hermes-eval

`hermes-eval` runs benchmark datasets against Hermes Agent rollouts and writes reproducible JSON reports.

## Quick Start

Run the configured smoke benchmark with a deterministic smoke rollout:

```bash
cargo run -p hermes-eval --bin hermes-bench -- \
  --benchmark crates/hermes-eval/benchmarks/configured-smoke.toml \
  --rollout smoke \
  --print-json
```

`--rollout=noop` remains accepted as a compatibility alias for older scripts.

Run against a real `AgentLoop` rollout:

```bash
cargo run -p hermes-eval --bin hermes-bench -- \
  --benchmark crates/hermes-eval/benchmarks/configured-smoke.toml \
  --rollout agent \
  --model nous:Hermes-4-70B \
  --concurrency 2
```

By default, reports are written to `evals/<benchmark>-<timestamp>.json`. Override with `--output`.

Run the seven-surface behavioral harness without model spend:

```bash
cargo run -p hermes-eval --bin hermes-bench -- \
  --benchmark crates/hermes-eval/benchmarks/live-behavioral-sota.toml \
  --rollout smoke \
  --output /tmp/hermes-live-behavioral-smoke.json \
  --print-json
```

Use the same manifest with `--rollout agent` for live interactive behavior checks.

## Concurrent session memory

On Linux, `session_memory` starts N one-shot sessions at once against a local mock provider and prints one JSON line with the peak and median of their summed resident (RSS) and proportional (PSS) memory. Each session runs the command after `--` in its own process group, with only `PATH`, its own `HOME` and its own `HERMES_HOME` in its environment. Its `config.yaml` is the template with `{base_url}` replaced by that session's URL on the mock, so any agent that reads `config.yaml` from `HERMES_HOME` can be measured. The mock answers `POST .../chat/completions` after `--delay-ms` and anything else with 404. A template without `{base_url}` is refused, as is a session home already in `--work`. A minimal template:

```yaml
model:
  default: mock
  provider: custom
  base_url: "{base_url}"
  api_key: local-mock
```

```bash
cargo run --release -p hermes-eval --example session_memory -- --sessions 5 --delay-ms 2000 \
  --config config.yaml --work /tmp/session-memory -- target/release/hermes-agent-ultra -z 'Reply with ok.'
```

A session counts every process in its group, every descendant of one, and every process counted in the previous sample that is still the same process (same pid and start time), so a helper that leaves the group and loses its parent stays counted. Sampling ends when every group is empty, or at `--timeout-ms`. A sample that finds no session process is skipped, never counted as zero. A run is marked `"valid": false`, with its reasons in `invalid`, and exits 1 when a session failed or made no chat request, no sample found all N sessions with a chat request in flight (`peak_concurrent_sessions`), no sample was taken, `/proc` could not be read or did not show a running session, PSS could not be read for a process, or the run timed out. Compare valid runs only.

At the end, every process left is stopped with SIGSTOP, so it cannot fork: those counted in the last sample that are still the same process, their descendants, and, after a timeout, every process in a session's group. `/proc` is read again until a read finds nothing new, at most 5 times, and each stopped process is then killed and counted in `left_running`. Before each signal the pid's start time is checked again; a pid that now names another process is skipped and counted in `reused_ids_skipped`.

Limits:

- The figures are totals over all N sessions. The peak is the largest sum at one sample, not a sum of per-process peaks.
- Samples are taken every `--interval-ms` at best, so a process or allocation shorter than that is missed and the peak is a lower bound. Reading `/proc` takes longer as processes grow in number and size, so the effective interval is `elapsed_ms` divided by `samples`.
- RSS counts a shared page once per process. PSS divides it amongst them, and falls when unrelated processes on the host map the same files.
- Swap and kernel memory are not counted.
- A process the session did not start, such as a helper an outside daemon starts for it, is not counted; nor is one that leaves its group and loses its parent before any sample sees it.
- A child between `vfork` (or `posix_spawn`) and `exec` shares its parent's memory but has its own `/proc` entry, so a sample in that window counts that memory twice.
- The median runs from the first spawn until the last group empties, so a lingering helper pulls it down.
- Signals go through `kill(1)` by pid. A pid reused between its start-time check and the signal can still be signalled, and start times are in clock ticks, so a process given the pid of one started in the same tick passes the check. A process forked after the last cleanup read is not killed.
- One run gives one figure with no spread; repeat runs to see it.

## Dataset Format

Datasets are `.toml` or `.json` files with:

- `benchmark`: metadata (`id`, `name`, `source`, `version`)
- `tasks[]`: each task includes:
  - `task_id`, `instruction`
  - optional `category`, `context`, `timeout_secs`
  - optional heuristic checks: `expected_contains`, `expected_regex`, `expected_any`, `min_length`
  - optional `judge_prompt` for LLM-as-judge (enabled via `HERMES_EVAL_LLM_JUDGE=1`)

LLM judge settings:

- `HERMES_EVAL_JUDGE_API_KEY` (or `OPENAI_API_KEY`)
- `HERMES_EVAL_JUDGE_BASE_URL` (default `https://api.openai.com/v1`)
- `HERMES_EVAL_JUDGE_MODEL` (default `gpt-4o-mini`)
