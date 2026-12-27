// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `/worktree`: isolated git worktrees (upstream `_handle_worktree_command`
//! in `hermes_cli/cli_commands_mixin.py`, with `_setup_worktree` and the
//! `worktree_gc` pruner).
//!
//! `new [name]` adds `<repo>/.worktrees/<name>` on branch `hermes/<name>`
//! from HEAD and moves this session's local tools and commands there.
//! `prune [--dry-run]` removes only trees `new` made, inside the real
//! `.worktrees/` folder, with no changed, untracked or ignored file, no lock
//! and no commit beyond the trunk, through git's own `worktree remove` and
//! `branch -d`. Each tree carries [`OWNER_MARK`] in its Git admin folder, and
//! every session that works in the tree holds a shared lock on it.
//! Git runs through [`hermes_core::git::read_only_git`] and
//! [`hermes_core::git::worktree_git`], so the repository's configuration
//! cannot run a filter or a hook.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use hermes_core::git::{GitRead, WorktreeOp};

use super::{emit_command_output, AgentError, App, CommandResult};

/// The tree selected for one interactive session.
#[derive(Clone, Debug)]
pub(crate) struct Active {
    pub(crate) path: PathBuf,
    branch: String,
    // Keeps the ownership marker locked until the last session clone drops it.
    _lease: Option<std::sync::Arc<std::fs::File>>,
}

const USAGE: &str = "Usage: /worktree [new [name] | list | prune [--dry-run]]";
const NOT_IN_REPO: &str = "Not inside a git repository.";
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Writing or deleting a large tree takes a while; upstream allows 120 seconds. Git stopped
/// part way through a removal leaves a tree with files missing, which prune then keeps.
const TREE_TIMEOUT: Duration = Duration::from_secs(120);
/// Records the branch in the tree's Git admin folder until `worktree remove`.
const OWNER_MARK: &str = "hermes-worktree";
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
    let active = app.active_worktree.clone();
    let cwd = super::diff_command::session_cwd(app);
    let local = is_local(app);
    let result = tokio::task::spawn_blocking(move || {
        if !local {
            return Err("/worktree requires a local terminal.".into());
        }
        worktree(&args, &cwd?, active.as_ref())
    })
    .await
    .unwrap_or_else(|err| Err(format!("/worktree stopped: {err}")));
    let text = match result {
        Ok(Outcome::Text(text)) | Err(text) => text,
        Ok(Outcome::Enter(tree, created)) => enter(app, tree, created),
    };
    emit_command_output(app, text);
    Ok(CommandResult::Handled)
}

fn is_local(app: &App) -> bool {
    app.config.terminal.backend == hermes_config::TerminalBackendType::Local
        && hermes_tools::terminal_requirements::non_local_terminal_backend().is_none()
}

#[derive(Debug)]
enum Outcome {
    Text(String),
    /// A new tree to move into, with the lines reporting its creation.
    Enter(Active, String),
}

fn worktree(args: &[String], cwd: &Path, active: Option<&Active>) -> Result<Outcome, String> {
    let sub = args.first().map(|s| s.to_lowercase()).unwrap_or_default();
    let rest = args.get(1..).unwrap_or_default().join(" ");
    let root = repo_root(cwd)?;
    let text = match (sub.as_str(), root) {
        ("" | "status" | "show", root) => status(active, root.is_some()),
        ("new" | "add" | "create", None) => {
            "❌ /worktree new requires being inside a git repository.".to_string()
        }
        ("new" | "add" | "create", Some(root)) => {
            let (tree, note) = create(&root, &rest)?;
            let created = format!(
                "✓ Worktree created: {}\n  Branch: {}\n  Base:   HEAD{note}",
                tree.path.display(),
                tree.branch
            );
            return Ok(Outcome::Enter(tree, created));
        }
        ("list" | "ls" | "prune" | "gc" | "clean", None) => NOT_IN_REPO.to_string(),
        ("list" | "ls", Some(root)) => {
            let (ok, out) = write(&root, WorktreeOp::List { porcelain: false })?;
            let out = ok.then_some(out).ok_or("  Could not list worktrees.")?;
            let shown: Vec<String> = out.lines().map(|l| format!("  {l}")).collect();
            shown.join("\n")
        }
        ("prune" | "gc" | "clean", Some(root)) => {
            let dry_run = match &args[1..] {
                [] => false,
                [flag]
                    if flag.eq_ignore_ascii_case("--dry-run")
                        || flag.eq_ignore_ascii_case("-n") =>
                {
                    true
                }
                _ => return Ok(Outcome::Text(USAGE.to_string())),
            };
            prune(&root, active, dry_run)?
        }
        (other, _) => format!("  Unknown /worktree subcommand: {other}\n  {USAGE}"),
    };
    Ok(Outcome::Text(text))
}

