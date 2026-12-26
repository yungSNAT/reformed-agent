// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Whether a command runs its stdin as code, and whether input to it is whole.
//!
//! It reads names, not behaviour. Stdin is data when every program in the
//! command is known to leave it alone: a plain data reader, or a shell or an
//! interpreter given a script file. An inline program (`python3 -c`) may run
//! its stdin in more ways than a list can hold, so it counts as code. Any other command that names a shell or
//! an interpreter, or holds a word computed at run time, counts as code, so a
//! missed form asks too often. A program that starts a shell of its own
//! accord, named nowhere in the command, is out of scope.

#[path = "stdin_code/hooks.rs"]
mod hooks;
#[path = "stdin_code/input.rs"]
mod input;
#[path = "stdin_code/tables.rs"]
mod tables;

pub(crate) use input::{is_whole_input, replays_history};

use super::is_assignment;
use super::lexer::{tokens, Frame, Op, Token, Word};
use hooks::{
    executes_hook_words, is_interpreter_command, may_be_stdin, normalised_file_name, program_name,
    program_words, python_module_is_data, reader_rejects_args, written_targets, WrittenTargets,
};
use tables::{
    names, DATA_READERS, DATA_SUBCOMMANDS, INTERACTIVE, INTERPRETER, PASSWORD_ON_STDIN,
    PASSWORD_READER, PYTHONS, SCRIPT_RUNNERS, SHELL, SHELL_PROGRAMS, TERMINAL_PASSWORD_READER,
    WINDOWS_SHELL,
};

fn has_flag_expansion(command: &str) -> bool {
    command.contains("$'") || command.contains("$(") || command.contains('`')
}

/// Whether `command` holds a program that may read a password from its stdin, which is a terminal
/// or not.
pub(crate) fn reads_password(command: &str, from_terminal: bool) -> bool {
    names(&PASSWORD_READER, command)
        || (names(&TERMINAL_PASSWORD_READER, command)
            && (from_terminal
                || names(&PASSWORD_ON_STDIN, command)
                || command.contains('$')
                || command.contains('`')))
}

/// Whether a shell in `command` may be interactive although its stdin is not a terminal.
pub(crate) fn may_be_interactive(command: &str) -> bool {
    names(&INTERACTIVE, command) || (names(&SHELL, command) && has_flag_expansion(command))
}

/// Whether `text` names a shell or an interpreter.
fn names_a_runner(text: &str) -> bool {
    [&SHELL, &WINDOWS_SHELL, &INTERPRETER]
        .iter()
        .any(|pattern| names(pattern, text))
}

/// What a command does with its stdin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StdinUse {
    Data,
    /// An interpreter runs it as a program.
    Script,
    /// `cmd` or PowerShell runs it as commands.
    WindowsShell,
    /// Nothing names a shell, but a word known only at run time may be one.
    MaybeShell,
    /// A POSIX shell, or one that is not known, runs it as commands.
    Shell,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DataCheck {
    Data,
    Unknown,
    ExecutesHook,
}

/// What `command` does with its stdin; the strictest use of any program in it.
pub(crate) fn stdin_use(command: &str) -> StdinUse {
    let tokens = tokens(command);
    if tokens.iter().any(|token| matches!(token, Token::Opaque)) {
        return StdinUse::Shell;
    }
    let commands = simple_commands(&tokens);
    let runs = |programs: &[&str]| {
        commands.iter().any(|words| {
            program_words(words)
                .first()
                .is_some_and(|program| programs.contains(&program_name(program).as_str()))
        })
    };
    let moved = runs(&["cd", "chdir", "pushd", "popd"]);
    let writes = written_targets(&tokens, &commands);
    let mut all_data = true;
    let mut non_interpreter_hook = false;
    for words in &commands {
        match check_stdin_data(command, words, moved, &writes) {
            DataCheck::Data => {}
            DataCheck::Unknown => all_data = false,
            DataCheck::ExecutesHook => {
                all_data = false;
                if !is_interpreter_command(words) {
                    non_interpreter_hook = true;
                }
            }
        }
    }
    if all_data {
        return StdinUse::Data;
    }
    let computed = tokens
        .iter()
        .any(|token| matches!(token, Token::Word(word) if word.computed || word.pattern));
    if names(&SHELL, command) || runs(SHELL_PROGRAMS) || non_interpreter_hook {
        StdinUse::Shell
    } else if computed {
        StdinUse::MaybeShell
    } else if names(&WINDOWS_SHELL, command) {
        StdinUse::WindowsShell
    } else if names(&INTERPRETER, command) || runs(&["r"]) {
        StdinUse::Script
    } else {
        StdinUse::Data
    }
}

/// The words of each simple command, without redirection targets and arithmetic.
fn simple_commands(tokens: &[Token]) -> Vec<Vec<&Word>> {
    let mut commands = Vec::new();
    let mut outer = Vec::new();
    let mut words = Vec::new();
    let mut target = false;
    let mut in_arithmetic = false;
    for token in tokens {
        match token {
            Token::Word(_) if target || in_arithmetic => target = false,
            Token::Word(word) => {
                if word.value == "{" && !word.quoted {
                    // A function's body starts after its name.
                    commands.push(std::mem::take(&mut words));
                }
                words.push(word);
            }
            Token::Op {
                op: Op::Pipe | Op::Terminator,
                ..
            } => {
                commands.push(std::mem::take(&mut words));
                target = false;
            }
            Token::Op { .. } => target = true,
            Token::Open { frame, arith, .. } => {
                if *frame == Frame::Subshell {
                    commands.push(std::mem::take(&mut words));
                }
                outer.push((std::mem::take(&mut words), target, in_arithmetic));
                (target, in_arithmetic) = (false, *arith);
            }
            Token::Close => {
                commands.push(std::mem::take(&mut words));
                (words, target, in_arithmetic) = outer.pop().unwrap_or_default();
            }
            Token::Body { .. } | Token::Opaque => {}
        }
    }
    commands.push(words);
    commands
}

