# Anneal formal verification (`verify/anneal`)

Machine-checked Lean 4 / MIR formal verification proofs run by
[`cargo-anneal`](https://github.com/google/anneal) against unmodified Rust
source files in this repository.

## Verified crates and units

| Unit | Target Rust module | Scope / profile | Specification |
| --- | --- | --- | --- |
| `local-probe-ip-policy` | `crates/hermes-intelligence/src/local_probe/ip_policy.rs` | Whole crate (`CrateTheorem`), Profile v1 | Exact equivalence over all `u64` context lengths (`[1024, 10_000_000]`), all `u32` IPv4 addresses (RFC 1918, loopback, CGNAT excluding Alibaba metadata `100.100.100.200`) and all `(u64, u64)` IPv6 addresses (loopback `::1`, ULA `fc00::/7` excluding AWS EC2 metadata `fd00:ec2::254`, IPv4-mapped delegation), plus explicit SSRF refusal theorems for `169.254.0.0/16`, `100.100.100.200`, `0.0.0.0`, `::ffff:169.254.0.0/112`, `fe80::/10` and `fd00:ec2::254` |

## Running locally (x86-64 Linux)

```bash
cargo install cargo-anneal --version 0.2.0-alpha.19 --locked
cargo-anneal setup

./scripts/run-anneal.sh
```

`scripts/run-anneal.sh` discovers every `verify/anneal/*/request.json`
automatically and fails closed unless every Receipt Schema v3
(`schema_version == 3`) reports the status matching its declared scope kind
(`crate_verified` or `selected_unit_verified`), `taint_reasons == []`,
`spec_warnings == []`, empty `excluded_items` and `configuration.assumed_stubs`,
complete kernel replay (`audit.replay == true`, `audit.exactType == true`,
`audit.sorryDeclarations == []`, non-empty `audit.kernelsPassed`, positive
integer `audit.replayedDeclarations`) and a sandboxed `elaboration_sandbox`
(`linux_bwrap` or `linux_landlock_seccomp`).

## Scope and limits

- `cargo-anneal 0.2.0-alpha.19` is Stage 0 alpha software; receipts are
  contract-checking evidence alongside unit tests, mutation testing and
  integration tests, not a standalone security guarantee.
- Request-mode capture compiles only files that build with `core`/`std` alone
  (no external crates), so proofs target isolated pure scalar policy kernels.
