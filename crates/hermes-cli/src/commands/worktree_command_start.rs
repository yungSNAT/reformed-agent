// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::fs::File;
use std::path::PathBuf;
use std::sync::OnceLock;

use hermes_config::loader::WORKTREE_ENV;
use hermes_config::GatewayConfig;

use super::{claim, create, is_local, repo_root, tree_name};
use crate::cli::{Cli, CliCommand};

/// The worktree this process started in.
static ENTERED: OnceLock<PathBuf> = OnceLock::new();

/// Moves the process into the worktree that `--worktree` or `worktree: true`
/// asks for, before any session or tool exists. An error means that it must
/// not carry on in the original checkout. A process that is already in a
/// worktree made here keeps it from being pruned.
pub fn start_in_worktree(
    cli: &Cli,
    command: &mut CliCommand,
    config: Option<&GatewayConfig>,
) -> Result<(), String> {
    // A one-shot slash command, such as the `/worktree prune` that `leave_worktree`
    // suggests, holds no conversation.
    let query = match command {
        CliCommand::Chat(chat) => chat.query.as_deref(),
        _ => None,
    };
    let query = cli.oneshot.as_deref().or(query);
    let slash = query.is_some_and(|text| crate::commands::is_slash_command(text, config));
    // Children inherit the variable, and work in the tree of their parent.
    let by_config = cli.holds_conversation()
        && !slash
        && config.is_some_and(|config| config.worktree)
        && std::env::var_os(WORKTREE_ENV).is_none();
    let name = cli.worktree.as_deref().or(by_config.then_some(""));
    if name.is_some() && !config.is_some_and(is_local) {
        return Err("--worktree requires a local terminal and a readable config.yaml.".into());
    }
    let _entered = name
        .map(|name| enter(name, command))
        .transpose()
        .map_err(|err| format!("cannot start in a worktree: {err}"))?;
    hermes_core::git::hold_current_worktree().map_err(|err| err.to_string())
}

/// Returns the lock that keeps the tree until the process holds its own.
fn enter(name: &str, command: &mut CliCommand) -> Result<File, String> {
    let failed = |err: std::io::Error| err.to_string();
    if let CliCommand::Chat(args) = command {
        // `-` is standard input.
        if let Some(file) = args
            .query_file
            .as_mut()
            .filter(|file| file.as_os_str() != "-")
        {
            *file = std::path::absolute(&*file).map_err(failed)?;
        }
    }
    let here = std::env::current_dir().map_err(failed)?;
    let root = repo_root(&here)?.ok_or(super::NOT_IN_REPO)?;
    let trees = root.join(".worktrees");
    let earlier = tree_name(name)?.map(|name| trees.join(name));
    let (tree, note) = match earlier.filter(|tree| tree.exists()) {
        Some(tree) => {
            claim(&root, &tree).map_err(|why| format!("{} is {why}", tree.display()))?;
            (tree, String::new())
        }
        None => {
            let (name, note) = create(&root, name)?;
            (trees.join(name), note)
        }
    };
    let held = hermes_core::git::share_worktree(&tree).map_err(failed)?;
    let unheld = format!(
        "{} cannot be kept from /worktree prune{note}",
        tree.display()
    );
    let held = held.ok_or(unheld)?;
    std::env::set_current_dir(&tree).map_err(failed)?;
    let tree = std::env::current_dir().map_err(failed)?;
    std::env::set_var("TERMINAL_CWD", &tree);
    std::env::set_var(WORKTREE_ENV, &tree);
    eprintln!("Working in the worktree {}{note}", tree.display());
    let _ = ENTERED.set(tree);
    Ok(held)
}

/// Says on exit where the worktree is, which stays in place.
pub fn leave_worktree() {
    if let Some(tree) = ENTERED.get() {
        eprintln!(
            "Your worktree is still at {}. In the main checkout, `reformed -z \"/worktree prune\"` \
             removes worktrees that are clean and merged.",
            tree.display()
        );
    }
}
