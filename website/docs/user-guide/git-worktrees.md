---
sidebar_position: 3
sidebar_label: "Git Worktrees"
title: "Git Worktrees"
description: "Run multiple Reformed Agent sessions safely on the same repository using git worktrees and isolated checkouts"
---

# Git Worktrees

Reformed Agent is often used on large, long‑lived repositories. When you want to:

- Run **multiple agents in parallel** on the same project, or
- Keep experimental refactors isolated from your main branch,

Git **worktrees** are the safest way to give each agent its own checkout without duplicating the entire repository.

This page shows how to combine worktrees with Reformed Agent so each session has a clean, isolated working directory.

## Why Use Worktrees?

Reformed Agent treats the **current working directory** as the project root:

- CLI: the directory where you run `reformed`
- Messaging gateways: `terminal.cwd` from the active config, with legacy `.env` cwd values treated as compatibility fallbacks

If you run multiple agents in the **same checkout**, their changes can interfere with each other:

- One agent may delete or rewrite files the other is using.
- It becomes harder to understand which changes belong to which experiment.

With worktrees, each agent gets:

- Its **own branch and working directory**
- Its **own uncommitted changes**, so you can undo one agent's work without touching another's

See also: [Undo and rollback](./checkpoints-and-rollback.md).

## Quick Start: Creating a Worktree

From your main repository (containing `.git/`), create a new worktree for a feature branch:

```bash
# From the main repo root
cd /path/to/your/repo

# Create a new branch and worktree in ../repo-feature
git worktree add -b feature/experiment ../repo-feature
```

This creates:

- A new directory: `../repo-feature`
- A new branch: `feature/experiment` checked out in that directory

Now you can `cd` into the new worktree and run Reformed Agent there:

```bash
cd ../repo-feature

# Start Reformed Agent in the worktree
reformed
```

Reformed Agent will:

- See `../repo-feature` as the project root.
- Use that directory for context files, code edits, and tools.

## Running Multiple Agents in Parallel

You can create multiple worktrees, each with its own branch:

```bash
cd /path/to/your/repo

git worktree add -b feature/a ../repo-experiment-a
git worktree add -b feature/b ../repo-experiment-b
```

In separate terminals:

```bash
# Terminal 1
cd ../repo-experiment-a
reformed

# Terminal 2
cd ../repo-experiment-b
reformed
```

Each process:

- Works on its own branch (`feature/a` and `feature/b`).
- Changes files in its own directory without affecting the other.

This is especially useful when:

- Running batch refactors.
- Trying different approaches to the same task.
- Pairing CLI + gateway sessions against the same upstream repo.

## Cleaning Up Worktrees Safely

When you are done with an experiment:

1. Decide whether to keep or discard the work.
2. If you want to keep it:
   - Merge the branch into your main branch as usual.
3. Remove the worktree:

```bash
cd /path/to/your/repo

# Remove the worktree directory and its reference
git worktree remove ../repo-feature
```

Notes:

- `git worktree remove` will refuse to remove a worktree with uncommitted changes unless you force it.
- Removing a worktree does **not** automatically delete the branch; you can delete or keep the branch using normal `git branch` commands.

## Best Practices

- **One worktree per experiment**
  - Create a dedicated branch/worktree for each substantial change.
  - This keeps diffs focused and PRs small and reviewable.
- **Name branches after the experiment**
  - e.g. `feature/checkpoints-docs`, `feature/refactor-tests`.
- **Commit frequently**
  - Use git commits for high‑level milestones.
  - Commit before a large change too: `/rollback` [does not restore files](./checkpoints-and-rollback.md).
- **Avoid running Reformed Agent from the bare repo root when using worktrees**
  - Prefer the worktree directories instead, so each agent has a clear scope.

## Using `reformed -w` (Automatic Worktree Mode)

The `-w` option **creates a git worktree** with its own branch and starts Reformed Agent in it. You don't need to set up worktrees manually. `cd` into your repo and run:

```bash
cd /path/to/your/repo
reformed -w
```

Reformed Agent will:

- Create a worktree under `.worktrees/` inside your repo and add that folder to `.gitignore`.
- Check out a new branch from your current commit (e.g. `hermes/hermes-<id>`).
- Run the full CLI session inside that worktree, whatever `TERMINAL_CWD` or `terminal.cwd` says.

To name the worktree, write `-w=<name>` with the equals sign. The same command returns to that worktree later, as long as nothing else is using it and it is still on its own branch. You can also combine `-w` with a single query or a saved session:

```bash
reformed -w=fix-login
reformed -w chat -q "Fix issue #123"
reformed -w=fix-login resume <session_id>
```

If Reformed Agent cannot create or open the worktree, it stops with an error instead of working in your checkout. The option needs a git repository and the `local` terminal backend. Reformed Agent also refuses a repository whose own configuration has a conditional include (`includeIf`), as it could change what git runs in the worktree.

For parallel agents, open multiple terminals and run `reformed -w` in each. Every run gets its own worktree and branch. Interactive sessions that share a home also need `HERMES_ALLOW_PARALLEL_INTERACTIVE=1`.

### Using `/worktree` in a session

`/worktree new [name]` creates a worktree and prints the command that continues your conversation in it. The running session stays where it is. `/worktree` shows whether the session is in a worktree that Reformed Agent made, and `/worktree list` shows every worktree of the repository.

### Cleaning up

Worktrees stay in place when you exit, and Reformed Agent prints the path. In your main checkout, `/worktree prune` removes the worktrees that Reformed Agent made and their branches. It keeps any worktree that is in use or locked, or that has uncommitted, untracked or ignored files or commits that are not on the main branch. `/worktree prune --dry-run` only shows what would go.

## Putting It All Together

- Use **git worktrees** to give each session its own clean checkout.
- Use **branches** to capture the high‑level history of your experiments.
- Use **commits and `git restore`** to recover from mistakes inside each worktree.

This combination gives you:

- Strong guarantees that different agents and experiments do not step on each other.
- Fast iteration cycles with easy recovery from bad edits.
- Clean, reviewable pull requests.
