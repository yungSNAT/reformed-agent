# Target architecture

Every host should start a turn the same way, run a tool the same way and save each step as it happens.
Today each host assembles its own agent, 2 pieces of code can run a batch of tools and a turn is saved
only when it ends. Many of the faults in the [comparison](../competitive/README.md#behind) come from
those 3 things or from how the agent builds its requests.

The crates, their [enforced layers](../../.github/crate-layers), Tokio and SQLite stay. The work is
mostly removal and joining up; no rewrite is planned. [How a turn runs](how-a-turn-runs.md) describes the code today,
and the [roadmap](../roadmap.md) sets the order.

## Design

```mermaid
%%{init: {"theme":"base","look":"classic","themeVariables":{"background":"#000000","primaryColor":"#66023C","primaryTextColor":"#E5E4E2","primaryBorderColor":"#E5E4E2","lineColor":"#FFD32A","clusterBkg":"#000000","clusterBorder":"#9B7735","titleColor":"#E5E4E2","edgeLabelBackground":"#000000"}}}%%
flowchart TD
  H["Hosts: command line, terminal UI, desktop, chat platforms, API, ACP and cron"]
  A["One assembly function"]
  L["Agent loop"]
  R["Request builder: append-only, sized to the model"]
  P["Model provider"]
  T["One tool dispatch point: policy, guard, stop"]
  C["One child process launcher"]
  S[("sessions.db")]
  H --> A --> L
  L --> R --> P
  L --> T --> C
  L -- "each step, as it happens" --> S
  S -- "resume, with unknown outcomes marked" --> A
  classDef default fill:#66023C,stroke:#E5E4E2,stroke-width:2px,color:#E5E4E2
  classDef external fill:#005EB8,stroke:#E5E4E2,stroke-width:2px,color:#E5E4E2
  classDef review fill:#990024,stroke:#E5E4E2,stroke-width:2px,color:#E5E4E2
  class P external
  class T,S review
```

## Decisions

### 1. One assembly function

**Decision.** One function in `hermes-app-runtime` builds the `AgentLoop` for every host. It takes the
config, session, interrupt, tools, callbacks and a list of what the host can do. Subagents and background
reviews still derive theirs from the parent agent.

**Why.** The shipped front ends have 7 constructor calls across 6 hosts. Only the interactive command
line attaches the subagent runner, and cron starts from default agent settings. Several hosts
therefore offer `delegate_task`, which does not work there.

**Trade-off.** A host object that owns the whole run was considered. It would move far more code, and
one port that built such a layer still constructs agents outside it. A function gives the same
guarantee with a source test. Cron sits in a lower layer, so it receives the function as an argument.

### 2. Stop a tool from inside the existing bridge

**Decision.** Pass the turn's interrupt to the function that runs a tool and wait for whichever comes
first, the result or the stop. Report a stopped write as 'outcome unknown'.

**Why.** The loop checks for a stop before and after a batch of tools, so a long command runs to its
end. The desktop terminal tool already races its result against a stop, and the same method covers
every host.

**Trade-off.** Tool handlers are already asynchronous; only the agent's wrapper around them blocks. Making
the wrapper asynchronous would free one thread for each running tool, but a stop does not need it, and neither
change can cancel a handler that blocks. `hermes-tools` sits below the agent in the crate layers, so it
receives the stop as a future, or the interrupt type moves to `hermes-core`.

### 3. Save each step in the existing message table

**Decision.** Commit the prompt, then the assistant row with its tool calls before any tool starts,
then each result as it finishes. If the tool call row cannot be saved, do not run the tools. If a batch
limit or a note changes a result, update its row before the next request. On
load, one shared step gives every unanswered call a result: read-only tools are marked 'not completed' and all
others 'outcome unknown; check before you repeat it'.

**Why.** The saved call is the record that a tool may have run. No separate table of intentions,
lease or second store is needed for that.

**Trade-off.** Each step costs a database commit. The budget is 5 ms at the 95th percentile on a local
SSD; use write-ahead logging if the default journal misses it. The agent still cannot know whether an interrupted
command took effect. It says so and does not guess.

**Remove first.** With the default threshold and a saved checkpoint, 3 or more failed tool calls in
one batch restore that checkpoint. The count starts again for each batch. Restoring the checkpoint
can discard later successful results. The unused write receipt journal in
[`dispatch.rs`](../../crates/hermes-tools/src/dispatch.rs) duplicates this design.

### 4. One dispatch point for tools

**Decision.** Every tool call from a model or an MCP client passes through `ToolRegistry`. Approval,
the operator's tool guard, stop handling and any future plugin hook attach there. Every tool that
starts a program uses one launcher, which applies the same settings each time.

**Why.** A rule in one place applies to every tool and host, including tools added later.

**Trade-off.** One launcher must serve foreground commands, background processes, scripts and cron. Keep
its interface small: program, arguments, folder, settings and limits.

### 5. Requests that only grow

**Decision.** Send one system prompt. Never insert or change an earlier message until compaction,
except to archive old tool results at the start of a turn once the provider's cache has expired.
Put code diagnostics and hints in the tool result they relate to. Size the context from the model's
window and count tool schemas and arguments.

**Why.** Providers cache a request by its unchanged beginning. A system message added during a run
moves to the front of an Anthropic request, which changes everything after it.

**Trade-off.** Larger contexts cost more on every step if the cache misses. Fix the prefix and
measure cached tokens first, then raise the budget, with a cap the user can set.

### 6. A short default tool list

**Decision.** The command line offers 16 tools by default: `read_file`, `write_file`, `patch`,
`search_files`, `terminal`, `process`, `todo`, `clarify`, `web_search`, `web_extract`, `skills_list`,
`skill_view`, `skill_manage`, `memory`, `session_search` and `delegate_task`. Add `vision_analyze`
when the model accepts images. Browser, media, smart home and operator tools stay one setting away.

**Why.** It cuts the first request from about 11,050 to 4,380 tokens by calculation. It also gives
the model fewer wrong choices.

**Trade-off.** Hermes Agent instead loads rarely used tools through a search tool. With 16 tools there is little
left to defer, and each search costs a model request. Keep on-demand loading for MCP servers, where
the list has no upper limit. Chat platforms share the current bundle, so change only the command line default.

### 7. Trust the model's answer, check the work

**Decision.** Delete the phrase checks that reject a final answer, together with the hints that
teach the model to satisfy them. Keep detection of unparsed tool calls and of a promise to act
with no action.

**Why.** The checks look for words and not results. A correct answer to a one-file edit took 5 requests
instead of 2.

**Trade-off.** A weaker model may stop early more often. Test one small model before release. If a check
returns, base it on evidence such as a failed test after an edit.

### 8. The desktop is a client

**Decision.** Ship one desktop application, the Tauri app in [`desktop/`](../../desktop). It speaks
to the gateway and holds no agent logic. Approvals, editing and stopping live in the gateway, so any
client gains them.

**Why.** The Tauri app replaced an earlier egui app, and the work on the gateway outlived it.

**Trade-off.** The egui app could check a provider key and the Tauri app cannot yet. Until it can, set
up a provider with `reformed setup`. No release ships the Tauri app before it has the key form.

### 9. A sandbox is opt-in

**Decision.** Document Docker as the isolation boundary. Later, offer a Linux profile that limits
writes to the workspace, temporary folder and named caches.

**Why.** A strict default would break ordinary builds, which write to shared caches, use the network and
sometimes call `sudo`. Windows has no equivalent in this code.

**Trade-off.** The default stays less strict than one comparable tool, which sandboxes commands where it can. Users who need isolation
should run commands in Docker.

## Rules the tests must hold

1. A front end builds `AgentLoop` in one function only.
2. Every tool offered in a host has a working implementation in that host.
3. Every model tool call passes one dispatch point and gets exactly one result.
4. A stop ends a running cancellable tool and its child processes within 2 seconds. No host reports
   'stopped' before that.
5. A committed result survives a kill. If the tool returned before the commit and the process died
   in between, recovery treats the call as unanswered. It never reports success or repeats the call.
6. Between compactions, each request begins with the whole of the previous request. The one exception is
   archiving old tool results after the provider's cache has expired.
7. Nothing specific to one turn is written to process-wide state once the runtime has started.
8. Each new module has a production caller in the same release.

Rule 8 answers a repeated pattern. The write receipts, plugin hooks, credential pools, turn
checkpoints and subfolder instructions were each merged with tests and no production caller.

## Not planned

| Idea | Reason |
| --- | --- |
| Make the agent's tool wrapper asynchronous | Decision 2 stops a running tool without it. |
| Convert the remaining `include!` files to modules | On 22 December, 76 of 121 open pull requests touched `hermes-cli`, `hermes-agent` or `hermes-gateway`, which hold most of them, and users would see no change. Keep the [size limit](rust-module-size-policy.md) and convert a file when it is being changed anyway. |
| Replace the hand-written HTTP listeners with one framework | They work, and strict parsing would be at risk. |
| A second store for tool attempts or delivery | The message table and the gateway's pending reply records can hold both. |
| Follow Hermes Agent's internal structure | [Parity](../roadmap.md#upstream-parity) compares contracts and results only. |
| Host Python plugins | It would add a runtime that [decision 0002](../decisions/0002-rust-runtime-no-python.md) excludes. |
