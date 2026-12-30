// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Checks on the words of one simple command, for dangers a pattern over its
//! text misses: options in another order, abbreviated or apart (`rm -v -r -f`).

use std::sync::LazyLock;

use regex::Regex;

use super::pipe_shell::command_lines::{git_subcommand_at, Arg};
use super::BLOCK_DEVICE_PATH;

static BLOCK_DEVICE_EXACT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?i)^{BLOCK_DEVICE_PATH}$")).unwrap());

/// Directories whose recursive deletion no approval may allow.
const PROTECTED_DIRS: &[&str] = &["/", "/.", "/home", "/etc", "/usr", "/var", "/boot", "/bin"];

/// A command word's name without its directory, suffix and case.
pub(super) fn base_command(word: &str) -> String {
    let base = word.rsplit('/').next().unwrap_or(word).to_ascii_lowercase();
    base.strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".com"))
        .unwrap_or(&base)
        .to_string()
}

/// Whether `rm` on this argument takes a system directory or the home directory.
fn is_rm_protected_target(arg: &Arg) -> bool {
    let mut path = arg.text.clone();
    if arg.computed {
        path.retain(|c| !matches!(c, '"' | '\''));
    }
    while path.contains("//") {
        path = path.replace("//", "/");
    }
    let path = path
        .strip_suffix('/')
        .filter(|rest| !rest.is_empty())
        .unwrap_or(&path);
    // A quoted `~`, `$HOME` or `*` is a plain file name.
    let home = if arg.tilde {
        path.strip_prefix('~')
    } else if arg.computed {
        path.strip_prefix("$HOME")
            .or_else(|| path.strip_prefix("${HOME}"))
    } else {
        None
    };
    if let Some(rest) = home {
        return rest.is_empty() || (arg.glob && matches!(rest, "/*" | "*"));
    }
    let contents = path.strip_suffix("/*").filter(|_| arg.glob);
    PROTECTED_DIRS.contains(&path)
        || contents.is_some_and(|dir| dir.is_empty() || PROTECTED_DIRS.contains(&dir))
}

#[derive(Default)]
struct RmArgs<'a> {
    recursive: bool,
    force: bool,
    no_preserve_root: bool,
    targets: Vec<&'a Arg>,
}

fn rm_args(args: &[Arg]) -> RmArgs<'_> {
    let mut rm = RmArgs::default();
    let mut options = true;
    for arg in args.iter().skip(1) {
        let text = arg.text.as_str();
        if options && text == "--" {
            options = false;
        } else if options && text.starts_with("--") {
            // getopt_long accepts a prefix of a long option.
            let option = text.to_ascii_lowercase();
            if "--recursive".starts_with(&option) {
                rm.recursive = true;
            } else if "--force".starts_with(&option) {
                rm.force = true;
            } else if "--no-preserve-root".starts_with(&option) {
                rm.no_preserve_root = true;
            }
        } else if let Some(letters) = text
            .strip_prefix('-')
            .filter(|letters| options && letters.bytes().all(|b| b.is_ascii_alphabetic()))
        {
            if letters.contains(['r', 'R']) {
                rm.recursive = true;
            }
            if letters.contains(['f', 'F']) {
                rm.force = true;
            }
        } else {
            rm.targets.push(arg);
        }
    }
    rm
}

/// Whether `kill` sends SIGKILL, and whether it signals every process (`-1`).
fn kill_args(args: &[Arg]) -> (bool, bool) {
    let (mut force, mut every_process) = (false, false);
    let mut words = args.iter().skip(1).map(|arg| arg.text.as_str());
    while let Some(word) = words.next() {
        let signal = match word {
            "--" => return (force, every_process || words.any(|target| target == "-1")),
            "-1" => {
                every_process = true;
                continue;
            }
            "-s" | "-n" | "--signal" => words.next(),
            _ => word
                .strip_prefix("--signal=")
                .or_else(|| word.strip_prefix("-s"))
                .or_else(|| word.strip_prefix('-')),
        };
        if signal.is_some_and(|signal| {
            matches!(
                signal.to_ascii_uppercase().as_str(),
                "9" | "KILL" | "SIGKILL"
            )
        }) {
            force = true;
        }
    }
    (force, every_process)
}

/// Why no approval may let this command run.
pub(super) fn hardline_tokens_reason(args: &[Arg]) -> Option<&'static str> {
    match base_command(&args.first()?.text).as_str() {
        "rm" => {
            let rm = rm_args(args);
            let protected = rm.targets.iter().any(|arg| is_rm_protected_target(arg));
            (rm.recursive && rm.force && protected)
                .then_some("unrecoverable recursive delete of a protected path")
        }
        "kill" => kill_args(args).1.then_some("system-wide kill"),
        exe if exe == "mkfs" || exe.starts_with("mkfs.") => args
            .iter()
            .any(|arg| BLOCK_DEVICE_EXACT.is_match(&arg.text))
            .then_some("filesystem creation on a block device"),
        _ => None,
    }
}

pub(super) fn denied_tokens_match(args: &[Arg]) -> bool {
    args.first()
        .is_some_and(|program| base_command(&program.text) == "rm")
        && rm_args(args).no_preserve_root
}

/// The danger, named as in `DANGEROUS_COMMAND_RULES`, that needs approval.
/// `broad_chmod` counts modes that let others write besides 777.
pub(super) fn dangerous_tokens_finding(args: &[Arg], broad_chmod: bool) -> Option<&'static str> {
    match base_command(&args.first()?.text).as_str() {
        "rm" => rm_args(args).recursive.then_some("recursive delete"),
        "kill" => kill_args(args).0.then_some("force kill processes"),
        "git" => git_finding(args),
        "chmod" => args
            .iter()
            .any(|arg| lets_others_write(&arg.text, broad_chmod))
            .then_some("world/other-writable permissions"),
        _ => None,
    }
}

fn lets_others_write(mode: &str, broad: bool) -> bool {
    // In `a+rx,u+w` and `a+x-w`, others get no `w`.
    let mut granted = mode
        .split(',')
        .filter_map(|clause| clause.split('-').next());
    mode == "777"
        || (broad
            && (mode == "666"
                || granted.any(|clause| {
                    (clause.starts_with("o+") || clause.starts_with("a+")) && clause.contains('w')
                })))
}

fn git_finding(args: &[Arg]) -> Option<&'static str> {
    let at = git_subcommand_at(args.iter().map(|arg| arg.text.as_str()))?;
    let mut words = args[at..].iter().map(|arg| arg.text.as_str());
    let short =
        |word: &str, flag| word.starts_with('-') && !word.starts_with("--") && word.contains(flag);
    match args[at].text.as_str() {
        "reset" => words
            .any(|word| word == "--hard")
            .then_some("git reset --hard (destroys uncommitted changes)"),
        // `--force-with-lease` and a `+` before a refspec force the push too.
        "push" => words
            .any(|word| word.starts_with("--force") || word.starts_with('+') || short(word, 'f'))
            .then_some("git force push (rewrites remote history)"),
        "clean"
            if words
                .clone()
                .any(|word| word == "--dry-run" || short(word, 'n')) =>
        {
            None
        }
        "clean" => words
            .any(|word| word == "--force" || short(word, 'f'))
            .then_some("git clean with force (deletes untracked files)"),
        _ => None,
    }
}