fn check_stdin_data(
    command: &str,
    words: &[&Word],
    moved: bool,
    writes: &WrittenTargets,
) -> DataCheck {
    if executes_hook_words(words) {
        return DataCheck::ExecutesHook;
    }
    let is_runner = |word: &Word| names_a_runner(&command[word.start..word.end]);
    let program = program_words(words);
    let before = &words[..words.len() - program.len()];
    if before
        .iter()
        .any(|word| is_assignment(&word.value) && is_runner(word))
    {
        return DataCheck::Unknown;
    }
    let Some((program, args)) = program.split_first() else {
        return DataCheck::Data;
    };
    let name = program_name(program);
    let is_reader = DATA_READERS.contains(&name.as_str())
        || DATA_SUBCOMMANDS.iter().any(|(program, subcommands)| {
            *program == name
                && args
                    .first()
                    .is_some_and(|arg| subcommands.contains(&arg.value.as_str()))
        });
    if is_reader {
        return if reader_rejects_args(&name, args, is_runner) {
            DataCheck::Unknown
        } else {
            DataCheck::Data
        };
    }
    let unversioned = name.trim_end_matches(|c: char| c.is_ascii_digit() || ".-".contains(c));
    let Some(&(programs, flags, valued)) = SCRIPT_RUNNERS.iter().find(|(programs, ..)| {
        programs.contains(&name.as_str()) || programs.contains(&unversioned)
    }) else {
        return DataCheck::Unknown;
    };
    // `FOO=$BAR bash x.sh`
    if before.iter().any(|word| word.computed) {
        return DataCheck::Unknown;
    }
    if let (true, [module, tool, ..]) = (programs == PYTHONS, args) {
        if module.value == "-m" && python_module_is_data(&tool.value, moved, writes) {
            return DataCheck::Data;
        }
    }
    let is_script = |word: &Word| !moved && is_script_file(word, writes);
    if is_given_a_script(args, flags, valued, is_script) {
        DataCheck::Data
    } else {
        DataCheck::Unknown
    }
}

/// Whether a shell or an interpreter called with `args`, its options read as [`SCRIPT_RUNNERS`]
/// says, runs a script file and leaves stdin alone.
fn is_given_a_script(
    args: &[&Word],
    flags: &str,
    valued: &str,
    is_script: impl Fn(&Word) -> bool,
) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg.computed {
            return false;
        }
        let Some(letters) = arg.value.strip_prefix('-') else {
            return is_script(arg);
        };
        if letters.starts_with('-') {
            let known = ["-", "-login", "-norc", "-noprofile", "-posix"].contains(&letters);
            let node_heap = letters
                .strip_prefix("-max-old-space-size=")
                .is_some_and(|value| {
                    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
                });
            if known || node_heap {
                continue;
            }
            return false;
        }
        let Some((at, letter)) = letters.char_indices().find(|(_, c)| !flags.contains(*c)) else {
            // Flags alone, or `-`, which is stdin.
            if letters.is_empty() {
                return false;
            }
            continue;
        };
        let attached = &letters[at + letter.len_utf8()..];
        let (value, computed) = if attached.is_empty() {
            let Some(next) = args.next() else {
                return false;
            };
            (next.value.as_str(), next.computed)
        } else {
            (attached, false)
        };
        if !valued.contains(letter)
            || computed
            || value.starts_with('-')
            || may_be_stdin(value)
            // zsh's `-o shin_stdin` reads stdin after the script.
            || (letter == 'o' && value != "pipefail")
        {
            return false;
        }
    }
    false
}

/// Whether `word` is a script file that cannot be stdin.
fn is_script_file(word: &Word, writes: &WrittenTargets) -> bool {
    let value = word.value.to_ascii_lowercase();
    let name = normalised_file_name(&value);
    let win_con = name == "con"
        || name.starts_with("con.")
        || name.starts_with("con:")
        || name == "conin$"
        || name.starts_with("conin$.")
        || name.starts_with("conin$:");
    // `cat > x.sh; bash x.sh` runs its stdin.
    let is_written = writes.ambiguous || writes.names.iter().any(|written| written == &name);
    !word.computed
        && !word.pattern
        && value.starts_with(|c: char| c.is_ascii_alphanumeric() || "./_~".contains(c))
        && !value.contains(';')
        && !may_be_stdin(&value)
        // In `/dev` and `/proc/self/fd`: `pts/0`, `0` and `tty`. On Windows: `con`/`conin$`.
        && !name.chars().all(|c| c.is_ascii_digit())
        && !name.starts_with("tty")
        && !win_con
        && !is_written
}

#[cfg(test)]
#[path = "stdin_code_cases_tests.rs"]
mod cases_tests;
#[cfg(test)]
#[path = "stdin_code_tests.rs"]
mod tests;
