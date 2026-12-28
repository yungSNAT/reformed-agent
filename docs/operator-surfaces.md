# Operator commands and tools

Reference for Reformed Agent's own operator features: slash commands, orchestration and the optional
`ultra-feature-*` tools. Hermes Agent does not define them, so they sit outside the parity count.
New commands and tools must meet their acceptance checks and preserve existing behaviour. See the
[roadmap](roadmap.md#working-rules).

State files are under the Reformed Agent home, `~/.reformed-agent` by default.

## Slash commands

| Command | Actions | What it does |
| --- | --- | --- |
| `/commands` | `search <term>` | Lists commands by category. |
| `/boot` | `quick`, `profile [status\|list\|dev\|standard\|prod\|clear]` | Checks home, config, sign-in, tools and memory, with a fix for each failure. Warnings pass under `dev`, warn under `standard` and fail under `prod`. |
| `/walkthrough`, `/onboard` | `start [quick\|full]`, `next`, `done <step-id>`, `status`, `insights`, `reset` | Guided first run. Saves progress in `walkthrough/state.json` and events in `walkthrough/events.jsonl`. |
| `/compress rules` | `status`, `preview`, `set user\|project <key> <value>`, `clear user\|project`, `apply`, `recommend`, `autotune [apply [user\|project]]` | Merges built-in, user and project display limits and applies them to the terminal UI. `recommend` and `autotune` use the current conversation to preview the same changes and show where they would be saved. `autotune apply` saves the user settings across sessions and projects. Choose `autotune apply project` for this checkout only. |
| `/integrations` | `status`, `all`, `auth\|providers\|gateway\|memory`, `repair`, `snapshot` | Shows integration health. `repair` prints a plan; `snapshot` writes `logs/integrations-snapshot-<session>-<ts>.json`. |
| `/triage` | `status`, `list`, `eval <source> <payload>`, `queue <source> <payload>`, `feedback <source> <outcome> <payload>` | Scores an event and chooses `drop`, `notify`, `agent-run` or `escalate`. `eval` only reports. `queue` also adds an `agent-run` or `escalate` event to `/subconscious`, where it waits for `approve`; `run <id>` then starts it. High-risk events need `run <id> profile=dev`. Feedback shifts later scores from that source, and of events that repeat the same text, by at most 3. It is saved in `triage/learning.json`. |
| `/subconscious` | `status`, `add <prompt>`, `approve <id>`, `reject <id>`, `run [n\|id] [--dry-run] [profile=<name>]`, `profile [status\|list\|strict\|balanced\|dev\|clear]`, `clear` | Queues background tasks in `subconscious/queue.json`. Medium and high-risk tasks wait for `approve`. `run <id>` starts that task. Without an ID, `run` starts 1 task by default and at most 8. `strict` runs low-risk tasks only, `balanced` (default) blocks high-risk tasks and `dev` allows all. |
| `/swarm`, `/swarms` | `status`, `plan [concurrent\|sequential\|graph]`, `run [passes] [mode]`, `cancel`, `artifact [global]`, `on\|off\|voters\|models` | For [quorum runs](QUORUM_AGENTS.md), set at least 2 distinct models and run `/swarm on`. If fewer than 2 resolve, the prompt runs normally. Each voter makes 6 passes by default and at most 16. Set the number in `run` or `HERMES_QUORUM_VOTER_PASSES`. A result needs a majority. The mode affects the plan and confirmation only. Voters run one after another. `artifact` and `status` check the newest result named for the current session. If they cannot read it or verify its session ID, they report the problem and hide the path. They never fall back to an older result. `artifact global` can show the latest path across sessions even if the result is unreadable. Check `session_id` before using it. |

A profile set by `/boot` or `/subconscious` lasts until you exit. To keep one, set `HERMES_BOOT_PROFILE` or
`HERMES_SUBCONSCIOUS_PROFILE`. `profile=` on `/subconscious run` takes priority.

Feedback outcomes for `/triage` are `critical`, `confirmed`, `useful`, `neutral`, `false-positive` and `drop`.

`/auth status`, `/auth verify` and `/auth refresh` also check that this version meets the provider's
minimum for OAuth. To change the minimums, set `HERMES_OAUTH_GATE_MANIFEST_PATH` or write
`oauth-gate-manifest.json` in the home. `/integrations status` prints the source in use.

The `swarms` build feature only reports that compatibility support was compiled. Runs always use the
built-in quorum code in [`quorum_fanout.rs`](../crates/hermes-cli/src/app/app_impl_interaction/quorum_fanout.rs).

## The `ultra_autonomy` tool

Call `ultra_autonomy` with one of these actions. `outcome_rehearsal` scores the evidence you supply,
so check the actual results before review.

| Action | Purpose |
| --- | --- |
| `loop_evaluate` | Detects identical tool loops, repeated failures, turns with no action and repeated output. |
| `loop_record` | Saves a tool call for `loop_evaluate`. |
| `board_*` | Task boards in JSON with dependencies, blocked and question states, comments, attachments and token budgets. |
| `events` | Lists supported event names, consumers and purposes. It supplies no live updates. |
| `resource_plan` | Decides how many subagents to admit from CPU, memory, tokens and user overrides. |
| `memory_lifecycle` | Classifies supplied or default provider signals into hot, warm and archive groups. Stored memories stay in place. |
| `memory_resolve` | Proposes an action, retained content and a source note. It writes nothing to memory. |
| `channel_surface` | Maps skills, status and permissions across CLI, dashboard, gateway and Telegram. |
| `objective_bridge` | Turns objectives into board cards with dependencies and checks. |
| `outcome_rehearsal` | Scores the plan, tool use, verification, checkpoint and recovery evidence. |
| `recall_quality` | Scores recall against implementation and verification results. |

`status`, `help` and `service_plan`, which describes `reformed up`, are also available.

`/harness autonomy` lists these actions with sample output, not your saved boards. In a source build with
`hermes-http`, the dashboard server returns the same list under `result.autonomy` for `{"method":"harness.autonomy","params":{}}`.

## `hermes-http` behind a reverse proxy

A browser page may open a WebSocket only when its `Origin` matches the `Host` the server receives. Many
proxies replace `Host` with the internal address, so the upgrade answers 403. Do one of these:

- List the address people see in the browser, with its port unless it is the default one:
  `HERMES_HTTP_ALLOWED_ORIGINS=https://app.example.com`. Separate several origins with commas and
  include every page that calls the server, because the list replaces the comparison with `Host`.
- Or have the proxy pass the original `Host` on, for example `proxy_set_header Host $http_host;` in
  nginx.

With `HERMES_HTTP_ALLOW_UNAUTHENTICATED=1` the check covers every request except `/health` and
`/metrics`, and `Host` must also be an IP address, `localhost` or the host of a listed origin.

All clients behind the proxy count as one, because forwarded headers are ignored. They share
`HERMES_HTTP_RATE_LIMIT_PER_MINUTE`, which WebSocket keep-alive pings also spend, and the sign-in limits
of 5 failures a minute for one user name and 20 in total. Limit sign-in attempts for each client at the
proxy as well.

Set `HERMES_HTTP_WORKSPACE_ROOT` when a service manager or container starts the server in `/`.
Workspace calls such as `project.tree` and `harness.autonomy` are refused until it is set.

## The `ultra-feature-*` tools

These 16 tools are in [`ultra_features.rs`](../crates/hermes-tools/src/tools/ultra_features.rs) and
save state under `ultra_features/`. They are optional in chat. `reformed mcp serve` lists them
alongside the other built-in tools.

Treat access to this toolset as permission to run code and edit files. Use it only in a trusted
workspace. Do not rely on a separate approval prompt for each command. The
[external tool guard](../website/docs/user-guide/security.md#external-tool-guard) does not cover
these tools. No benchmark yet shows that they improve task results.

| Tool | Purpose |
| --- | --- |
| `ultra-feature-1` | Returns this list as JSON. |
| `ultra-feature-2` | Edits a file. If you pass `expected_hash`, it refuses when the file has changed. |
| `ultra-feature-3`, `ultra-feature-4` | Read and search `file://`, `http(s)://`, `pr://`, `issue://`, `skill://`, `session://`, `memory://`, `agent://` and `conflict://` addresses. |
| `ultra-feature-5` | Lists and resolves merge conflicts, with a backup and dry run. |
| `ultra-feature-6` | Code diagnostics, symbols, references, rename and code action previews. |
| `ultra-feature-7` | Checks for a debug adapter and builds launch and breakpoint plans. |
| `ultra-feature-8` | Queues edits for preview and acceptance. |
| `ultra-feature-9` | Finds and replaces symbols in Rust, Python, JavaScript, TypeScript and Go. |
| `ultra-feature-10` | Checks text you pass against saved regular expression rules and returns a verdict: allow, warn, inject, retry or abort. |
| `ultra-feature-11` | Reports blockers, risks and missing verification. |
| `ultra-feature-12` | Creates subagent workspaces and optional Git worktrees. |
| `ultra-feature-13` | Withheld in this release: it is not offered and refuses every call. |
| `ultra-feature-14` | Shortens output to errors, warnings, changed files and the last lines. |
| `ultra-feature-15` | Imports rules from other coding agents. |
| `ultra-feature-16` | Runs the [smoke checks](ultra-feature-benchmarks.md). |

## Tests

```bash
cargo run --locked -q -p hermes-parity-tools -- run-openhuman-p0-p1-gate
cargo run --locked -q -p hermes-parity-tools -- run-ultra-feature-benchmarks
cargo test -p hermes-cli --lib p2_
cargo test -p hermes-cli --lib p3_swarm
cargo test -p hermes-intelligence swarm_runtime
cargo test -p hermes-tools --lib ultra_autonomy
cargo test -p hermes-tools --lib harness_cockpit
```

The first command checks registration of `/commands`, `/boot`, `/walkthrough`, `/triage`,
`/subconscious` and `/integrations`. It runs 5 tests, including a separate check of
`/compress rules`. The `p3_swarm` tests cover `/swarm`.
