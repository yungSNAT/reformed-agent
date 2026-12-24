# Kanban worker lanes

A **worker** is a background agent that Hermes starts for 1 kanban task. This page says how a worker starts, what it is told and how its run ends.

## Start a worker

In a CLI session, run:

```
/kanban dispatch <task-id|title>
```

The interactive command splits arguments on whitespace, so use the task ID if a task's title contains spaces (otherwise words after the first are read as the message override).

You start each worker yourself. Hermes does not start 1 when a task gets an assignee. Keep the session open until the worker ends, because closing the session stops it.

The command moves the task to `doing` and starts a background chat. The first message holds the task's title, details, dependencies and attachments. To send your own message instead, add it after the task:

```
/kanban dispatch <task-id|title> "Only write the tests for this task"
```

A task in `triage` can't be dispatched. Specify it or move it first.

## What the worker gets

| Variable | Carries |
|---|---|
| `HERMES_KANBAN_BOARD` | the board the task is on |
| `HERMES_KANBAN_TASK` | the task the worker is working on |
| `HERMES_KANBAN_RUN_ID` | the background job that runs the task |
| `HERMES_KANBAN_WORKER_SCOPE` | board, task and run together, so that commands the worker runs stay on its own task |

The worker uses these tools:

| Tool | Purpose |
|---|---|
| `kanban_show` | Read the task |
| `kanban_attachments` | List the task's files |
| `kanban_complete` | Finish the task with a short summary |
| `kanban_block` | Stop and say why |
| `kanban_create` | Create a follow-up task |
| `kanban_link` | Make 1 task wait for another |

`kanban_list` and `kanban_unblock` are for the agent or person who runs the board. A worker doesn't get them.

## How a run ends

- `kanban_complete(summary=..., metadata=...)` moves the task to `done`. Hermes refuses this whilst a task it depends on is not done.
- `kanban_block(reason=...)` moves the task to `blocked`. Unblocking moves it back to `todo`. Dispatch it again to continue.

If you want to review the work first, tell the worker to block with a reason such as `review-required: check the new tests`.

## Logs

`/kanban dispatch` prints the background job's status file and log file. Both are in `~/.reformed-agent/background_jobs/`.

## Related

- [Kanban overview](./kanban): the user-facing intro.
- [Kanban tutorial](./kanban-tutorial): a walkthrough.
