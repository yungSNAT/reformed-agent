# Workstream Status

- Local HEAD: `af0673ecfe36b85b15cef96f200b1736694d124f`
- Upstream: `upstream/parity-reference` (`a6d60eda2aa6d0bf59189a79647ca8e35600a141`)

| Workstream | Title | State |
| --- | --- | --- |
| `WS2` | Core runtime parity | **in_progress** |
| `WS3` | Tools/adapters parity | **in_progress** |
| `WS4` | Skills parity | **in_progress** |
| `WS5` | UX parity | **in_progress** |
| `WS6` | Tests and CI parity | **in_progress** |
| `WS7` | Security/secrets/store/webhook parity | **complete** |
| `WS8` | Compatibility and divergence policy | **complete** |

## WS2 — Core runtime parity

- State: **in_progress**
- Live cron backend wired in gateway, app, chat, and ACP runtime paths.
- Runtime tool bridge refreshed from live registry in gateway handlers.
- Metrics: `{"wiring_sites_detected": 1}`

## WS3 — Tools/adapters parity

- State: **in_progress**
- send_message tool wired to live gateway backend in gateway runtime.
- clarify tool wired to channel backend in gateway and stdio backend in CLI runtimes.
- cronjob tool wired to live scheduler backend.
- 1 rows are deferred or not rechecked, so not yet shown to match in Rust (docs/parity/shared-diff-backlog.md and the coverage manifests).
- Metrics: `{"rows_not_shown_matching": 1, "runtime_wiring_functions": 4}`

## WS4 — Skills parity

- State: **in_progress**
- Upstream skills catalogs audited against local tree.
- Intentional divergence documented for skills and optional-skills vendoring.
- Metrics: `{"divergence_documented": false, "local_skill_files": 1003, "upstream_skill_files": 1128}`

## WS5 — UX parity

- State: **in_progress**
- Rust CLI/TUI runtime validated through e2e_cli and gateway e2e smoke tests.
- Web/UI upstream trees classified as intentional divergence in Rust-first mode.
- 162 rows are deferred or not rechecked, so not yet shown to match in Rust (docs/parity/shared-diff-backlog.md and the coverage manifests).
- Metrics: `{"divergence_documented": true, "e2e_cli_tests": 24, "rows_not_shown_matching": 162}`

## WS6 — Tests and CI parity

- State: **in_progress**
- No separate parity fixture command was detected. Workspace tests can include the fixtures.
- 293 rows are deferred or not rechecked, so not yet shown to match in Rust (docs/parity/shared-diff-backlog.md and the coverage manifests).
- Metrics: `{"ci_jobs": 3, "parity_gate_present": false, "rows_not_shown_matching": 293}`

## WS7 — Security/secrets/store/webhook parity

- State: **complete**
- Webhook listener/worker uses a durable local SQLite queue.
- Launchd setup includes runtime-role/host guards and webhook secret automation.
- Upstream sync script includes strict risk gate.
- Metrics: `{"security_scripts_present": 4}`

## WS8 — Compatibility and divergence policy

- State: **complete**
- Compatibility policy defines rust-native default, bounded FFI fallback, and divergence governance.
- Intentional divergences are codified in docs/parity/intentional-divergence.json.
- Metrics: `{"divergence_items": 29, "policy_exists": true}`

