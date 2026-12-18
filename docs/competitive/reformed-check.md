# Reformed Agent v0.25.0 review and change log

**16 December 2026** · [Reformed Agent v0.25.0](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.0) · [Mercury v0.4.0](https://github.com/itsflownium/mercury-hermes-rust-rewrite/releases/tag/v0.4.0)

The biggest user-facing fix is a file read that used to spend two extra model requests rewriting a correct answer. With the patched CLI, the same task finishes in **two requests instead of four** and succeeds under a three-turn limit. A separate packaging change lets the rebuilt Linux desktop start on Ubuntu 24.04.

The two test changes cover three platform aliases and correct an expectation on Ubuntu’s Git 2.43. The four changes touch **six files, with 195 insertions and 5 deletions**, excluding this report. The selected Rust checks finished with **2,074 passed, zero failed and one existing ignored example**. The rebuilt CLI completed **all nine scripted cases**.

**Which release would I choose?** For CLI automation and coding on a memory budget, I would start with Reformed. For a desktop that keeps work running when the window closes, I would choose Mercury. Reformed used 51% less first-launch desktop memory in the Linux trials. Mercury sent smaller default requests. The tests used a scripted local model endpoint, so they cannot rank model intelligence or real-world task speed.

[Changes](#changes) · [Test results](#test-results) · [Task comparison](#task-comparison) · [Optional profiles](#optional-profiles) · [Resource use](#resource-use) · [Desktop and automation](#desktop-and-automation) · [Reproduction](#reproduction) · [Next steps](#next-steps)

## Changes

These patches are on the [fork’s review branch](https://github.com/JesterlyFella/reformed-agent/tree/review/reformed-check). The published v0.25.0 packages still contain the original behavior. Each change can be reviewed independently.

| Review | Upstream submission | Independent commit | Diff |
|---|---|---|---:|
| Platform aliases | [PR 1317](https://github.com/yungSNAT/reformed-agent/pull/1317) | [`c9f1d2fc`](https://github.com/JesterlyFella/reformed-agent/commit/c9f1d2fc303d14745bcd8104d93547e51609dc69) | +25 / −0 |
| File-read focus | [PR 1318](https://github.com/yungSNAT/reformed-agent/pull/1318) | [`e6060e9c`](https://github.com/JesterlyFella/reformed-agent/commit/e6060e9cc06599c1729ed162ff0592d9af6a533d) | +160 / −1 |
| Linux AppImage | [PR 1319](https://github.com/yungSNAT/reformed-agent/pull/1319) | [`543b630e`](https://github.com/JesterlyFella/reformed-agent/commit/543b630e91219447425453c922ae43e6099e2939) | +3 / −1 |
| Git snapshot | [PR 1320](https://github.com/yungSNAT/reformed-agent/pull/1320) | [`f00625a9`](https://github.com/JesterlyFella/reformed-agent/commit/f00625a988619e17267ad36d59428ffbab7ddd17) | +7 / −3 |

| Change | File | Added | Removed |
|---|---|---:|---:|
| Alias integration test | [`platform_alias_overrides.rs`](https://github.com/JesterlyFella/reformed-agent/blob/c9f1d2fc303d14745bcd8104d93547e51609dc69/crates/hermes-tool-planning/tests/platform_alias_overrides.rs) | 25 | 0 |
| File-read focus check | [`repo_research.rs`](https://github.com/JesterlyFella/reformed-agent/blob/e6060e9cc06599c1729ed162ff0592d9af6a533d/crates/hermes-agent/src/agent_loop/finalizer_helpers/repo_research.rs) | 54 | 1 |
| Test registration | [`agent_loop.rs`](https://github.com/JesterlyFella/reformed-agent/blob/e6060e9cc06599c1729ed162ff0592d9af6a533d/crates/hermes-agent/src/agent_loop.rs) | 4 | 0 |
| Five file-read tests | [`read_file_focus.rs`](https://github.com/JesterlyFella/reformed-agent/blob/e6060e9cc06599c1729ed162ff0592d9af6a533d/crates/hermes-agent/src/agent_loop/tests/read_file_focus.rs) | 102 | 0 |
| Linux desktop packaging | [`release.yml`](https://github.com/JesterlyFella/reformed-agent/blob/543b630e91219447425453c922ae43e6099e2939/.github/workflows/release.yml) | 3 | 1 |
| Git snapshot test | [`coding_context.rs`](https://github.com/JesterlyFella/reformed-agent/blob/f00625a988619e17267ad36d59428ffbab7ddd17/crates/hermes-agent/src/coding_context.rs) | 7 | 3 |
| **Total before documentation** | **6 files** | **195** | **5** |

Of the added lines, 138 cover tests and test registration, 54 are in the runtime helper and 3 are in the release workflow. The four patches leave dependencies, the lockfile, default tool lists and user settings unchanged.

### 1. Preserve custom tool lists for platform aliases

Added `platform_aliases_preserve_explicit_toolsets` as a standalone integration test. Each case starts with a fresh `GatewayConfig`, inserts the exact list under its canonical key and calls `configured_platform_toolsets` with an alias. The test compares the complete list, including order.

| Alias as a Rust literal | Key | Expected tools |
|---|---|---|
| `"  Dc "` | `discord` | `["terminal", "web"]` |
| `"\tTG "` | `telegram` | `[]` |
| `" Local "` | `cli` | `["session_search"]` |

The original lookup already passed these cases. The test protects case folding, whitespace handling and the distinction between an absent override and a deliberately empty list. This first commit contains just the one test file.

### 2. Avoid unnecessary rewrites after a successful file read

The failing case used this prompt.

> Use read_file to read sample.txt and return the verification code.

The tool read the file once. The answer named `sample.txt` and returned the right value. The final check treated `read_file` as the only explicit reference in the prompt and asked the model twice to rewrite the answer because the tool name was missing. Repeating the tool name in the answer avoided the problem on the original release.

The new `answer_names_requested_read` helper accepts the filename as evidence that the answer stayed on task only when all three conditions hold.

1. The only explicit reference extracted from the prompt is `read_file`.
2. The current turn contains a matching assistant call and a later tool result. The tool name and call ID agree, the payload contains a string result and there is no error field.
3. The exact requested path appears as a complete name in both the prompt and the answer. Quotes, surrounding punctuation, leading dots and spaces inside a filename are handled.

| Regression test | What it protects |
|---|---|
| `a_completed_read_can_anchor_the_reply_by_its_requested_filename` | Accepts the requested file and rejects generic text, prefixes, suffixes and a different hidden file. |
| `quoted_paths_preserve_leading_dots_and_spaces` | Distinguishes `.sample.txt` and `sample copy.txt` from `sample.txt`. |
| `a_read_must_match_the_current_request` | Rejects a different request, an additional explicit reference or a read from an earlier turn. |
| `incomplete_or_failed_calls_keep_the_existing_focus_check` | Rejects missing results, a wrong call ID, a wrong tool, an error alongside a result and malformed output. |
| `unrelated_or_invalid_tool_arguments_do_not_count` | Rejects an unrelated tool, wrong path, absent path or invalid arguments. |

The positive case failed on the original implementation. Two added filename checks also caught a flaw in the first revision, which stripped a leading dot and split on spaces. All five tests passed after the correction.

This check evaluates whether the answer refers to the requested file. It cannot establish that every statement in the answer is true. Omitting the path or changing its spelling can still trigger the existing retry logic. Other references and the retry cap keep their existing behavior.

### 3. Build the Linux desktop on Ubuntu 24.04

The published AppImage failed to open on Ubuntu 24.04. Inspecting the two executables separately showed that the desktop needed `GLIBC_2.43` while the bundled engine needed `GLIBC_2.39`. Ubuntu 24.04 supplies glibc 2.39.

The workflow now pins only the Linux desktop packaging job to `ubuntu-24.04`. It keeps the existing build, packaging and smoke steps. The macOS and Windows runners are unchanged.

| Package or check | Result |
|---|---|
| Published Linux desktop on Ubuntu 24.04 | Loader failed before a window appeared. |
| Published Linux desktop on Ubuntu 26.04 | Window opened. |
| Rebuilt desktop with the original engine | Version and first-frame checks passed, isolating the packaging change from the retry fix. |
| Rebuilt desktop and engine | Both binaries required at most glibc 2.39. Bundled documentation and version checks passed. |
| Rebuilt package on Ubuntu 24.04 and 26.04 | Both runs opened a window and confirmed a connection to the engine. |

The checks used the extracted AppImage entry point with Xvfb and a software renderer. FUSE mounting and the hosted release workflow were outside the local checks. A new release is required to deliver the fix to existing users.

### 4. Correct the Git snapshot test on Ubuntu

On an untouched checkout, `workspace_snapshot_does_not_fetch_missing_objects` failed with Ubuntu 24.04’s Git 2.43.0. This build can suppress lazy fetching through an environment variable even though the command-line flag probe reports no support. With an optional mailmap blob missing, Git could still return the last commit.

The corrected test accepts either the independent flag check or the existing environment-only capability probe. It still asserts that Git fetched nothing for every tested missing object and configuration. The production Git behavior is unchanged. The separate core tests exercise the probe.

## Test results

The table counts the final combined Linux run once per top-level suite. Focused reruns and filtered child processes are excluded. The one ignored test was the existing `InterruptController` documentation example.

| Suite | Passed | Failed | Ignored |
|---|---:|---:|---:|
| `hermes-agent` | 1,564 | 0 | 1 |
| `hermes-core` | 254 | 0 | 0 |
| `hermes-tool-planning` | 38 | 0 | 0 |
| `reformed-desktop` | 217 | 0 | 0 |
| Rust module size policy | 1 | 0 | 0 |
| **Total** | **2,074** | **0** | **1** |

The agent total includes 1,526 library tests, 37 integration tests and one compiled documentation example. Tool planning includes 37 library tests and the new three-case integration test. Desktop tests ran with the release engine available. Formatting and Clippy with warnings treated as errors passed for the scopes in [Reproduction](#reproduction).

A separate local run also passed all three runtime source checks, including the placeholder check. The Rust-only gate found no new allow-list entries. The crate-layer check validated 99 dependencies across 29 crates and 11 layers with zero exceptions. These additional checks are outside the 2,074 total above. The repository-wide Clippy warning gate also passed.

Each of the four patches passed `git apply --check --whitespace=error` against its original source files. All four applied together on a clean checkout. The resulting Rust files matched the tested inputs by SHA-256. The separate Git commits also reproduced the original patch bytes. No generated binaries or private configuration are part of the source changes.

## Task comparison

The harness ran the applications’ real tools against a scripted local OpenAI-compatible endpoint. For each trial it created a fresh file with a random code. The harness required the code in both the tool result and the application’s final output, plus a successful process exit. The script selected the tool calls and supplied the model responses. This measures application behavior under controlled inputs.

| Scenario | Reformed v0.25.0 | Mercury v0.4.0 | Reformed with changes |
|---|---|---|---|
| Ordinary text read | 2 requests | 2 requests | 2 requests |
| Prompt names `read_file` | 4 requests, 2 rewrites | 2 requests | 2 requests |
| Three-turn limit | 4 requests, exit 3 | No cap applied | 2 requests, exit 0 |
| Hidden file `.sample.txt` | 4 requests, 2 rewrites | 2 requests | 2 requests |
| Quoted `sample copy.txt` | 4 requests, 2 rewrites | 2 requests | 2 requests |
| Answer repeats tool name | 2 requests | 2 requests | 2 requests |
| Edit and verify | 4 requests, verified | 4 requests, verified | 4 requests, verified |
| Direct DOCX read | 2 requests · code found | 2 requests · code missing | 2 requests · code found |
| Initial HTTP 503 | 3 requests · recovered | 1 request · stopped | 3 requests · recovered |

**The three-turn limit applied only to Reformed.** Mercury’s row repeated its ordinary named read. In the other Reformed trials, the limit was eight. Request counts include HTTP retries. A model request and a tool invocation are different events.

- **File-read control.** The plain prompt and the answer that echoed the tool name already worked in two requests. In the failing pattern, the same file was read just once. Avoiding the rewrites reduced total request bodies from 201,837 to 100,058 bytes.
- **Verified edit.** Both applications replaced one word while preserving the random code, read the result again and produced the expected file. Reformed used `patch`. Mercury used `write_file` in a temporary session workspace with one explicit approval. The harness independently compared the final contents.
- **Word document.** Reformed recovered the code directly from a minimal DOCX using `read_file`. Mercury exited successfully but its direct read did not return the code. No alternate extraction tool was tried.
- **Service recovery.** The endpoint returned one HTTP 503 with `Retry-After: 1` and then resumed normal replies. Reformed recovered. Mercury stopped after that first response. Other endpoints, retry policies and provider fallback configurations were outside this test.

The DOCX and service-recovery results were existing Reformed strengths. The file-read change fixed the redundant rewrites. The cases share controls, so adding them into a single competitive score would overstate the evidence.

<details>
<summary>All nine scenarios by total HTTP request-body bytes</summary>

| Scenario | Reformed v0.25.0 | Mercury v0.4.0 | Reformed with changes |
|---|---:|---:|---:|
| Ordinary text read | 100,024 | 25,269 | 100,024 |
| Prompt names `read_file` | 201,837 | 25,303 | 100,058 |
| Three-turn limit | 156,494 | 25,303 | 100,058 |
| Hidden file `.sample.txt` | 201,861 | 25,311 | 100,065 |
| Quoted `sample copy.txt` | 201,901 | 25,327 | 100,077 |
| Answer repeats tool name | 100,058 | 25,303 | 100,058 |
| Edit and verify | 201,463 | 52,171 | 201,463 |
| Direct DOCX read | 100,024 | 25,157 | 100,024 |
| Initial HTTP 503 | 149,894 | 12,436 | 149,894 |

Totals include failed and repeated requests. A smaller total for an unsuccessful task may simply mean the program stopped early. These figures measure serialized bytes. Token counts and charges depend on the provider.

</details>

## Optional profiles

Two configuration examples were tested separately using Reformed’s existing `platform_toolsets.cli` setting. Neither was installed as a default. An explicit list replaces the normal CLI tool selection and may omit integrations. Merge only the intended entry into a separate profile’s `config.yaml`.

### Coding

```yaml
platform_toolsets:
  cli: [file, terminal]
```

The seven-tool configuration completed the read, edit and verification sequence. The first read request shrank by **77.3%**. Terminal commands remain available.

### File review

```yaml
platform_toolsets:
  cli: [read_file, search_files]
```

The two-tool configuration completed the read using a first request **89.3% smaller** than the Reformed default. Tool selection limits what the model can request. OS permissions control filesystem access.

| Configuration | Tools offered | First read request | Full read task | Full edit task |
|---|---:|---:|---:|---:|
| Reformed default | 64 | 49,870 | 100,024 | 201,463 |
| Reformed coding | 7 | 11,337 | 22,958 | 47,331 |
| Reformed file review | 2 | 5,349 | 10,982 | — |
| Reformed `focus` control | 47 | 37,466 | 75,216 | — |
| Reformed empty-list control | 0 | 1,573 | 1,573 | — |
| Mercury default | 12 | 12,436 | 25,269 | 52,171 |

All sizes in this table are bytes. The `focus` control used `agent.coding_context: focus` and a Cargo workspace, so its project context differed. The empty-list control intentionally exposed zero tools and returned no code. This separately confirmed the empty CLI configuration at runtime.

## Resource use

This section compares the published packages. The table reports medians for memory and startup. Download sizes are exact. Each test used Linux x86-64 containers, fresh profiles, no account sign-in and no external network access during execution.

| Metric | Reformed v0.25.0 | Mercury v0.4.0 | Interpretation |
|---|---:|---:|---|
| First-launch desktop PSS | 137.39 MiB | 281.90 MiB | 51.3% smaller for Reformed |
| First-launch desktop RSS | 164.83 MiB | 342.79 MiB | Sum over two processes |
| Gateway PSS after 15 s | 24.26 MiB | 45.89 MiB | 47.1% smaller for Reformed |
| Gateway RSS after 15 s | 25.92 MiB | 47.96 MiB | Three readings per app |
| First successful health response | 54.35 ms | 41.02 ms | Mercury responded 13.3 ms sooner |
| Windows x64 desktop download | 20,193,280 B | 85,879,031 B | 76.5% smaller for Reformed |
| Linux x86-64 desktop download | 22,977,016 B | 116,954,477 B | 80.4% smaller for Reformed |

**Desktop memory.** Five launches per app ran in separate Ubuntu 26.04 containers, alternating the launch order. Xvfb and software rendering were used for both. Each window was resized to 1200 × 800, then sampled six seconds later. Each application had two measured processes. Proportional set size (PSS) divides each shared page among the processes that use it. Adding resident set sizes (RSS) can count a shared page more than once. These readings represent the first screen before sign-in.

**Gateway startup.** On Ubuntu 24.04, each application had one warm-up and seven measured starts with fresh data directories. The timer stopped at the first HTTP 200 from the local health endpoint. Reformed first discovered its port over the local gateway socket and queried `/api/health`. Mercury used a fixed local port and `/health`. That extra discovery work affects the comparison. Readiness says nothing about model response time. Only measured starts 1–3 were held for 15 seconds to sample gateway memory.

**Downloads.** The [Reformed assets](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.0) and [Mercury assets](https://github.com/itsflownium/mercury-hermes-rust-rewrite/releases/tag/v0.4.0) differ in format, compression and bundled components. The Windows comparison uses the x64 desktop MSI and setup EXE. The Linux comparison uses the AppImage and the full tar archive. These are download sizes. Installed sizes and memory on Windows were not measured locally.

<details>
<summary>Individual desktop and gateway samples</summary>

| Series | Reformed | Mercury |
|---|---|---|
| Desktop PSS (MiB) | 137.72, 136.94, 137.05, 137.39, 137.77 | 282.16, 284.92, 281.55, 281.90, 281.79 |
| Gateway readiness (ms) | 48.97, 47.55, 45.28, 54.35, 67.21, 63.54, 64.42 | 45.03, 40.17, 39.75, 40.83, 41.02, 51.65, 51.88 |
| Gateway PSS at 15 s (MiB) | 24.60, 23.89, 24.26 | 45.89, 46.89, 45.72 |

A separate run during compilation produced median readiness times of 60.23 ms and 50.76 ms and median gateway PSS of 24.07 MiB and 46.30 MiB for Reformed and Mercury respectively. Host load affects short timing measurements.

</details>

## Desktop and automation

The first-launch screenshots showed two different starting points. Reformed presented a provider picker with Ollama, OpenAI, Anthropic and OpenRouter. Mercury introduced chats, agents, scheduled jobs and a library. The capabilities below come from the tagged documentation and public build jobs. They were not all exercised interactively.

| Area | Reformed | Mercury |
|---|---|---|
| Closing the window | The private engine stops by default. A [shared gateway](https://github.com/yungSNAT/reformed-agent/tree/v0.25.0#keep-a-turn-running-after-closing-the-window) supports continuing a turn after explicit setup. | The [local gateway](https://github.com/itsflownium/mercury-hermes-rust-rewrite/tree/v0.4.0#why-mercury) keeps chats running and supports reconnecting to a terminal. |
| Automation | [One-shot queries](https://github.com/yungSNAT/reformed-agent/tree/v0.25.0#use), per-run turn limits and estimated cost caps, cron, subagents, MCP, ACP and multiple terminal backends. Charges may exceed an estimate. | [Desktop tools](https://github.com/itsflownium/mercury-hermes-rust-rewrite/tree/v0.4.0#whats-in-it) surface chats, scheduled work and terminals together. |
| Memory and skills | [Profile memory](https://github.com/yungSNAT/reformed-agent/tree/v0.25.0#memory-setup), session search and [imports](https://github.com/yungSNAT/reformed-agent/tree/v0.25.0#importing-from-claude-code-or-codex) from other coding assistants. | [Reliquary](https://github.com/itsflownium/mercury-hermes-rust-rewrite/tree/v0.4.0#reliquary-memory-context-retrieval) separates project and personal memory. Users can trace earlier chats and review proposed skill edits. |
| Voice and multiple machines | The tested first-run workflow emphasized connecting a provider. This review did not establish equivalent voice and multi-device behavior. | [Local voice](https://github.com/itsflownium/mercury-hermes-rust-rewrite/blob/v0.4.0/docs/native-voice.md) on Windows and Linux and [multiple gateways](https://github.com/itsflownium/mercury-hermes-rust-rewrite/tree/v0.4.0#team-gateways) are documented. |
| Windows release checks | The [release run](https://github.com/yungSNAT/reformed-agent/actions/runs/49769699635) passed. The [MSI job](https://github.com/yungSNAT/reformed-agent/blob/v0.25.0/.github/workflows/release.yml#L480-L520) installs, checks files and executable versions, then uninstalls. | The [build run](https://github.com/itsflownium/mercury-hermes-rust-rewrite/actions/runs/49729598392) passed. The [workflow](https://github.com/itsflownium/mercury-hermes-rust-rewrite/blob/v0.4.0/.github/workflows/build.yml) includes workspace tests and a packaged desktop launch. |

Reformed’s [upstream parity report](https://github.com/yungSNAT/reformed-agent/blob/v0.25.0/docs/parity/global-parity-proof.md) passes its CI threshold and misses its stricter parity release threshold. Mercury’s [gateway inventory](https://github.com/itsflownium/mercury-hermes-rust-rewrite/blob/v0.4.0/FEATURE_PARITY.md#gateway-contract-inventory) reports 179 matching method names out of 294 unique names in its reference contract. A name match does not establish behavioral equivalence. The two reports measure different things.

## Reproduction

### Release inputs and environment

| Component | Version or revision |
|---|---|
| Reformed base | [`a2d7351c0dd8f0b69c7dbe2afea5917c627a46b3`](https://github.com/yungSNAT/reformed-agent/commit/a2d7351c0dd8f0b69c7dbe2afea5917c627a46b3) |
| Mercury release | [`117671b548a556b3b6b6f5fec01b9a5216546a28`](https://github.com/itsflownium/mercury-hermes-rust-rewrite/commit/117671b548a556b3b6b6f5fec01b9a5216546a28) |
| Rust test and package environment | Ubuntu 24.04.5 LTS, Linux x86-64, Rust 1.99.1, Git 2.43.0 |
| Released desktop comparison | Ubuntu 26.04, glibc 2.43, Xvfb, software rendering |
| CLI and gateway trials | Ubuntu 24.04, glibc 2.39, fresh temporary homes, four-CPU and 2 GiB container limits |

All three Linux artifacts matched the published SHA-256 values. The Windows installer sizes came from release metadata. The local run did not execute Windows or macOS binaries.

<details>
<summary>Verified Linux downloads and SHA-256 values</summary>

- [reformed-desktop-linux-x86_64.AppImage](https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.0/reformed-desktop-linux-x86_64.AppImage)
  - `d5757316a086bebbdda463ceb05ff879e832c41134f73ead6dffeb1903425af1`

- [reformed-agent-linux-x86_64.tar.gz](https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.0/reformed-agent-linux-x86_64.tar.gz)
  - `60d96a3a78533c47e7f06f3f2a43839da5423502315aa9ddba20b1a14c683e24`

- [Mercury-linux-x86_64.tar.gz](https://github.com/itsflownium/mercury-hermes-rust-rewrite/releases/download/v0.4.0/Mercury-linux-x86_64.tar.gz)
  - `8fbf2b179d9bf2cb677d73e584fe425b07060d40012ba954d75f7d479ff4a39e`

</details>

### Rust checks

The baseline alias check ran on the original source. The next five commands ran after adding only the integration test.

```sh
cargo test --locked -p hermes-tool-planning --lib normalize_platform_aliases
cargo test --locked -p hermes-tool-planning --test platform_alias_overrides
cargo fmt --all --check
cargo build --locked -p hermes-tool-planning
cargo test --locked -p hermes-tool-planning
cargo clippy --locked -p hermes-tool-planning --all-targets -- -D warnings
```

For the combined changes, the review used dependencies already fetched for Linux. The `--frozen` flag enforces the lockfile and offline operation. The desktop tests had a release-mode engine available as `target/debug/reformed` in the disposable build directory.

```sh
cargo fmt --all --check
cargo test --frozen -p hermes-agent --lib read_file_focus -- --test-threads=2
cargo test --frozen -p hermes-agent --lib coding_context::tests::workspace_snapshot_does_not_fetch_missing_objects -- --exact --test-threads=1
cargo test --frozen -p hermes-core --lib git:: -- --test-threads=2
cargo test --frozen -p hermes-source-parity-tests --test rust_module_size_policy
cargo clippy --frozen -p hermes-agent -p hermes-tool-planning --all-targets -- -D warnings
cargo test --frozen -p hermes-agent -p hermes-tool-planning -p hermes-core --no-fail-fast -- --test-threads=3
cargo build --frozen --release -p reformed-desktop --bin reformed-desktop
cargo build --frozen --release -p hermes-cli --bin reformed
REFORMED_TEST_REQUIRE_ENGINE=1 cargo test --frozen -p reformed-desktop --no-fail-fast -- --test-threads=3
```

The extra source and project checks used these commands from the repository root.

```sh
bash scripts/check-runtime-placeholders.sh
cargo test --frozen -p hermes-source-parity-tests --test runtime_source_guards
cargo build --frozen -p hermes-parity-tools
./target/debug/hermes-parity-tools check-rust-only
./target/debug/hermes-parity-tools check-crate-layers
bash scripts/clippy-warning-gate.sh --check
```

The local AppImage followed the [release packaging recipe](https://github.com/yungSNAT/reformed-agent/blob/v0.25.0/.github/workflows/release.yml) with its pinned build tool and runtime. The package checks inspected both binaries using `readelf -V`, verified the bundled notices, ran each executable with `--version` and ran `AppRun --exit-after-first-frame` under Xvfb. Separate launches then checked the window dimensions and engine readiness on both Ubuntu versions.

### Application trials

1. Start a fresh disposable home and working directory for each case. Generate a random code and store it in the test file. For the DOCX case, put the code in a single paragraph in `word/document.xml` inside a minimal Word package.
2. Route each CLI to an OpenAI-compatible server on the container’s loopback interface. Have the server request `read_file` for the fixture. Only return the verification code if it appears in the tool result. For the named-read case, include the exact filename in the final sentence and omit the tool name.
3. Run Reformed through `-z` with an eight-turn limit, then repeat the named read with `--max-turns 3`. Run Mercury through `gateway chat` using its own fresh session workspace. Use the same file contents and response policy in both applications.
4. For the edit, replace `Verification` with `Updated`, preserve the code and require a second read. For the recovery test, send a single 503 before the normal response sequence. Record HTTP body sizes, tools offered, calls, rewrites, process exit and independently verified output.
5. Repeat the plain read with the two profiles, a Cargo workspace in focus mode and an empty CLI list. Repeat the edit with the coding profile. Record the same nine standard cases against the rebuilt Reformed CLI.

The separate review kit contains four independently applicable patches, both YAML examples, the Python/Docker replay harness, machine-readable results, patch hashes, build notes and a standalone HTML comparison with captured first-launch screens. The harness stays outside the product repository. The steps above describe the fixtures for readers who only have the source checkout. These commands run **from the extracted kit** with Python 3.11+ and Docker for Linux x86-64.

```sh
python benchmarks/replay.py cases
python benchmarks/replay.py desktop --runs 5
python benchmarks/replay.py gateway
python benchmarks/replay.py cases --candidate /path/to/target/release/reformed
```

The runner verifies the three release downloads. It can also use a previously downloaded asset directory and prepared image. After extracting the archive, a repeat run reproduced all 23 release and configuration records and all nine candidate records exactly. The timing and memory series are separate experiments and will vary across hosts.

### Review boundaries

At 12:16 UTC on 16 December, a check of all 92 open upstream PRs, including 82 drafts, found no changed file under `crates/hermes-tool-planning/`. Three proposals touched `agent_loop.rs` and two touched `coding_context.rs`. The helper, test files and packaging workflow had no matching paths in that snapshot. Overlap by path alone does not imply a merge conflict.

The local results cover the selected suites and fixtures. Full repository CI, hosted coverage and mutation checks, release signing, publication, live-provider quality and real billing remain separate. No live model account or user workspace was used in these trials.

## Next steps

The following are recommendations for future work. The linked proposals were open at the time of review.

| Priority | Improvement | Acceptance check |
|---|---|---|
| 1 | Validate the read fix and desktop package independently. | The named read finishes within two requests and exits successfully under the three-turn cap. The packaged desktop connects on both Ubuntu versions. |
| 2 | Make [background operation](https://github.com/yungSNAT/reformed-agent/pull/1150), [saved chats](https://github.com/yungSNAT/reformed-agent/pull/1141), [stop controls](https://github.com/yungSNAT/reformed-agent/pull/1142) and [tool activity](https://github.com/yungSNAT/reformed-agent/pull/1144) easy to find. | Close mid-edit, reconnect to the same turn and confirm the write happened once. Show which work will continue before closing. |
| 3 | Offer full, coding and review choices alongside [model selection](https://github.com/yungSNAT/reformed-agent/pull/1194). | Show enabled tools, preserve the general default and keep the coding fixture’s first request below 12,500 bytes while completing its verified edit. |
| 4 | Extend [cross-platform tests](https://github.com/yungSNAT/reformed-agent/pull/1164) and [update checks](https://github.com/yungSNAT/reformed-agent/pull/1170). | Open the installed Windows desktop, verify engine readiness, stop a task and reconnect. Measure both apps on the same Windows machine. |
| 5 | Evaluate [project memory](https://github.com/yungSNAT/reformed-agent/pull/996), live model quality, voice and multi-device use. | Test conflicting facts in two projects and check the cited source. With equal model settings and permissions, measure accuracy, completed tasks, elapsed time and billed cost across repeated runs. |
