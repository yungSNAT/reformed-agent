// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Whole-input and history-replay checks for shell and interpreter stdin.

use super::super::lexer::{complete_tokens, tokens, Op, Token, Word};
use super::hooks::program_words;
use super::simple_commands;
use super::StdinUse;

/// Whether a shell may run an earlier command in place of `input`: bash would expand a `!` outside
/// single quotes or a leading `^`, or `fc`, `r` in zsh and ksh, is a command.
pub(crate) fn replays_history(input: &str) -> bool {
    let decoded = complete_tokens(input, false);
    if decoded.is_none() && (input.contains("$'") || input.contains("eval")) {
        return true;
    }
    let tokens = decoded.unwrap_or_else(|| tokens(input));
    let is_replay = |word: &&Word| {
        word.value
            .split(|c: char| c.is_whitespace() || ";|&()`{}<>".contains(c))
            .any(|part| {
                let clean = part.replace(['\'', '"', '\\'], "");
                matches!(clean.as_str(), "fc" | "r")
            })
    };
    let runs_replay = simple_commands(&tokens)
        .iter()
        .any(|words| match program_words(words) {
            [program, args @ ..] if program.value == "eval" => {
                args.iter().any(|w| w.computed || is_replay(w))
            }
            words => words.first().is_some_and(is_replay),
        });
    let text = input.strip_prefix("#!/").unwrap_or(input);
    // A quote left open by a comment or a here-document hides nothing on the next line.
    runs_replay
        || std::iter::once(text)
            .chain(text.lines())
            .any(expands_history)
}

/// Whether bash expands history in `text`, read from outside any quote.
fn expands_history(text: &str) -> bool {
    let mut quote = None;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' if quote != Some('\'') => {
                chars.next();
            }
            '\'' | '"' if quote == Some(c) => quote = None,
            '\'' | '"' if quote.is_none() => quote = Some(c),
            '!' if quote != Some('\'') => {
                let prefix = &text[..at];
                let param_prefix = prefix
                    .strip_suffix("${")
                    .or_else(|| prefix.strip_suffix('$'));
                let is_parameter = param_prefix.is_some_and(|before| {
                    let bs = before.bytes().rev().take_while(|&b| b == b'\\').count();
                    bs % 2 == 0 && !before.ends_with('$')
                });
                let is_literal = chars.peek().is_none_or(|(_, next)| {
                    next.is_whitespace() || *next == '=' || (*next == '"' && quote == Some('"'))
                });
                if !is_parameter && !is_literal {
                    return true;
                }
            }
            _ => {}
        }
    }
    text.starts_with('^')
}

/// Whether a command that puts `input` to `input_use` has whole lines to run, so that what it runs
/// does not depend on input sent later. For a POSIX shell no quote, here-document, parenthesis,
/// pipe or compound command may stay open either. Control characters other than a newline are never
/// whole: a terminal's line editor acts on them, so the line that runs is not the text sent.
pub(crate) fn is_whole_input(input: &str, input_use: StdinUse) -> bool {
    let body = input.trim_end_matches('\n');
    if body.len() == input.len() || body.chars().any(|c| c.is_control() && c != '\n') {
        return false;
    }
    match input_use {
        StdinUse::WindowsShell => !body.ends_with(['^', '`']),
        StdinUse::Shell => !body.ends_with('\\') && leaves_a_shell_at_a_new_command(body),
        StdinUse::Data | StdinUse::Script | StdinUse::MaybeShell => !body.ends_with('\\'),
    }
}

/// Whether a word on the line after `body` is the first of a command of its own, outside any
/// compound command, in a reading the lexer is sure of.
fn leaves_a_shell_at_a_new_command(body: &str) -> bool {
    let probe = format!("{body}\n:");
    let tokens = tokens(&probe);
    let Some((Token::Word(last), before)) = tokens.split_last() else {
        return false;
    };
    let ended = matches!(
        before.last(),
        None | Some(
            Token::Close
                | Token::Op {
                    op: Op::Terminator,
                    ..
                }
        )
    );
    ended
        && last.start == body.len() + 1
        && !before.iter().any(|token| matches!(token, Token::Opaque))
        && closes_every_compound_command(before)
}

/// Whether `tokens` closes exactly the compound commands (`if`, `{`) it opens.
fn closes_every_compound_command(tokens: &[Token]) -> bool {
    let mut open = 0_usize;
    let mut at_command = true;
    let mut after_coproc = false;
    for token in tokens {
        let word = match token {
            Token::Word(word) => word,
            Token::Op {
                op: Op::Redirect | Op::HereDoc | Op::HereString,
                ..
            } => {
                at_command = false;
                after_coproc = false;
                continue;
            }
            _ => {
                at_command = true;
                after_coproc = false;
                continue;
            }
        };
        let reserved = if at_command && !word.quoted {
            word.value.as_str()
        } else {
            ""
        };
        match reserved {
            "if" | "for" | "while" | "until" | "case" | "select" | "{" => open += 1,
            "fi" | "done" | "esac" | "}" if open == 0 => return false,
            "fi" | "done" | "esac" | "}" => open -= 1,
            _ => {}
        }
        let named_coproc = after_coproc
            && !matches!(
                reserved,
                "if" | "for" | "while" | "until" | "case" | "select" | "{"
            )
            && !word.quoted;
        after_coproc = reserved == "coproc";
        at_command = named_coproc
            || matches!(
                reserved,
                "if" | "while"
                    | "until"
                    | "{"
                    | "then"
                    | "elif"
                    | "else"
                    | "do"
                    | "!"
                    | "time"
                    | "coproc"
            );
    }
    open == 0
}
