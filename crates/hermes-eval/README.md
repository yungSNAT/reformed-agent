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

On Linux, `session_memory` starts N one-shot sessions at once against a local mock provider and prints one JSON line with the peak and median of their summed resident (RSS) and proportional (PSS) memory. Each session runs the command after `--` through `setsid(1)`, so it leads its own POSIX session and process group and no process outside that session can join the group, with only `PATH`, its own `HOME` and its own `HERMES_HOME` in its environment. Its `config.yaml` is the template with `{base_url}` replaced by that session's URL on the mock, so any agent that reads `config.yaml` from `HERMES_HOME` can be measured. The mock answers `POST .../chat/completions` after `--delay-ms` and anything else with 404. A template without `{base_url}` is refused, as are a session home already in `--work` and a command that does not exist, is not a file or has no execute bit (a bare name is looked up in the absolute entries of the runner's `PATH`), and so is a `/proc` whose `self/status` does not give the runner's pid as its only `NSpid` (one from another pid namespace, or a kernel that does not report `NSpid`). A minimal template:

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

A session counts every process in its group, every descendant of one, and every process counted in the previous sample that is still the same process (same pid and start time), so a helper that leaves the group and loses its parent stays counted. Sampling ends when every group is empty, or at `--timeout-ms`. A sample that finds no session process, or whose processes all exit before their sizes are read, is skipped, never counted as zero. A run is marked `"valid": false`, with its reasons in `invalid`, and exits 1 when a session failed or made no chat request, no sample found all N sessions with a chat request in flight (`peak_concurrent_sessions`), no sample was taken, `/proc` could not be read or did not show a running session, PSS could not be read for a process, or the run timed out. Compare valid runs only.

At the end, every process cleanup finds is stopped with SIGSTOP, so it cannot start another fork: those counted in the last sample that are still the same process, their descendants, and every process in the group of a session not yet reaped (one that timed out, say). `/proc` is read again until a read finds nothing new, at most 5 times, and each stopped process is then sent SIGKILL; the processes cleanup misses are listed under Limits. `left_running` counts the processes signalled, not those that died: the exit status of `kill` is not read, so a process the runner may not signal is still counted. Before each signal the pid's start time is checked again; a pid that now names another process is skipped and counted in `reused_ids_skipped`.

When `/proc` cannot be read at cleanup, the sessions not yet reaped (and the `--version` command, if it timed out) are stopped and killed, by pid, and `invalid` says so. Of their other processes, those an earlier cleanup read stopped are killed if their `stat` can still be read, and otherwise stay stopped; the rest keep running. When the runner itself fails after the sessions start (it cannot start a session, check whether one has exited, or run `kill`), it prints no report and exits 1: each session not yet reaped, and the `--version` command if not yet reaped, is killed by pid as the runner exits, and every other process the sessions started keeps running, or stays stopped if a cleanup read stopped it.

Limits:

- The figures are totals over all N sessions. The peak is the largest sum at one sample, not a sum of per-process peaks.
- Samples are taken every `--interval-ms` at best, so a process or allocation shorter than that is missed and the peak is a lower bound. Reading `/proc` takes longer as processes grow in number and size, so the effective interval is `elapsed_ms` divided by `samples`.
- RSS counts a shared page once per process. PSS divides it amongst them, and falls when unrelated processes on the host map the same files.
- Swap and kernel memory are not counted.
- A process the session did not start, such as a helper an outside daemon starts for it, is not counted; nor is one that leaves its group and loses its parent before any sample sees it.
- A child between `vfork` (or `posix_spawn`) and `exec` shares its parent's memory but has its own `/proc` entry, so a sample in that window counts that memory twice.
- The median runs from the first spawn until the last group empties, so a lingering helper pulls it down.
- Signals go through `kill(1)` by pid. A pid reused between its start-time check and the signal can still be signalled, and start times are in clock ticks, so a process given the pid of one started in the same tick passes the check. That signal can be SIGSTOP, which leaves the unrelated process stopped, and when the runner is root that process can belong to any user. A process forked after the last cleanup read is not killed, nor is a process not counted in the last sample whose parent exited before the first cleanup read (a double fork after the last sample). A group id is trusted whilst any process has it as its group, without a start time: if a group's last process exits between 2 samples and its id is reused within one interval for an unrelated process that leads a group, that process is counted, stopped and killed.
- A process whose main thread has exited whilst its other threads run shows as a zombie in `/proc/<pid>/stat`, so it is not counted, stopped or killed, and its group can look empty and end sampling early.
- Interrupting the runner (Ctrl-C, say) leaves the sessions running: each leads its own POSIX session, so the terminal's signal reaches the runner alone, and nothing is cleaned up.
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
