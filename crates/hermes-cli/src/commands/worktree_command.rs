// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `/worktree` and `--worktree`: isolated git worktrees (upstream
//! `_handle_worktree_command` in `hermes_cli/cli_commands_mixin.py`, with
//! `_setup_worktree` and the `worktree_gc` pruner).
//!
//! `new [name]` adds `<repo>/.worktrees/<name>` on branch `hermes/<name>`
//! from HEAD and prints the command that continues the conversation there.
//! `prune [--dry-run]` removes only trees made here, inside the real
//! `.worktrees/` folder, with no changed, untracked or ignored file, no lock
//! and no commit beyond the trunk, through git's own `worktree remove` and
//! `branch -d`. Each tree carries [`WORKTREE_MARK`] in its git admin folder, and
//! every process that starts in the tree holds a shared lock on it.
//! Git runs through [`hermes_core::git::read_only_git`] and
//! [`hermes_core::git::worktree_git`], so the repository's configuration
//! cannot run a filter or a hook.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use hermes_core::git::{worktree_admin, GitRead, WorktreeOp, WORKTREE_MARK};

use super::{emit_command_output, AgentError, App, CommandResult, GatewayConfig};
use crate::cli::Cli;

const USAGE: &str = "Usage: /worktree [new [name] | list | prune [--dry-run]]";
const NOT_IN_REPO: &str = "Not inside a git repository.";
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Writing or deleting a large tree takes a while; upstream allows 120 seconds. Git stopped
/// part way through a removal leaves a tree with files missing, which prune then keeps.
const TREE_TIMEOUT: Duration = Duration::from_secs(120);
/// Trunks a tree's commits are judged against, in upstream's order.
const TRUNKS: [&str; 5] = [
    "refs/remotes/origin/HEAD",
    "refs/remotes/origin/main",
    "refs/remotes/origin/master",
    "refs/heads/main",
    "refs/heads/master",
];

/// `/worktree [status|new [name]|list|prune [--dry-run]]`. Git runs on the
/// blocking pool, as `worktree add` may take up to [`TREE_TIMEOUT`].
pub(super) async fn handle_worktree_command(
    app: &mut App,
    args: &[&str],
) -> Result<CommandResult, AgentError> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let has_messages = !app.messages.is_empty();
    if has_messages && args.first().is_some_and(|sub| creates(&sub.to_lowercase())) {
        // The printed command reads the conversation from the saved session.
        app.persist_session_snapshot(None)?;
    }
    let options = continue_options(
        <Cli as clap::Parser>::try_parse_from(std::env::args_os()).ok(),
        has_messages.then_some(app.session_id.as_str()),
    );
    let local = is_local(&app.config);
    let result = tokio::task::spawn_blocking(move || {
        if !local {
            return Err("/worktree requires a local terminal.".into());
        }
        let cwd = std::env::current_dir().map_err(|err| err.to_string())?;
        worktree(&args, &cwd, &options)
    })
    .await
    .unwrap_or_else(|err| Err(format!("/worktree stopped: {err}")));
    emit_command_output(app, result.unwrap_or_else(|err| err));
    Ok(CommandResult::Handled)
}

fn creates(sub: &str) -> bool {
    matches!(sub, "new" | "add" | "create")
}

