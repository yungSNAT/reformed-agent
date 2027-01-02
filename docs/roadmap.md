# Roadmap

**Fix what already ships, stop losing work, spend less context, give every host one path and then prove the
result on independent tasks.** The [comparison](competitive/README.md) shows why, and the
[target architecture](architecture/target-architecture.md) explains the design. Checked on
22 December 2026 against `main` at `a63d51b6`.

This is a plan and not a promise of dates. Milestones are complete when their acceptance checks pass
in a stable release.

## Working rules

- **Prioritise reliability and recovery.** New tools, platforms, dashboards and commands may
  proceed when they meet their acceptance criteria and preserve existing functionality.
- **Finish before starting.** About 120 pull requests were open on 22 December. Land, rework or close
  the ones named below before opening another for the same item.
- **One item for each pull request**, with the regression test named here and full coverage of changed lines.
- **Verify replacements.** Keep existing behaviour until its replacement passes the relevant
  checks or the maintainer explicitly approves removal.
- **Report security problems privately** through the [security policy](../SECURITY.md). This page lists hardening goals only.

## Ranking

Items are in order of priority. Advantage and impact run from 1 to 5: advantage is the lead the finished
item could give over other agents, and impact is the effect on users. Effort is small (S), medium (M) or large (L).

| Rank | Item | Advantage | Impact | Effort | Risk |
| ---: | --- | ---: | ---: | --- | --- |
| 1 | [1.1 Send one system prompt](#milestone-1-every-turn-behaves) | 2 | 5 | S | Low |
| 2 | [1.2 Accept finished answers](#milestone-1-every-turn-behaves) | 3 | 5 | S to M | Low |
| 3 | [1.3 Work on first run](#milestone-1-every-turn-behaves) | 3 | 5 | M | Low |
| 4 | [1.4 Keep schedules running](#milestone-1-every-turn-behaves) | 3 | 5 | S to M | Low |
| 5 | [1.5 Make stop and delegation real](#milestone-1-every-turn-behaves) | 2 | 5 | M | Medium |
| 6 | [1.6 One launcher for every program](#milestone-1-every-turn-behaves) | 2 | 5 | M | Medium |
| 7 | [1.7 Trust `main`](#milestone-1-every-turn-behaves) | 2 | 4 | S | Low |
| 8 | [2.1 Save each step](#milestone-2-no-lost-work) | 4 | 5 | M | Medium |
| 9 | [2.2 Resume from saved steps](#milestone-2-no-lost-work) | 4 | 5 | M | High |
| 10 | [2.6 Publish the kill tests](#milestone-2-no-lost-work) | 4 | 4 | M | Low |
| 11 | [3.1 Shorten the default tool list](#milestone-3-less-context-better-used) | 3 | 4 | S to M | Medium |
| 12 | [3.2 Keep requests append-only](#milestone-3-less-context-better-used) | 3 | 4 | M | Medium |
| 13 | [3.3 Fit the context to the model](#milestone-3-less-context-better-used) | 4 | 5 | L | Medium |
| 14 | [2.4 Retry properly when streaming](#milestone-2-no-lost-work) | 2 | 4 | M | Low |
| 15 | [5.1 Build the task benchmark](#milestone-5-independent-proof) | 5 | 4 | M | Medium |
| 16 | [3.5 Learn on every surface](#milestone-3-less-context-better-used) | 4 | 4 | M | Low |
| 17 | [2.5 Deliver job results reliably](#milestone-2-no-lost-work) | 2 | 4 | M | Low |
| 18 | [4.1 One assembly function](#milestone-4-one-path-for-every-host) | 2 | 5 | M | Medium |
| 19 | [4.3 Approve and edit from the desktop](#milestone-4-one-path-for-every-host) | 3 | 4 | M to L | High |
| 20 | [2.3 Never repeat finished tools](#milestone-2-no-lost-work) | 2 | 3 | S | Low |
| 21 | [3.6 Load subfolder instructions](#milestone-3-less-context-better-used) | 1 | 4 | S | Low |
| 22 | [4.4 Ship one desktop](#milestone-4-one-path-for-every-host) | 2 | 4 | M | Medium |
| 23 | [3.4 Point out repeated calls](#milestone-3-less-context-better-used) | 1 | 3 | S | Low |
| 24 | [4.2 One dispatch point](#milestone-4-one-path-for-every-host) | 2 | 3 | S to M | Medium |
| 25 | [5.2 Run the full comparison](#milestone-5-independent-proof) | 5 | 4 | M | Medium |
| 26 | [5.3 Run for 24 hours](#milestone-5-independent-proof) | 3 | 3 | M | Low |
| 27 | [4.5 Remove or connect unused parts](#milestone-4-one-path-for-every-host) | 1 | 2 | S to M | Low |
| 28 | [4.6 Services on Linux and Windows](#milestone-4-one-path-for-every-host) | 2 | 3 | L | Medium |
| 29 | [5.4 Opt-in Linux sandbox](#milestone-5-independent-proof) | 3 | 3 | L | High |
| 30 | [5.5 Export traces from release builds](#milestone-5-independent-proof) | 2 | 2 | S to M | Low |

The desktop ranks below the command line because of demand: 37 of the 484 archives and packages
downloaded from v0.25.2 by 22 December were for the desktop. That count leaves out the install scripts, Homebrew
formula and MCP bundle, and it can include automated downloads.

## Milestone 1: every turn behaves

Small repairs to what users meet first. The items do not depend on each other.

| Item | Change | Parts affected | Accepted when | Regression test |
| --- | --- | --- | --- | --- |
| 1.1 | Stop returning and saving system messages that the runtime added. Delete the runtime prompt reformulation block. Name Reformed Agent in the default identity and list the old text as a legacy template. | `hermes-agent` (`run_core/setup.rs`, `methods_session.rs`), `hermes-app-runtime`, `hermes-cli` | A 10-turn interactive session sends 1 system prompt in every request | `interactive_session_sends_one_system_prompt` |
| 1.2 | Delete the phrase checks and their hints. Keep the checks for unparsed tool calls and for a promise with no action. | `hermes-agent` (`run_core/finalize.rs`, `finalizer_helpers/`, `claim_output_guard.rs`) | A one-file edit takes 2 requests, and a small model still finishes a 5-step task | `plain_final_answer_is_accepted_once` |
| 1.3 | Start in the default home when no other home exists, for every session command. Offer setup from the installers. On Windows, look for the `sh` that Git installs. Fetch model lists or test that no listed model is retired. Exit with an error where `gateway install` cannot install. | `hermes-cli` (`entrypoint.rs`, `profiles.rs`, `gateway_service.rs`, `model_switch`), `hermes-environments`, `scripts/install.*`, `packaging/mcpb` | A clean Linux, macOS and Windows machine gets a first reply in at most 2 commands, and the MCP bundle completes `initialize` in an empty home | Extend `first_run_server.rs`, which is Linux only, to every session command; add a first-run test for macOS and Windows, and `initialize` to the release smoke test |
| 1.4 | After a failure, keep a recurring job active, record the error and set the next run. Let `cron resume` accept a failed job. Give the API scheduler the configured model, and return an error where there is none. Add an inactivity limit. Pass a job's folder with its run. | `hermes-cron`, `hermes-gateway` (`api_server`), `hermes-cli` (`gateway_command.rs`) | A job that fails once runs at its next time; a gateway restart during a run does not end the schedule; a job started through the API calls the model | `recurring_job_continues_after_failure`, `restart_during_run_keeps_schedule`, `api_run_calls_configured_model` |
| 1.5 | Connect stop to the running agent in the interactive command line and API. Let chat platforms read a stop whilst a turn runs. Say 'stopping' until the tool has ended. Run a real child for `delegate_task` in every host that offers it, or stop offering it there. | `hermes-cli`, `hermes-gateway`, `hermes-app-runtime` (`tool_wiring.rs`), `hermes-tools` | A 60-second command ends within 2 seconds of a stop in every host, and each host's `delegate_task` returns a child's answer | `stop_ends_running_command` and `offered_delegate_task_runs_child`, one case for each host |
| 1.6 | Start every program through [one launcher](architecture/target-architecture.md#4-one-dispatch-point-for-tools). | `hermes-tools`, `hermes-environments`, `hermes-cron` | Every tool that starts a program uses the launcher | `every_program_tool_uses_launcher` |
| 1.7 | Let each `main` build finish. Make the prerelease job choose the newest commit that passed every required check, and warn when it publishes nothing. | `.github/workflows/{ci,ci-ready,codeql,prerelease}.yml` | 9 of 10 consecutive `main` commits that start a build finish it | Workflow contract test |

Two small repairs belong here because later items need them:

- the compaction extract cuts text at the first full stop, so `src/main.rs` becomes `src/main.`;
- `context` counts message text only, so tool arguments and schemas are missing from its size.

Existing work: [#1326](https://github.com/yungSNAT/reformed-agent/pull/1326) fixes part of 1.2 and is not
needed if the checks are deleted. [#1155](https://github.com/yungSNAT/reformed-agent/pull/1155) lists,
steers and stops children and should follow 1.5.

## Milestone 2: no lost work

**Depends on:** 1.1 for 2.1, because repeated system messages would be saved too. The kill tests from 2.6
accept 2.1, so build their first points beside it.

| Item | Change | Parts affected | Accepted when | Regression test |
| --- | --- | --- | --- | --- |
| 2.1 | Automatic rollback is off by default. Save the prompt, then the tool call row before dispatch, then each result as it finishes. Save compacted turns when compaction happens. | `hermes-agent` (`run_core/`, `session_persistence/`), every host | Every commit survives a kill. A write without a committed result has an unknown outcome. Saving a step takes under 5 ms at the 95th percentile | Kill tests, points 1 to 6 |
| 2.2 | Resume the command line from `sessions.db`. Reload chats after a gateway restart. Give each unanswered call an 'outcome unknown' result on load. Add `--resume` for one-shot runs. Say in the restart notice that some actions may have finished. | `hermes-cli` (`interactive_resume.rs`), `hermes-gateway`, `hermes-agent` | A killed session resumes on each host, the provider accepts its history and the model is told which calls are uncertain | `resume_marks_unanswered_call_unknown` |
| 2.3 | Do not run a whole turn again after an error once a tool has run. This affects quorum turns, `/retry`, skill commands and sign-in failures in one-shot runs. Ordinary turns already stop correctly. | `hermes-cli` (`app_impl_interaction.rs`, `entrypoint.rs`) | The side effect happens once on every path | `failed_turn_does_not_repeat_tools` |
| 2.4 | Give streaming requests the same error classes, delays and fallback as other requests. Follow `Retry-After` up to a limit, and let a stop end the wait. Add the longer outage wait afterwards. | `hermes-agent` (`methods_prompt_llm.rs`, `provider/`) | 2 `429` replies with `Retry-After: 2` and then success finish the turn, streaming or not | `streaming_retry_matches_blocking_retry` |
| 2.5 | Save each job result as a pending reply before sending it. Replace the 64-event channel. Sync job files to disk. | `hermes-cron`, `hermes-gateway` (`reply_recovery.rs`), `hermes-cli` (`gateway_command.rs`, `cron_webhook.rs`) | A result survives a gateway restart and is sent once the platform returns; kill test point 7 passes | `cron_result_survives_restart` |
| 2.6 | Add the scripted model and the [kill tests](competitive/README.md#kill-tests) to `hermes-eval` for every host, starting with points 2 to 4 on the command line and gateway. Point 7 comes with 2.5. | `hermes-eval`, CI | 100 trials at each of points 1 to 6 lose 0 committed results, repeat 0 side effects and flag every uncertain write | The suite itself, short in CI and full before a release |

Existing work: [#1578](https://github.com/yungSNAT/reformed-agent/pull/1578) saves messages incrementally
and is the base for 2.1. [#1243](https://github.com/yungSNAT/reformed-agent/pull/1243) drops unanswered
calls on resume, which conflicts with 2.2; settle that first.
[#1566](https://github.com/yungSNAT/reformed-agent/pull/1566) changes the records that 2.5 reuses and
should land before it.

## Milestone 3: less context, better used

**Depends on:** 1.1 and 1.2. Do 3.2 before raising the budget in 3.3, or each step will cost more.

| Item | Change | Parts affected | Accepted when | Regression test |
| --- | --- | --- | --- | --- |
| 3.1 | Use a [16-tool default](architecture/target-architecture.md#6-a-short-default-tool-list) on the command line, built from the existing `coding` toolset. Leave the shared bundle for chat platforms alone. Mention the change in the release notes. | `hermes-tools` (`toolset.rs`), `hermes-tool-planning` | With a text-only model, the first request has at most 16 tools and under 4,500 tokens | `default_request_stays_within_budget` |
| 3.2 | Put diagnostics and hints in tool results. Keep signed thinking blocks when streaming from Anthropic. Record cached tokens for each request. | `hermes-agent` (`provider/anthropic.rs`, `run_core/tool_step.rs`, `lsp_context.rs`) | Each request in a turn begins with the whole of the previous one, on every provider route; 90% of input is cached in a 20-step turn on a real provider | Extend `prompt_cache_prefix.rs` with diagnostics on |
| 3.3 | Size the context from the model's window and honour the documented `compression:` settings. Compact and retry when a provider reports an overflow. Then write the summary with a model, keeping user messages, paths and names exact. | `hermes-agent` (`context.rs`), `hermes-intelligence` (`model_metadata.rs`) | 14 results of 51,000 characters stay visible in a window of 1,000,000 tokens; a 32,000-token model completes a 20-step task; 90% of 50 planted facts survive a compaction | `budget_follows_model_window`, plus a recall test |
| 3.4 | Add a note to the result of the third identical call with an unchanged result. Do not block it, since waiting on a process repeats calls. | `hermes-agent`, `hermes-tools` | The note appears on the third call for any tool | `third_identical_call_adds_note` |
| 3.5 | Count turns from stored history, so memory review runs on chat platforms. Turn review on for the desktop, where it is off. Let search return raw excerpts and open a past session. Record skill use and archive skills the agent made but no longer uses. | `hermes-agent`, `hermes-cli` (`gateway_access.rs`), `hermes-desktop-gateway`, `hermes-tools` (`session_search.rs`) | 10 messages on a chat platform start exactly 1 review; search makes no model call | `gateway_turns_trigger_one_memory_review` |
| 3.6 | Load `AGENTS.md` from a subfolder when the agent first works there. | `hermes-agent` | The rule in a subfolder reaches the model once | Tests in [#1214](https://github.com/yungSNAT/reformed-agent/pull/1214) |

Existing work: [#1174](https://github.com/yungSNAT/reformed-agent/pull/1174) adds optional lossless
compaction, [#1508](https://github.com/yungSNAT/reformed-agent/pull/1508) limits parallel results and
[#1385](https://github.com/yungSNAT/reformed-agent/pull/1385) covers repeated file reads but blocks the
fourth, so settle that against 3.4 first. [#1214](https://github.com/yungSNAT/reformed-agent/pull/1214) adds
subfolder rules as a system message; put them in the tool result, or 3.2 fails.
[#1507](https://github.com/yungSNAT/reformed-agent/pull/1507) selects MCP tools on demand.

## Milestone 4: one path for every host

**Depends on:** 1.5 and 1.6 for 4.2 and 4.3. The desktop items can run beside milestones 2 and 3.

| Item | Change | Parts affected | Accepted when | Regression test |
| --- | --- | --- | --- | --- |
| 4.1 | Build every production agent in one function. | `hermes-app-runtime`, all hosts, `hermes-cron` | A source test finds 1 constructor call across the front ends; cron follows the configured turn limit, spending cap and retries | Extend `runtime_source_guards.rs` |
| 4.2 | Route every tool call through `ToolRegistry`. Delete the second dispatcher, its receipt journal and the unused plugin hook runner. | `hermes-tools`, `hermes-agent`, `hermes-mcp` | One code path runs tools, and a rule added there affects every host | `all_tool_calls_pass_registry` |
| 4.3 | Serve `approval.pending` and `approval.respond`, with 'once' and 'deny' only, and continue the turn after an answer. Then offer `patch` and `write_file`. | `hermes-desktop-gateway`, `hermes-tools` (`gateway_approval.rs`) | A desktop client approves one command, sees it run once and cannot reuse the approval for another | `approval_answer_runs_command_once` |
| 4.4 | Let a new user finish setup in the Tauri app, including the default model. The app already replaces the egui app, checks and saves a provider key and asks before keeping a gateway running after the window closes. | `desktop/`, `hermes-desktop-gateway`, `release.yml` | A new user saves a key and gets a reply without a terminal; each package opens a window in its smoke test | Package smoke tests on 3 systems |
| 4.5 | Decide for each unused part whether to connect or delete it: `hermes-http`, credential pools, the agent cache and `future_kernel.rs`. | Named crates | No config key is accepted and ignored | A check that new modules have a production caller |
| 4.6 | Document a systemd user unit first. Then add service installers for Linux and Windows. | `hermes-cli` (`gateway_service.rs`), docs | The gateway returns after a reboot on each system | Reboot test in a virtual machine |

Existing work: [#1452](https://github.com/yungSNAT/reformed-agent/pull/1452) replaces the egui app,
[#1495](https://github.com/yungSNAT/reformed-agent/pull/1495) asks for consent to keep a gateway running
and [#1617](https://github.com/yungSNAT/reformed-agent/pull/1617) adds the provider key form.

## Milestone 5: independent proof

**Depends on:** 1.2, 3.1 and 3.2 before any paid comparison; otherwise it would measure known faults.
Build 5.1 early, since its harness helps every other item.

| Item | Change | Accepted when |
| --- | --- | --- |
| 5.1 | Write a Harbor adapter for Reformed Agent. Replace the phrase-graded suite in `hermes-eval` with 10 repository tasks that are graded by running tests. | 20 fixed Terminal-Bench 4.1 CPU tasks run 5 times each for Reformed Agent, Hermes Agent and a minimal control agent, with no harness errors. This checks the harness and supports no claim. |
| 5.2 | Run all 63 Terminal-Bench 4.1 CPU tasks 5 times for each agent under the [comparison rules](competitive/README.md#rules-for-comparisons). | The [first leadership test](competitive/README.md#what-leading-means) passes or fails on published data. |
| 5.3 | Run the gateway for 24 hours with steady messages and jobs. | Memory, file handles and database size level off, and no job is missed. |
| 5.4 | Offer an [opt-in Linux sandbox](architecture/target-architecture.md#9-a-sandbox-is-opt-in) for local commands. | `cargo`, `npm` and `pip` builds work under the profile, and a write outside the allowed folders fails. |
| 5.5 | Fix trace filtering and flush on exit, then measure the size cost of including OTLP export in releases. | A release build sends one complete trace to a collector with secrets masked. |

## Upstream parity

Reformed Agent follows what Hermes Agent does for users, not how its files are arranged.

1. **Keep one pinned revision** for the existing gates, as [decision 0001](decisions/0001-pinned-upstream-parity-reference.md) requires.
2. **Compare contracts.** Hermes Agent publishes its gateway contract as an OpenRPC file. Store that file with its tag, and give each method one state: served, planned or declined. A test fails if a method has no state. Next, check requests and replies against the schema for each served method.
3. **Review every commit in the daily queue.** Process the queue before release as the [compatibility policy](parity/compatibility-policy.md) requires. At each stable tag, also compare the contract and check for missed fixes to security, data loss and the agent loop. Each port needs a test that fails first.
4. **Decline whole areas once.** Record billing, cloud accounts, the web app and similar areas in [`intentional-divergence.json`](parity/intentional-divergence.json), with the reason.
5. **Test real migrations.** Run `reformed migrate` against homes created by each supported Hermes Agent release.
6. **Say what is counted.** At `92c6c5dd` the [coverage audit](parity/test-coverage-audit.md) covered 47 of 502 tracked rows. The manifest listed 492 upstream files. The ratio measures recorded evidence. Report both 'needs review' and 'pending' in the daily audit. On 21 December the counts were 5,883 and 2,766 commits respectively.
7. **Lead on purpose.** A feature that Hermes Agent lacks needs a user problem and a benchmark before it is built.

The release rule for parity stays as it is until the maintainer changes it. The [sync guide](upstream-sync.md)
covers the commands.

## Decisions for the maintainer

| Decision | Recommendation |
| --- | --- |
| When can the next release from `main` ship? | Keep the full parity gate. A patch from a stable tag needs a separate release decision. |
| Do parity rows under an approved divergence count as settled? | Yes. That settles the inherited terminal interface files without writing tests for code that does not ship. |
| May the inherited `ui-tui/` tree be deleted? | After its 2 live gateway tests move to another client. |
| Pay for the task benchmark? | Approve the 20-task check first and the full run once 1.2, 3.1 and 3.2 are released. |
| Buy Apple and Microsoft signing certificates? | Yes, before promoting the desktop app. |
| Keep the dashboard sign-in in `hermes-http`? | Remove the crate unless someone uses it. No release includes it. |

## Keeping this page current

- Review it at each Reformed Agent release and each stable Hermes Agent tag.
- When an item lands, link its pull request and test here. Remove it once a stable release contains it, and move its row in the [comparison](competitive/README.md).
- Change a rank only with new evidence, such as a user report, a benchmark or a failed test. State it in the pull request.
- If an item has not moved in 2 stable releases, close it or make it smaller.

One item at a time is still progress: Andy Dufresne got a library by writing a letter a week.
