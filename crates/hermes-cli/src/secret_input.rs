//! Reads an API key, token or password without showing it on screen.

#[cfg(windows)]
mod windows;

use std::io::{self, Write};

#[cfg(windows)]
use windows::hide_typing;

/// Reads one line of standard input, trimmed. At a terminal, what is typed stays
/// hidden and only its length is shown.
pub fn read_secret_line() -> io::Result<String> {
    let show_typing = hide_typing();
    if show_typing.is_some() {
        print!("(hidden) ");
        io::stdout().flush()?;
    }
    let mut line = String::new();
    let read = io::stdin().read_line(&mut line);
    let secret = line.trim();
    if let Some(show_typing) = show_typing {
        show_typing();
        match secret.chars().count() {
            0 => println!(),
            count => println!("{count} characters read"),
        }
    }
    read.map(|_| secret.to_string())
}

/// Hides typing at a terminal and returns what shows it again, or `None` when
/// standard input is not a terminal.
#[cfg(unix)]
fn hide_typing() -> Option<impl FnOnce()> {
    use rustix::termios::{tcgetattr, tcsetattr, LocalModes, OptionalActions};

    let shown = tcgetattr(io::stdin()).ok()?;
    let mut hidden = shown.clone();
    hidden.local_modes.remove(LocalModes::ECHO);
    tcsetattr(io::stdin(), OptionalActions::Now, &hidden).ok()?;
    Some(move || {
        let _ = tcsetattr(io::stdin(), OptionalActions::Now, &shown);
    })
}
