// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Copies text to the user's clipboard. Over SSH this computer's clipboard is
//! not theirs, so the text goes to their terminal, which sets its own (OSC 52).

use std::io::{IsTerminal as _, Write};
use std::process::{Command, Stdio};

use base64::Engine as _;

#[derive(Debug, PartialEq)]
pub(crate) enum Copied {
    Clipboard,
    /// Sent to the terminal, which gives no answer.
    Terminal,
}

pub(crate) fn copy(text: &str) -> Result<Copied, String> {
    let mut stdout = std::io::stdout();
    let env = |key: &str| std::env::var(key).ok();
    if uses_terminal(stdout.is_terminal(), env) {
        let tmux = env("TMUX").map(|_| {
            let mut command = Command::new("tmux");
            command.args(["load-buffer", "-w", "-"]);
            command
        });
        return send(text, tmux, &mut stdout).map_err(|err| err.to_string());
    }
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text))
        .map(|()| Copied::Clipboard)
        .map_err(|err| err.to_string())
}

/// Output that is not a terminal, such as a file, cannot set a clipboard.
fn uses_terminal(is_terminal: bool, env: impl Fn(&str) -> Option<String>) -> bool {
    is_terminal && over_ssh(env)
}

pub(crate) fn report(outcome: Result<Copied, String>, chars: usize) -> String {
    match outcome {
        Ok(Copied::Clipboard) => format!("Copied latest assistant message ({chars} chars)."),
        Ok(Copied::Terminal) => format!(
            "Sent latest assistant message ({chars} chars) to your terminal's clipboard. \
             If it did not arrive, your terminal blocks this (OSC 52): copy it from the transcript."
        ),
        Err(err) => {
            format!("Clipboard unavailable ({err}). Copy directly from transcript as fallback.")
        }
    }
}

fn over_ssh(env: impl Fn(&str) -> Option<String>) -> bool {
    ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .into_iter()
        .any(|key| env(key).is_some_and(|value| !value.is_empty()))
}

/// By default tmux drops the sequence when a program inside it sends one, but
/// sends its own for `load-buffer -w` (3.2 and later).
fn send(text: &str, tmux: Option<Command>, output: &mut impl Write) -> std::io::Result<Copied> {
    if !tmux.is_some_and(|command| feed(command, text)) {
        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
        write!(output, "\x1b]52;c;{encoded}\x07")?;
        output.flush()?;
    }
    Ok(Copied::Terminal)
}

/// Gives `text` to `command` as input and returns whether it succeeded.
fn feed(mut command: Command, text: &str) -> bool {
    let started = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    started.is_ok_and(|mut child| {
        let mut input = child.stdin.take();
        let written = input
            .as_mut()
            .is_some_and(|input| input.write_all(text.as_bytes()).is_ok());
        drop(input);
        child.wait().is_ok_and(|status| status.success()) && written
    })
}

#[cfg(test)]
#[path = "terminal_clipboard_tests.rs"]
mod tests;
