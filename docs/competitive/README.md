# Competitive position

**Reformed Agent leads on installed size, command start-up and verifiable releases. It trails Hermes
Agent on finishing long or interrupted work, on context handling and on the desktop.** Those gaps are in
the agent's design, and Rust does not close them. No task benchmark yet shows Reformed Agent
completing more work than another agent, or the same work for less.

The [roadmap](../roadmap.md) ranks the work, and the [target architecture](../architecture/target-architecture.md)
explains the design. This page holds the evidence, the comparison and the test for calling
Reformed Agent the leading implementation.

Checked on 22 December 2026 against:

- Reformed Agent [v0.25.2](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.2) (17 December) and `main` at `a63d51b6`, 348 commits later;
- Hermes Agent [v1.0.8](https://github.com/NousResearch/hermes-agent/releases/tag/v1.0.8) (`a6a70598`);
- 5 other open source agents and ports, read at fixed revisions. They are 'other tools' below, and the
  column says whether at least one of them has the feature.

## Comparison

**State** describes Reformed Agent. *Released* means v0.25.2 has it, and *tested* means that a test in this
repository covers it. *In use* means the project works this way now. *Partial* and *missing* are gaps in v0.25.2 and on `main`. Nobody outside the project has yet
verified any row.

**How** shows the evidence for the Reformed Agent column. *Run* means a build of `main` was run against
a scripted local model. *Read* means the code was traced but not run. *Published* links a full
benchmark. The other columns were read from source unless a link says otherwise.

### Ahead

| Area | State | Reformed Agent | Hermes Agent v1.0.8 | Other tools | How |
| --- | --- | --- | --- | --- | --- |
| Installed size and command start-up | Released | One 41.8 MB program; the Linux download is 18.4 MB | 158.1 MB for its Python environment alone. `--version` and `--help` are slower. Measured on 18 December at v1.0.6 plus 361 commits | Larger and slower where measured | [Published](../installed-footprint-benchmark.md) |
| Verifiable releases | Released | Cosign signatures, build provenance, SBOMs and checksums on every release | No Cosign or provenance step found in its workflows | One publishes provenance for its npm, container and Android releases; another signs container images | Read: [`release.yml`](../../.github/workflows/release.yml) |

### Level or mixed

| Area | State | Reformed Agent | Hermes Agent v1.0.8 | Other tools | How |
| --- | --- | --- | --- | --- | --- |
| Idle memory | Released | Gateway used 24.0 MiB in v0.22.0 | Not measured | Higher in the one port measured | [Published](../installed-footprint-benchmark.md) |
| Build targets | Released | 12 command line archives, `.deb`, `.rpm`, MSI, DMG and AppImage | Installers from its website | One port also builds 12 command line archives; another tool ships MSI, DMG, `.deb` and AppImage | Read |
| Test gates | In use | Changed lines need 100% coverage and pass mutation tests; weekly fuzzing | No mutation or fuzz workflow found | 2 run mutation tests on labelled pull requests; in the closest port a missed mutant fails the build | Read: [`mutants.yml`](../../.github/workflows/mutants.yml), [`fuzz.yml`](../../.github/workflows/fuzz.yml) |
| Crate layers | In use | CI rejects a dependency that breaks the order of 11 listed layers | Not applicable | The closest port also checks crate direction in CI | Read: [`crate-layers`](../../.github/crate-layers) |
| Chat platforms | Partial | 21 built in: 7 receive and send, 14 only send for now | 21 bundled; more as catalogue plugins | 5 or 6 in the ports read; more than 20 in another tool | Read |
| Where commands run | Released | Local, Docker, SSH and Singularity | Local, Docker, SSH, Modal, Daytona and Vercel; Singularity as a plugin | Fewer in the ports read | Read |
| Unattended turns | Released, tested | Refuse to push, merge or release | Refuse to merge, release or push to the default branch; other branches are allowed | Not checked | Read |
| Desktop prompts | Partial | With the admissions store, prompts are saved before acceptance. A gateway that cannot claim or recover the store accepts prompts in memory only. A restart can lose them. | Restart marker and automatic continuation | Yes | Read |
| Large tool results | Released, tested | Originals archived before they are shortened | Old results pruned; search recovers them | Yes | Read |
| Duplicate cron runs | Released, tested | File locks and a saved claim before each run | Same, plus a run ledger | Yes | Read |
| Moving from Hermes Agent | Released, tested | [`reformed migrate`](../../README.md) previews and then copies config, sessions, memory, skills and cron. Saved sign-ins are not moved | Not applicable | Yes | Read |

### Behind

| Area | State | Reformed Agent | Hermes Agent v1.0.8 | Other tools | How | Work |
| --- | --- | --- | --- | --- | --- | --- |
| Killed during a turn | Missing | One-shot runs, `chat -q` and the API server keep nothing from that turn | Keeps the prompt, tool calls and finished results | Yes | Run | [2.1](../roadmap.md#milestone-2-no-lost-work) |
| Context size | Partial | Same 200,000-character budget for every model, reduced to a short extract | Sized from the model, with a summary written by a model | Yes | Run | [3.3](../roadmap.md#milestone-3-less-context-better-used) |
| Finished answers | Partial | Phrase checks can reject a correct answer and ask again | Narrow checks for unfinished replies, at most 2 repeats; evidence check off by default | Not traced | Run | [1.2](../roadmap.md#milestone-1-every-turn-behaves) |
| Interactive prompts | Partial | Each turn sends the earlier copies of the system prompt again | One system prompt | Yes | Run | [1.1](../roadmap.md#milestone-1-every-turn-behaves) |
| Default tools | Partial | 64, including operator, Spotify and smart home tools | Core list, with less-used tools loaded on request | Yes | Run | [3.1](../roadmap.md#milestone-3-less-context-better-used) |
| Repeated identical reads | Missing | Returned in full each time | Shortened, then refused | Yes | Run | [3.4](../roadmap.md#milestone-3-less-context-better-used) |
| First run in an empty home | Partial | Most commands exit with code 2 until `reformed setup` runs | Offers setup, or starts a chat if a provider key is set | Yes | Run | [1.3](../roadmap.md#milestone-1-every-turn-behaves) |
| Recurring jobs | Partial | Recurring jobs keep running after a failed run; an interrupted run still stops for manual review | Schedule continues | Yes | Run | [1.4](../roadmap.md#milestone-1-every-turn-behaves) |
| Jobs run through the API | Partial | Record stub text without calling the model | Not traced | Not traced | Run | [1.4](../roadmap.md#milestone-1-every-turn-behaves) |
| Subagents | Partial | Work only in the interactive command line; other hosts return `pending` | Work, and can be resumed after a restart | Yes | Run | [1.5](../roadmap.md#milestone-1-every-turn-behaves) |
| Stopping a running tool | Partial | Only the desktop terminal tool stops at once | Tools check for a stop | Yes | Read | [1.5](../roadmap.md#milestone-1-every-turn-behaves) |
| Provider outages | Partial | 3 delayed retries, fewer when streaming | Honours `Retry-After` and can wait out an outage | Yes, for `Retry-After` | Read | [2.4](../roadmap.md#milestone-2-no-lost-work) |
| Learning from past work | Partial | Memory review runs in long interactive sessions only | On interactive and chat surfaces but not cron or subagents, with a skill curator | Yes | Read | [3.5](../roadmap.md#milestone-3-less-context-better-used) |
| Desktop approvals and editing | Missing | 6 tools, no file editing and no way to approve a command | Full agent | Yes | Read | [4.3](../roadmap.md#milestone-4-one-path-for-every-host) |
| Closing the desktop window | Partial | Ends the turn unless the user started a shared gateway | Work continues | Yes | Read | [4.4](../roadmap.md#milestone-4-one-path-for-every-host) |
| Always-on service | Partial | macOS only | macOS, Linux and Windows | Yes | Run on Linux | [4.6](../roadmap.md#milestone-4-one-path-for-every-host) |
| Gateway methods | Partial | 42 of the 272 names in the v1.0.8 contract; 38 in v0.25.2 | 272 | Yes | Read | [Parity](../roadmap.md#upstream-parity) |
| Task benchmarks | Missing | None | Its makers publish [model results on 4 suites](https://benchlm.ai/benchmarks/hermesindex) run inside it | Not found in the closest port | Read | [5.1](../roadmap.md#milestone-5-independent-proof) |
| Desktop package signing | Missing | No Apple or Microsoft signature | Signed | Signing steps in more than one | Read | [Decision](../roadmap.md#decisions-for-the-maintainer) |
| Python plugins | Missing | Listed, not run | Run | One, in a separate process | Read | Declined for now |
| Kernel sandbox for local commands | Missing | None; use Docker | Not checked | Yes | Read | [5.4](../roadmap.md#milestone-5-independent-proof) |

Not tested: a kill during a desktop or terminal UI turn, a real provider's cache hits, a run of 24 hours
or more, and any of this on macOS or Windows.

## What 'leading' means

Reformed Agent is the leading implementation when one stable release meets all 8 tests. A result
on `main` does not count.

| Test | Pass mark | 22 December 2026 |
| --- | --- | --- |
| Cost per solved task | At least 20% below Hermes Agent on all 63 Terminal-Bench 4.1 CPU tasks, with the 95% interval wholly below equal cost, and a success rate no more than 10 points lower at the interval's lower end | Not measured |
| Lost or repeated work | 0 lost committed results, 0 repeated side effects and 0 unconfirmed writes reported as complete in the [kill tests](#kill-tests) | Not met |
| First reply | At most 2 commands from a clean Linux, macOS or Windows machine | Not met |
| Request size | Default first request under 4,500 tokens, and at least 90% of input tokens cached after the first request of a 20-step turn | Not met (about 11,050 tokens) |
| Footprint | Smallest installed size, fastest `--version` and lowest idle memory of the tools in the [footprint benchmark](../installed-footprint-benchmark.md) | Partly met; idle memory is measured against one port only |
| Honest surfaces | A test proves that every tool offered in a host works there | Not met |
| Security fixes | No high severity finding open in a stable release for more than 7 days | Not yet tracked |
| Independent check | Someone outside the project repeats the task and kill results from the published files | Not started |

The task test leads with cost because 5 trials of each task cannot show a difference of a few points in
success rate. At a success rate near 60%, 315 independent trials an arm would give an interval of about 7.5
points either side, so an observed rate more than about 2.5 points lower fails the success limit. Trials of
one task are not independent, so calculate both intervals by resampling whole tasks. No failure in
100 kill trials shows only that the true rate is below about 3%.

## Benchmarks

Each roadmap improvement has a test and a starting figure. Figures are for `main` at `a63d51b6` on
Linux x86-64, with one run of each behaviour test, so they describe behaviour and not speed.

| Improvement | Test | Now | Target | What would be a lead |
| --- | --- | --- | --- | --- |
| [1.1](../roadmap.md#milestone-1-every-turn-behaves) One system prompt | 4 short interactive turns | Up to 5 copies of the identity prompt in one request | 1 copy, always | None; this is a repair |
| [1.2](../roadmap.md#milestone-1-every-turn-behaves) Accept finished answers | One file edit answered 'Fixed the off-by-one error in the loop bound.' | 5 model requests | 2 | Lower cost per solved task |
| [1.4](../roadmap.md#milestone-1-every-turn-behaves) Schedules continue | Job due each minute whose first run fails | No second run in 3 minutes | Next run on time | None; this is a repair |
| [2.1](../roadmap.md#milestone-2-no-lost-work) Save each step | Kill tests | 0 messages kept | Prompt, calls and committed results kept | A published matrix with 0 lost commits and 0 repeated effects |
| [3.1](../roadmap.md#milestone-3-less-context-better-used) Smaller default tool list | Size of the first request | 64 tools, 51,670 bytes, about 11,050 tokens | 16 tools, under 4,500 tokens (4,380 calculated) | Smallest list that keeps web, memory and subagents |
| [3.2](../roadmap.md#milestone-3-less-context-better-used) Append-only requests | Share of each request that repeats the last one, then cached tokens on a real provider | 100% in one short run; not measured with code diagnostics or a real provider | 100%, and 90% cached | Lower cost per solved task |
| [3.3](../roadmap.md#milestone-3-less-context-better-used) Context fits the model | 14 reads of about 51,000 characters, then a question about each | 2 or 3 results visible from the fifth request | Every result visible until 75% of the model's window is used | Higher recall at equal cost |
| [3.5](../roadmap.md#milestone-3-less-context-better-used) Learning everywhere | 10 related tasks with learning on and off | Not measured | Fewer steps with learning on | A repeatable gain that no other tool publishes |
| [5.2](../roadmap.md#milestone-5-independent-proof) Task results | Terminal-Bench 4.1 CPU through Harbor | Not measured | See the first test above | See the first test above |
| [5.3](../roadmap.md#milestone-5-independent-proof) Long runs | 24 hours with a message each minute and a job every 5 minutes | Not measured | Memory, file handles and database growth level off | A published 24-hour record |

### Scripted model tests

These need no API key. The tested program talks to a small HTTP server on `127.0.0.1` that answers
`/v1/chat/completions` from a script and logs each request body.

1. Start the server with the script for the test: which tool to call, how many times, what to answer, and
   whether to return an error first.
2. Create an empty home. Point `model.base_url` at the server with a placeholder key.
3. Clear the environment, set only `HOME`, `HERMES_HOME`, `PATH` and `LANG`, and run the command.
4. Count requests, bytes, system messages, tools and tool results in the log. Count side effects from
   a file that the tool appends to.

The mock provider in [`hermes-eval`](../../crates/hermes-eval/README.md#concurrent-session-memory)
already covers the server and the clean home. Roadmap item [2.6](../roadmap.md#milestone-2-no-lost-work)
adds the scripts, so that anyone can repeat these figures.

### Kill tests

Run the program in its own process group and kill the whole group with `SIGKILL` at each point:

1. after the prompt is accepted;
2. after the model asks for a tool and before the tool starts;
3. after the tool's side effect and before its result is stored;
4. after the result is stored and before the next model request;
5. whilst the last answer is streaming;
6. during compaction;
7. during delivery to a chat platform.

Do 100 trials at each point on the command line, API server, messaging gateway and desktop. After a
restart, count stored prompts, calls and results. Compare them with the commit log and count every
side effect. At point 3, require 'outcome unknown' for the write, even if the tool already returned.
At point 4, require the committed result. Neither restart may repeat the write.

### Rules for comparisons

- Use the same model, provider, machine, limits and task files. Pin every revision.
- Alternate the order of the tools. Run at least 5 trials a task, and count an error as a failure.
- Record success, cost, tokens, cached tokens, steps and time for every trial.
- Publish the configuration, scripts and raw results with the table. State the date and what was not tested.
- For Hermes Agent, use the adapter in [Harbor](https://github.com/harbor-framework/harbor) and pin its version; it installs from `main` by default. For Reformed Agent, use the adapter in [`scripts/harbor/reformed_agent.py`](../evals/harbor.md) and pin Harbor and the agent version.

## Keeping this page current

Update it when Hermes Agent publishes a stable release and before each Reformed Agent release. A row
moves up only when the change is in a stable release and a named test covers it. Record the date and
revision each time. Self-scored labels, method counts and test counts do not move a row.
