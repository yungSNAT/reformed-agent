# Shared-Different Backlog

Generated: `2026-12-22T01:36:12.526611+00:00`

## Summary

- Total shared-different paths: `835`
- Pending classification: `0`
- Pending functional review: `0`
- Deferred review (counted, not cleared): `1`
- Cleared non-runtime: `335`
- Cleared intentional divergence: `499`

## Status Counts

| Status | Count |
| --- | ---: |
| `cleared_intentional_divergence` | 499 |
| `cleared_non_runtime` | 335 |
| `deferred_review` | 1 |

## Workstream Counts

| Workstream | Count |
| --- | ---: |
| `WS3` | 99 |
| `WS4` | 236 |
| `WS5` | 478 |
| `WS6` | 1 |
| `WS8` | 21 |

## Pending Classification

| Path | Workstream | Action |
| --- | --- | --- |

## Pending Functional Review By Prefix

| Classification Path | Count |
| --- | ---: |

## Deferred

Not yet shown to match in Rust; each row is counted and has a review date.

| Path | Review date | Ledger | Reason |
| --- | --- | --- | --- |
| `plugins/dashboard_auth/basic/__init__.py` | 2027-02-18 | R2338 | Compared b51fbc73 with v0.23.2: upstream reworked the dashboard basic-auth provider (session revocation list, token kind and expiry checks, non-interactive mixin). Rust does not run this Python plugin, and no Rust code implements a basic-auth dashboard provider. Deferred until the dashboard auth providers are ported or dropped. |
