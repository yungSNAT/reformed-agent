// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Program-name helpers, write-target tracking and code-loading hook checks.

use super::super::lexer::{Op, Token, Word};
use super::super::{file_name, is_assignment, LAUNCHERS};
use super::tables::{
    CODE_LOADING_ENV_VARS, DATA_READERS, DATA_SUBCOMMANDS, FILE_WRITERS, INTERPRETERS,
    PYTHON_DATA_MODULES, READER_EXEC_FLAGS, STARTERS,
};

/// `words` from the program on, after any assignments and [`STARTERS`].
pub(super) fn program_words<'a, 'b>(words: &'b [&'a Word]) -> &'b [&'a Word] {
    let before = words
        .iter()
        .take_while(|word| is_assignment(&word.value) || STARTERS.contains(&word.value.as_str()))
        .count();
    &words[before..]
}

/// The file name of a program in lower case without `.exe`, or nothing when it is computed.
pub(super) fn program_name(word: &Word) -> String {
    if word.computed || word.pattern {
        return String::new();
    }
    let name = file_name(&word.value).to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

/// Whether text may name stdin or a descriptor.
pub(super) fn may_be_stdin(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    ["stdin", "/dev/", "/proc/", "fd", "php://"]
        .iter()
        .any(|part| text.contains(part))
}

pub(super) fn normalised_file_name(path: &str) -> String {
    file_name(path)
        .trim_end_matches(['.', ' '])
        .to_ascii_lowercase()
}

/// Targets written by redirections or file-writing commands, plus whether any target is computed
/// or a glob pattern that could match a script file executed later.
pub(super) struct WrittenTargets {
    pub(super) ambiguous: bool,
    pub(super) names: Vec<String>,
}

fn is_non_launcher_starter(value: &str) -> bool {
    STARTERS.contains(&value) && !LAUNCHERS.iter().any(|(l, _, _)| *l == value)
}

pub(super) fn sort_attached_output(arg: &str) -> Option<&str> {
    if let Some((opt, out)) = arg.split_once('=') {
        let lower = opt.to_ascii_lowercase();
        (lower.starts_with("--o") && "--output".starts_with(&lower) && !out.is_empty())
            .then_some(out)
    } else {
        arg.strip_prefix('-')
            .filter(|f| !f.starts_with('-'))
            .and_then(|flags| flags.split_once('o'))
            .map(|(_, out)| out)
            .filter(|out| !out.is_empty())
    }
}

fn record_writer_args(prog: &str, args: &[&Word], ambiguous: &mut bool, names: &mut Vec<String>) {
    for arg in args {
        if arg.computed || arg.pattern {
            *ambiguous = true;
        } else if prog == "sort" && arg.value.starts_with('-') {
            if let Some(out) = sort_attached_output(&arg.value) {
                names.push(normalised_file_name(out));
            }
        } else if !arg.value.starts_with('-') {
            names.push(normalised_file_name(&arg.value));
        }
    }
}

fn record_writer_targets(words: &[&Word], ambiguous: &mut bool, names: &mut Vec<String>) {
    let mut rest = words;
    while let Some((head, tail)) = rest.split_first() {
        let v = head.value.as_str();
        if is_assignment(v) || is_non_launcher_starter(v) {
            rest = tail;
        } else {
            break;
        }
    }
    let Some((first, mut tail)) = rest.split_first() else {
        return;
    };
    let first_name = program_name(first);
    if FILE_WRITERS.contains(&first_name.as_str()) {
        record_writer_args(&first_name, tail, ambiguous, names);
    } else if LAUNCHERS.iter().any(|(l, _, _)| *l == first_name) {
        while let Some((word, args)) = tail.split_first() {
            tail = args;
            let prog = program_name(word);
            if FILE_WRITERS.contains(&prog.as_str()) {
                record_writer_args(&prog, args, ambiguous, names);
            }
        }
    }
}

pub(super) fn written_targets(tokens: &[Token], commands: &[Vec<&Word>]) -> WrittenTargets {
    let mut ambiguous = false;
    let mut names = Vec::new();
    let mut expect_redirect = false;
    for token in tokens {
        match token {
            Token::Op {
                op: Op::Redirect, ..
            } => expect_redirect = true,
            Token::Open { .. } => {
                if expect_redirect {
                    ambiguous = true;
                }
                expect_redirect = false;
            }
            Token::Word(word) if expect_redirect => {
                expect_redirect = false;
                if word.computed || word.pattern {
                    ambiguous = true;
                } else {
                    names.push(normalised_file_name(&word.value));
                }
            }
            _ => expect_redirect = false,
        }
    }
    for words in commands {
        record_writer_targets(words, &mut ambiguous, &mut names);
    }
    WrittenTargets { ambiguous, names }
}

/// Whether the simple command `words` invokes an interpreter rather than a shell.
pub(super) fn is_interpreter_command(words: &[&Word]) -> bool {
    program_words(words).first().is_some_and(|program| {
        let name = program_name(program);
        let unversioned = name.trim_end_matches(|c: char| c.is_ascii_digit() || ".-".contains(c));
        name == "r" || INTERPRETERS.contains(&unversioned)
    })
}

fn is_code_loading_env_key(raw_key: &str) -> bool {
    let key = raw_key
        .strip_suffix('+')
        .unwrap_or(raw_key)
        .to_ascii_lowercase();
    key.contains("inspect")
        || CODE_LOADING_ENV_VARS.contains(&key.as_str())
        || key == "git_config"
        || (key.starts_with("git_config_") && key != "git_config_nosystem")
        || key.starts_with("npm_config_")
}

fn is_code_loading_assignment(word: &Word) -> bool {
    if !is_assignment(&word.value) {
        return false;
    }
    let raw_key = word.value.split_once('=').map_or("", |(k, _)| k);
    may_be_stdin(&word.value) || is_code_loading_env_key(raw_key)
}

fn env_flag_takes_value(v: &str) -> bool {
    if v.contains('=') {
        return false;
    }
    v.starts_with("--u")
        || v.starts_with("--a")
        || v.strip_prefix('-')
            .and_then(|s| s.strip_suffix('u'))
            .is_some_and(|prefix| prefix.bytes().all(|b| matches!(b, b'i' | b'0' | b'v')))
}

fn env_has_hook_flag(tail: &[&Word]) -> bool {
    // Inspect `env`'s own flags before any wrapped command (stops before
    // known command names so `env FOO=1 grep -C 3` / `sort -S 1k` stay clean).
    let mut skip_next = false;
    for arg in tail {
        if skip_next {
            skip_next = false;
            continue;
        }
        let aname = program_name(arg);
        if DATA_READERS.contains(&aname.as_str())
            || matches!(aname.as_str(), "git" | "npm")
            || LAUNCHERS.iter().any(|(l, _, _)| *l == aname)
        {
            break;
        }
        let v = arg.value.as_str();
        if v == "--" {
            break;
        }
        let short_sc = v.starts_with('-') && !v.starts_with("--") && v.contains(['S', 'C']);
        if v.starts_with("--s") || v.starts_with("--c") || short_sc {
            return true;
        }
        skip_next = env_flag_takes_value(v);
    }
    false
}

fn launcher_executes_hook(words: &[&Word]) -> bool {
    words.iter().enumerate().any(|(offset, word)| {
        if is_code_loading_assignment(word) {
            return true;
        }
        let wname = program_name(word);
        let tail = &words[offset + 1..];
        if wname == "env" {
            env_has_hook_flag(tail)
        } else {
            executes_hook_program(&wname, tail)
        }
    })
}

pub(super) fn executes_hook_words(words: &[&Word]) -> bool {
    let mut rest = words;
    while let Some((head, tail)) = rest.split_first() {
        let value = head.value.as_str();
        if is_assignment(value) {
            if is_code_loading_assignment(head) {
                return true;
            }
            rest = tail;
        } else if is_non_launcher_starter(value) {
            rest = tail;
        } else {
            break;
        }
    }
    let Some((first, args)) = rest.split_first() else {
        return false;
    };
    let name = program_name(first);
    if matches!(
        name.as_str(),
        "export" | "declare" | "typeset" | "local" | "readonly"
    ) {
        return args.iter().any(|w| {
            is_code_loading_assignment(w)
                || (!w.value.starts_with('-') && is_code_loading_env_key(&w.value))
        });
    }
    if LAUNCHERS.iter().any(|(l, _, _)| *l == name) {
        return launcher_executes_hook(rest);
    }
    executes_hook_program(&name, args)
}

fn git_executes_hook(args: &[&Word]) -> bool {
    let safe_first = args.first().is_some_and(|a| {
        DATA_SUBCOMMANDS
            .iter()
            .any(|(p, subs)| *p == "git" && subs.contains(&a.value.as_str()))
    });
    if !safe_first
        && args
            .iter()
            .any(|a| matches!(a.value.as_str(), "am" | "apply"))
    {
        return true;
    }
    args.iter().any(|arg| {
        let v = arg.value.as_str();
        let opt = v.split_once('=').map_or(v, |(k, _)| k).to_ascii_lowercase();
        let cfg_flag = matches!(
            opt.as_str(),
            "--config-env" | "--exec-path" | "--git-dir" | "--work-tree"
        );
        v == "-c"
            || (v.starts_with("-c") && v.contains('='))
            || v.starts_with("-C")
            || cfg_flag
            || opt.starts_with("--ext-d")
            || opt.starts_with("--textc")
    })
}

fn executes_hook_program(name: &str, args: &[&Word]) -> bool {
    if name == "git" && git_executes_hook(args) {
        return true;
    }
    if !DATA_READERS.contains(&name) && !matches!(name, "npm" | "git") {
        return false;
    }
    args.iter().any(|arg| {
        let value = arg.value.as_str();
        if !value.starts_with('-') {
            return false;
        }
        let opt = value
            .split_once('=')
            .map_or(value, |(k, _)| k)
            .to_ascii_lowercase();
        let npm_exec = name == "npm"
            && (value.starts_with("-C")
                || opt.starts_with("--scr")
                || opt == "--git"
                || opt.starts_with("--pref"));
        (name == "sort" && opt.starts_with("--co"))
            || npm_exec
            || (opt.len() >= 5 && READER_EXEC_FLAGS.iter().any(|f| f.starts_with(&opt)))
    })
}

pub(super) fn reader_rejects_args(
    name: &str,
    args: &[&Word],
    is_runner: impl Fn(&Word) -> bool,
) -> bool {
    args.iter().any(|arg| {
        let computed_flag = matches!(name, "sort" | "npm" | "git")
            && arg.computed
            && (arg.value.is_empty() || arg.value.starts_with('-'));
        computed_flag || (arg.value.starts_with('-') && is_runner(arg))
    })
}

pub(super) fn python_module_is_data(tool: &str, moved: bool, writes: &WrittenTargets) -> bool {
    if moved || writes.ambiguous || !PYTHON_DATA_MODULES.contains(&tool) {
        return false;
    }
    let root = tool.split('.').next().unwrap_or(tool);
    let module_file = format!("{root}.py");
    !writes
        .names
        .iter()
        .any(|w| w == &module_file || w == "__init__.py" || w == "__main__.py")
}