/// The options after `--worktree=<name>` that open the same home and session.
fn continue_options(cli: Option<Cli>, session: Option<&str>) -> String {
    let (profile, home) = cli.map_or((None, None), |cli| (cli.profile, cli.config_dir));
    [
        profile.map(|name| format!(" --profile {name}")),
        home.map(|dir| format!(" --config-dir {}", shell_word(&dir, cfg!(windows)))),
        session.map(|id| format!(" resume {id}")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// `text` as one word for the user's shell.
pub(super) fn shell_word(text: &str, windows: bool) -> String {
    if windows {
        // cmd.exe and PowerShell both take double quotes, which no Windows path holds. A backslash
        // before the closing quote would escape it, so those at the end are doubled.
        let end = &text[text.trim_end_matches('\\').len()..];
        return format!("\"{text}{end}\"");
    }
    // Quoting fails only on a NUL, which no argument holds.
    shlex::try_quote(text).unwrap_or(text.into()).into_owned()
}

fn is_local(config: &GatewayConfig) -> bool {
    config.terminal.backend == hermes_config::TerminalBackendType::Local
        && hermes_tools::terminal_requirements::non_local_terminal_backend().is_none()
}

fn worktree(args: &[String], cwd: &Path, options: &str) -> Result<String, String> {
    let sub = args.first().map(|s| s.to_lowercase()).unwrap_or_default();
    let rest = args.get(1..).unwrap_or_default();
    let root = repo_root(cwd)?;
    Ok(match (sub.as_str(), root) {
        ("" | "status" | "show", None) => format!("  {NOT_IN_REPO}"),
        ("" | "status" | "show", Some(_)) => status(cwd)?,
        (sub, None) if creates(sub) => {
            "❌ /worktree new requires being inside a git repository.".to_string()
        }
        (sub, Some(root)) if creates(sub) => {
            let (name, note) = create(&root, &rest.join(" "))?;
            format!(
                "✓ Worktree created: {}\n  Branch: hermes/{name}\n  Base:   HEAD{note}\n  \
                This session stays where it is. To continue in the worktree, leave this \
                session and run:\n    reformed --worktree={name}{options}",
                root.join(".worktrees").join(&name).display(),
            )
        }
        ("list" | "ls" | "prune" | "gc" | "clean", None) => NOT_IN_REPO.to_string(),
        ("list" | "ls", Some(root)) => {
            let (ok, out) = write(&root, WorktreeOp::List { porcelain: false })?;
            let out = ok.then_some(out).ok_or("  Could not list worktrees.")?;
            let shown: Vec<String> = out.lines().map(|l| format!("  {l}")).collect();
            shown.join("\n")
        }
        ("prune" | "gc" | "clean", Some(root)) => match rest {
            [] => prune(&root, false)?,
            [flag] if matches!(flag.to_lowercase().as_str(), "--dry-run" | "-n") => {
                prune(&root, true)?
            }
            _ => USAGE.to_string(),
        },
        (other, _) => format!("  Unknown /worktree subcommand: {other}\n  {USAGE}"),
    })
}

fn status(cwd: &Path) -> Result<String, String> {
    let (_, top) = read(cwd, GitRead::RevParse, ["--show-toplevel"], GIT_TIMEOUT)?;
    let top = git_bash_path(&top, cfg!(windows));
    let made = worktree_admin(&top)
        .and_then(|admin| std::fs::read_to_string(admin.join(WORKTREE_MARK)).ok());
    let here = match made {
        Some(branch) => format!(
            "  This session works in the worktree {}\n  Made on branch: {}",
            top.display(),
            branch.trim_end()
        ),
        None => "  This session is not in a worktree made by /worktree new or --worktree.".into(),
    };
    Ok(format!(
        "{here}\n  /worktree new [name]: create one and show how to continue in it\n  \
        /worktree prune: remove clean trees with no unmerged commits"
    ))
}

const UNSAFE: &str = "git could not be run safely here: it is missing, older than 2.39.1, \
    or this repository's configuration could not be read or names a user.";

/// Hardened `git <sub> <args>` in `dir`: whether it succeeded, and its
/// standard output.
fn read<I, S>(
    dir: &Path,
    sub: GitRead,
    args: I,
    timeout: Duration,
) -> Result<(bool, String), String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = hermes_core::git::read_only_git(dir)
        .ok_or(UNSAFE)?
        .command(sub);
    // `git config` alone would read the file `GIT_CONFIG` names instead.
    cmd.args(args).env_remove("GIT_CONFIG");
    finish(hermes_core::git::output_within_timeout(&mut cmd, timeout))
}

/// Hook-free `op` in `dir`, as [`read`] reports it.
fn write(dir: &Path, op: WorktreeOp) -> Result<(bool, String), String> {
    let git = hermes_core::git::worktree_git(dir).ok_or(UNSAFE)?;
    finish(git.output(op, time_limit(op)))
}

fn time_limit(op: WorktreeOp) -> Duration {
    match op {
        WorktreeOp::Add { .. } | WorktreeOp::Remove { .. } => TREE_TIMEOUT,
        WorktreeOp::List { .. } | WorktreeOp::DeleteBranch(_) => GIT_TIMEOUT,
    }
}

fn finish(out: Option<Output>) -> Result<(bool, String), String> {
    let out = out.ok_or("git timed out or could not start.")?;
    let mut text = String::from_utf8(out.stdout).map_err(|_| "Git output is not UTF-8.")?;
    if text.ends_with('\n') {
        text.pop();
    }
    Ok((out.status.success(), text))
}

/// Resolves the main repository root (never a linked worktree root), so
/// `/worktree new` and `/worktree prune` act on `<repo>/.worktrees` even when
/// called from inside an active linked worktree.
fn repo_root(cwd: &Path) -> Result<Option<PathBuf>, String> {
    let (ok, top) = read(cwd, GitRead::RevParse, ["--show-toplevel"], GIT_TIMEOUT)?;
    if !ok {
        return Ok(None);
    }
    let top = git_bash_path(&top, cfg!(windows));
    let (ok, listed) = write(&top, WorktreeOp::List { porcelain: true })?;
    let main = ok
        .then(|| {
            let mut first_stanza = listed.lines().take_while(|line| !line.is_empty());
            first_stanza
                .next()
                .and_then(|line| line.strip_prefix("worktree "))
                .filter(|_| !first_stanza.any(|line| line == "bare"))
                .map(|path| git_bash_path(path, cfg!(windows)))
        })
        .flatten()
        // For a submodule or `--separate-git-dir`, git lists the git folder.
        .filter(|main| main.join(".git").exists())
        .unwrap_or(top);
    Ok(Some(main))
}

/// A Git Bash path (`/c/x`, `/cygdrive/c/x`, `/mnt/c/x`) as `C:\x` on
/// Windows, as upstream's `_normalize_git_bash_path`; any other path as is.
fn git_bash_path(text: &str, windows: bool) -> PathBuf {
    let rest = ["/cygdrive/", "/mnt/", "/"]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix));
    match rest.map(str::as_bytes) {
        Some([drive, tail @ ..])
            if windows && drive.is_ascii_alphabetic() && tail.first() == Some(&b'/') =>
        {
            let tail = String::from_utf8_lossy(&tail[1..]);
            PathBuf::from(format!(
                "{}:\\{}",
                drive.to_ascii_uppercase() as char,
                tail.replace('/', "\\")
            ))
        }
        _ => PathBuf::from(text),
    }
}

