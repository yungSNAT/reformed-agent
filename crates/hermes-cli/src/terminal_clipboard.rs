// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Copies text to the user's clipboard. Over SSH this computer's clipboard is
//! not theirs, so the text goes to their terminal, which sets its own (OSC 52).

use std::io::{IsTerminal as _, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use base64::Engine as _;

/// How long tmux may take, in tries 10 ms apart, before the text goes to the
/// terminal instead.
const TMUX_TRIES: u32 = 200;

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
        return send(text, tmux_command(env)?, &mut stdout).map_err(|err| err.to_string());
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
             If it did not arrive, your terminal or tmux blocks this (OSC 52): copy it from the transcript."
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
/// sends its own for `load-buffer -w` (3.2 and later). GNU screen drops it too
/// and has no such command.
fn tmux_command(env: impl Fn(&str) -> Option<String>) -> Result<Option<Command>, String> {
    let set = |key| env(key).is_some_and(|value| !value.is_empty());
    if set("TMUX") {
        let mut command = Command::new("tmux");
        command.args(["load-buffer", "-w", "-"]);
        return Ok(Some(command));
    }
    if set("STY") {
        return Err("GNU screen does not pass copies on to your terminal".to_string());
    }
    Ok(None)
}

/// Gives `text` to tmux, or to the terminal when there is no tmux or it fails.
fn send(text: &str, tmux: Option<Command>, output: &mut impl Write) -> std::io::Result<Copied> {
    if !tmux.is_some_and(|command| feed(command, text, TMUX_TRIES)) {
        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
        write!(output, "\x1b]52;c;{encoded}\x07")?;
        output.flush()?;
    }
    Ok(Copied::Terminal)
}

/// Gives `text` to `command` as input and returns whether it succeeded. The
/// interface waits for the answer, so the command is stopped if it is still
/// running after `tries` checks, 10 ms apart.
fn feed(mut command: Command, text: &str, tries: u32) -> bool {
    let started = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = started else {
        return false;
    };
    let input = child.stdin.take();
    let text = text.to_owned();
    // On its own thread, because a command that does not read would block it.
    let writer = std::thread::spawn(move || {
        input.is_some_and(|mut input| input.write_all(text.as_bytes()).is_ok())
    });
    for _ in 0..tries {
        if let Ok(Some(status)) = child.try_wait() {
            return status.success() && writer.join().unwrap_or(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

#[cfg(test)]
#[path = "terminal_clipboard_tests.rs"]
mod tests;