fn status(active: Option<&Active>, in_repo: bool) -> String {
    let mut lines = match active {
        Some(tree) => vec![
            format!("  Active worktree: {}", tree.path.display()),
            format!("  Branch: {}", tree.branch),
        ],
        None => vec!["  No active worktree for this session.".to_string()],
    };
    if in_repo {
        lines.push("  /worktree new [name]: create one and move this session into it".into());
        lines.push("  /worktree prune: reclaim clean trees with no unmerged commits".into());
    } else {
        lines.push("  (not inside a git repository)".into());
    }
    lines.join("\n")
}

fn enter(app: &mut App, tree: Active, created: String) -> String {
    if let Err(err) = app.enter_worktree(tree.clone()) {
        return format!("{created}\n  ⚠ Created worktree but could not enter it: {err}");
    }
    // Saved now, as the session may close before its next turn does so.
    if !app.messages.is_empty() {
        if let Err(err) = app.persist_session_snapshot(None) {
            tracing::warn!(error = %err, "Could not save the session's worktree");
        }
    }
    format!(
        "{created}\n  ✅ Worktree ready: {}\n  Branch: {}\n  \
        Terminal and file tools now operate in the worktree.",
        tree.path.display(),
        tree.branch
    )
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
    cmd.args(args);
    finish(hermes_core::git::output_within_timeout(&mut cmd, timeout))
}

/// Hook-free `op` in `dir`, as [`read`] reports it.
fn write(dir: &Path, op: WorktreeOp) -> Result<(bool, String), String> {
    let git = hermes_core::git::worktree_git(dir).ok_or(UNSAFE)?;
    finish(git.output(op, time_limit(op)))
}