/// Upstream's tree name: runs of anything but letters, digits, `.`, `_`
/// and `-` become `-`, leading and trailing `-`, `.` and `_` go, and at
/// most 40 characters stay. So no name holds a separator, starts with `-`
/// or is `..`. `None` when nothing is left. A Windows device name is
/// refused everywhere, so a repository works the same on every system.
fn tree_name(raw: &str) -> Result<Option<String>, String> {
    let mut name = String::new();
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            name.push(c);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let trim = |s: &str| s.trim_matches(['-', '.', '_']).to_string();
    let name = trim(&trim(&name).chars().take(40).collect::<String>());
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    if device {
        return Err(format!("✗ '{name}' is a reserved device name on Windows."));
    }
    Ok((!name.is_empty()).then_some(name))
}

/// Refuses a repository or tree whose own configuration includes a file on a
/// condition, or by its worktree configuration, which `worktree add` copies:
/// it can name another filter once the tree or its branch exists.
fn fixed_config(dir: &Path) -> Result<(), String> {
    let args = ["--includes", "--null", "--show-scope", "--list"];
    let (ok, out) = read(dir, GitRead::Config, args, GIT_TIMEOUT)?;
    let mut fields = out.split_terminator('\0');
    while let (Some(scope), Some(entry)) = (fields.next(), fields.next()) {
        if (matches!(scope, "local" | "worktree") && entry.starts_with("includeif."))
            || (scope == "worktree" && entry.starts_with("include."))
        {
            let key = entry.lines().next().unwrap_or_default();
            return Err(format!(
                "✗ Refused: the repository's configuration sets {key}, which can change \
                what git runs in a worktree."
            ));
        }
    }
    ok.then_some(()).ok_or(UNSAFE.into())
}

