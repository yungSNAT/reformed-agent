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

On Linux, `session_memory` starts N one-shot sessions at once against a local mock provider and prints the peak and median of their summed resident (RSS) and proportional (PSS) memory as JSON. A session counts every process in its process group or descended from it. The config template's `{base_url}` becomes the mock's URL; the command after `--` can be any agent that reads `config.yaml` from `HERMES_HOME`:

```bash
cargo run --release -p hermes-eval --example session_memory -- --sessions 5 --delay-ms 2000 \
  --config config.yaml --work /tmp/session-memory -- target/release/hermes-agent-ultra -z 'Reply with ok.'
```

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