fn time_limit(op: WorktreeOp) -> Duration {
    match op {
        WorktreeOp::Add { .. } | WorktreeOp::Remove(_) => TREE_TIMEOUT,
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

/// Makes the tree and its branch and marks the tree as this command's. The
/// text is a line to add to the report, or empty.
fn create(root: &Path, raw: &str) -> Result<(Active, String), String> {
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
    copied_config_is_safe(root)?;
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
    let marker = mark(root, &path, &branch);
    let mut note = mark_note(marker.as_ref().err().map(String::as_str));
    if let Err(err) = ignore_worktrees(root) {
        use std::fmt::Write;
        let _ = write!(note, "\n  ⚠ Could not update .gitignore: {err}");
    }
    Ok((
        Active {
            path,
            branch,
            _lease: marker.ok().map(std::sync::Arc::new),
        },
        note,
    ))
}

fn mark_note(error: Option<&str>) -> String {
    match error {
        None => String::new(),
        Some(err) => format!(
            "\n  ⚠ Could not mark it as this command's, so /worktree prune will keep it: {err}"
        ),
    }
}

/// Writes [`OWNER_MARK`], holding `branch`, into the git admin folder of the
/// tree `new` has just made.
fn mark(root: &Path, tree: &Path, branch: &str) -> Result<std::fs::File, String> {
    use std::io::Write;
    let admin = admin_dir(&admin_dirs(root)?, tree).ok_or("its git admin folder was not found")?;
    let mut file =
        std::fs::File::create_new(admin.join(OWNER_MARK)).map_err(|err| err.to_string())?;
    file.try_lock().map_err(|err| err.to_string())?;
    writeln!(file, "{branch}").map_err(|err| err.to_string())?;
    // Shared from here on, so other sessions can use the tree as well.
    file.unlock().map_err(|err| err.to_string())?;
    file.lock_shared().map_err(|err| err.to_string())?;
    Ok(file)
}

/// Each linked worktree's git admin folder with the canonical tree it
/// serves, read from the `gitdir` file git keeps there.
fn admin_dirs(root: &Path) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let args = ["--path-format=absolute", "--git-common-dir"];
    let (ok, out) = read(root, GitRead::RevParse, args, GIT_TIMEOUT)?;
    let common = ok
        .then(|| git_bash_path(&out, cfg!(windows)))
        .ok_or("✗ Cannot find the repository's git folder.")?;
    let mut admins = Vec::new();
    for admin in entries(&common.join("worktrees"))? {
        let file = admin.join("gitdir");
        let gitdir = std::fs::read_to_string(&file)
            .map_err(|err| format!("Cannot read {}: {err}", file.display()))?;
        // A relative gitdir is relative to the admin folder.
        let dotgit = admin.join(git_bash_path(gitdir.trim_end(), cfg!(windows)));
        let parent = dotgit.parent().ok_or("Invalid gitdir path.")?;
        match parent.canonicalize() {
            Ok(tree) => admins.push((admin, tree)),
            // Git retains records of worktrees removed outside Git.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(format!("Cannot resolve {}: {err}", parent.display())),
        }
    }
    Ok(admins)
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

fn admin_dir(admins: &[(PathBuf, PathBuf)], tree: &Path) -> Option<PathBuf> {
    let tree = tree.canonicalize().ok()?;
    admins
        .iter()
        .find(|(_, served)| *served == tree)
        .map(|(admin, _)| admin.clone())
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

/// `worktree add` copies `config.worktree` into the new tree's git folder,
/// where a relative include names another file than the one checked, as
/// upstream's `workspace_git(worktree_add=True)` refuses. Uses `--null --list`
/// byte-for-byte so non-UTF-8 keys cannot evade `--get-regexp`, and fails
/// closed on any read or parse error.
fn copied_config_is_safe(root: &Path) -> Result<(), String> {
    let args = ["--path-format=absolute", "--git-path", "config.worktree"];
    let (ok, out) = read(root, GitRead::RevParse, args, GIT_TIMEOUT)?;
    let unreadable = "✗ Cannot read the repository's worktree config.";
    let file = ok
        .then(|| git_bash_path(&out, cfg!(windows)))
        .ok_or(unreadable)?;
    if !file.exists() {
        return Ok(());
    }
    let mut cmd = hermes_core::git::read_only_git(root)
        .ok_or(UNSAFE)?
        .command(GitRead::Config);
    cmd.args([
        OsStr::new("--file"),
        file.as_os_str(),
        OsStr::new("--null"),
        OsStr::new("--list"),
    ]);
    let listed = hermes_core::git::output_within_timeout(&mut cmd, GIT_TIMEOUT)
        .ok_or("git timed out or could not start.")?;
    if !listed.status.success() {
        return Err(unreadable.to_string());
    }
    if has_relative_include(&listed.stdout) {
        return Err("✗ Refused: config.worktree includes a file by a relative path.".to_string());
    }
    Ok(())
}

fn has_relative_include(nul_list_stdout: &[u8]) -> bool {
    nul_list_stdout.split(|byte| *byte == 0).any(|entry| {
        if entry.is_empty() {
            return false;
        }
        let (key, value) = entry
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or((entry, &[][..]), |nl| (&entry[..nl], &entry[nl + 1..]));
        let Some(first) = key.iter().position(|byte| *byte == b'.') else {
            return false;
        };
        let last = key.iter().rposition(|byte| *byte == b'.').unwrap_or(first);
        if !matches!(
            (&key[..first], &key[last + 1..]),
            (b"include" | b"includeif", b"path")
        ) {
            return false;
        }
        !std::str::from_utf8(value).is_ok_and(|v| Path::new(v).is_absolute())
    })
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

use worktree_command_prune::prune;

#[path = "worktree_command_session.rs"]
mod worktree_command_session;
pub use worktree_command_session::{hold_current_worktree, resume_worktree};

#[cfg(test)]
#[path = "worktree_command_tests.rs"]
mod tests;