/// Makes the tree and its branch and marks the tree as this command's. Gives
/// its name and a line to add to the report, or an empty one.
fn create(root: &Path, raw: &str) -> Result<(String, String), String> {
    let name = tree_name(raw)?
        .unwrap_or_else(|| format!("hermes-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]));
    let branch = format!("hermes/{name}");
    let dir = root.join(".worktrees");
    let path = dir.join(&name);
    if path.symlink_metadata().is_ok() {
        return Err(format!(
            "✗ Worktree already exists: {}\n  Pick a different name, \
            or remove it with: git worktree remove {}",
            path.display(),
            path.display()
        ));
    }
    let reference = format!("refs/heads/{branch}");
    let args = ["--verify", "--quiet", &reference];
    if read(root, GitRead::RevParse, args, GIT_TIMEOUT)?.0 {
        return Err(format!("✗ Branch already exists: {branch}"));
    }
    fixed_config(root)?;
    let _ = std::fs::create_dir(&dir);
    // A link named `.worktrees` would put the tree outside the repository.
    if worktrees_dir(root).is_none() {
        return Err(format!(
            "✗ {} is not a folder in the repository.",
            dir.display()
        ));
    }
    let add = WorktreeOp::Add {
        branch: &branch,
        path: &path,
    };
    if !write(root, add).is_ok_and(|(ok, _)| ok) {
        // Another process may have created the branch since our preflight.
        return Err(format!(
            "✗ Failed to create worktree: git worktree add failed or timed out. \
            Inspect {} and branch {branch} before retrying.",
            path.display()
        ));
    }
    let mut note = mark_note(mark(&path, &branch).err());
    if let Err(err) = ignore_worktrees(root) {
        use std::fmt::Write;
        let _ = write!(note, "\n  ⚠ Could not update .gitignore: {err}");
    }
    Ok((name, note))
}

fn mark_note(error: Option<String>) -> String {
    match error {
        None => String::new(),
        Some(err) => format!(
            "\n  ⚠ Could not mark it as this command's, so /worktree prune will keep it: {err}"
        ),
    }
}

/// Writes [`WORKTREE_MARK`], holding `branch`, into the git admin folder of the
/// tree `new` has just made.
fn mark(tree: &Path, branch: &str) -> Result<(), String> {
    let admin = worktree_admin(tree).ok_or("its git admin folder was not found")?;
    std::fs::File::create_new(admin.join(WORKTREE_MARK))
        .and_then(|mut file| std::io::Write::write_all(&mut file, format!("{branch}\n").as_bytes()))
        .map_err(|err| err.to_string())
}

fn entries(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let failed = |err| format!("Cannot list {}: {err}", dir.display());
    match std::fs::read_dir(dir) {
        Ok(items) => items
            .map(|item| item.map(|e| e.path()).map_err(failed))
            .collect(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(failed(err)),
    }
}

/// `<root>/.worktrees` when it is a real folder, not a link, directly inside
/// the repository.
fn worktrees_dir(root: &Path) -> Option<PathBuf> {
    let dir = root.join(".worktrees");
    let real = dir.symlink_metadata().ok()?.is_dir();
    let inside = dir.canonicalize().ok()?.parent() == Some(root.canonicalize().ok()?.as_path());
    (real && inside).then_some(dir)
}

/// Whether `tree` is a real folder directly inside [`worktrees_dir`].
fn contained(root: &Path, tree: &Path) -> bool {
    let dir = worktrees_dir(root).and_then(|dir| dir.canonicalize().ok());
    match (dir, tree.symlink_metadata(), tree.canonicalize()) {
        (Some(dir), Ok(meta), Ok(tree)) => meta.is_dir() && tree.parent() == Some(dir.as_path()),
        _ => false,
    }
}

/// Append only after Git succeeds. Never replace a user's ignore file with
/// an earlier snapshot, even when another editor saves it during creation.
fn ignore_worktrees(root: &Path) -> std::io::Result<()> {
    let path = root.join(".gitignore");
    let mut options = std::fs::OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    append_ignore(&path, options.open(&path)?)
}

fn append_ignore(path: &Path, mut file: std::fs::File) -> std::io::Result<()> {
    use std::io::{Read, Write};
    file.try_lock()?;
    let mut text = String::new();
    if !file.metadata()?.is_file() || !path.symlink_metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    file.read_to_string(&mut text)?;
    let lines = text.trim_start_matches('\u{feff}');
    if lines.lines().any(|line| line == ".worktrees/") {
        return Ok(());
    }
    let id = hermes_config::file_identity_from_file(&file);
    if !id.is_some_and(|id| id.links == 1 && Some(id) == hermes_config::file_identity(path)) {
        return Err(std::io::Error::other("file replaced or hard-linked"));
    }
    let newline = if lines.contains("\r\n") { "\r\n" } else { "\n" };
    let sep = if lines.is_empty() || lines.ends_with('\n') {
        ""
    } else {
        newline
    };
    file.write_all(format!("{sep}.worktrees/{newline}").as_bytes())
}

#[path = "worktree_command_prune.rs"]
mod worktree_command_prune;

use worktree_command_prune::{claim, prune};

#[path = "worktree_command_start.rs"]
mod worktree_command_start;
pub use worktree_command_start::{leave_worktree, start_in_worktree};

#[cfg(test)]
#[path = "worktree_command_tests.rs"]
mod tests;
