// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Turns OpenClaw off in shell start-up files for `claw cleanup`.

use std::path::{Path, PathBuf};

/// Goes before a line to turn it off. `:` does nothing, so a block that loses its only command
/// still parses.
const OFF: &str = ": # ";

/// The shell configs in `homes` that use OpenClaw.
pub(super) fn find_openclaw_shell_refs(homes: &[PathBuf]) -> Vec<PathBuf> {
    let names = [".bashrc", ".zshrc", ".profile", ".bash_profile"];
    homes
        .iter()
        .flat_map(|home| names.map(|name| home.join(name)))
        .filter(|path| {
            std::fs::read_to_string(path).is_ok_and(|text| shell_lines(&text).any(uses_openclaw))
        })
        .collect()
}

/// A line inside a quoted string can look like a comment or a standalone command.
fn shell_lines(text: &str) -> impl Iterator<Item = (&str, bool)> {
    let mut quote = None;
    // A here-document can contain arbitrary command-looking text. Leave it for manual review.
    let mut heredoc = None;
    text.split_inclusive('\n').map(move |line| {
        if let Some((end, tabs)) = heredoc {
            let body = line.trim_end_matches(['\n', '\r']);
            let body = if tabs {
                body.trim_start_matches('\t')
            } else {
                body
            };
            if Some(body) == end {
                heredoc = None;
            }
            return (line, true);
        }
        let inside = quote.is_some();
        let mut chars = line.chars();
        let mut word_start = true;
        while let Some(ch) = chars.next() {
            match ch {
                '#' if word_start && quote.is_none() => break,
                '<' if quote.is_none() && chars.as_str().starts_with('<') => {
                    chars.next();
                    let tail = chars.as_str();
                    if tail.starts_with('<') {
                        chars.next();
                    } else if !(line[..line.len() - tail.len()].contains("((")
                        && tail.contains("))"))
                    {
                        let marker = tail.strip_prefix('-').unwrap_or(tail).trim_start();
                        let word = marker.split_whitespace().next().unwrap_or("");
                        // An ambiguous terminator or a second here-document needs manual review.
                        let end = match word.chars().next() {
                            Some(q @ ('\'' | '"')) => word[1..].strip_suffix(q),
                            _ => Some(word),
                        };
                        heredoc = Some((
                            end.filter(|_| !marker.contains("<<")),
                            tail.starts_with('-'),
                        ));
                        return (line, true);
                    }
                }
                '\\' if quote != Some('\'') => {
                    chars.next();
                }
                _ if quote == Some(ch) => quote = None,
                '\'' | '"' | '`' if quote.is_none() => quote = Some(ch),
                _ => {}
            }
            word_start = ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | '(' | ')');
        }
        (line, inside || quote.is_some())
    })
}

/// Exclude whole-line comments and previously disabled commands outside quoted strings.
fn uses_openclaw((line, quoted): (&str, bool)) -> bool {
    let line = line.trim_start().to_ascii_lowercase();
    (quoted || !(line.starts_with('#') || line.starts_with(OFF)))
        && (line.contains("openclaw") || line.contains("clawdbot"))
}

/// Whether `line` is one whole command, so the lines around it work without it.
fn stands_alone(previous: &str, line: &str) -> bool {
    let line = line.trim();
    let count = |mark: char| line.matches(mark).count();
    let continues = |line: &str| line.ends_with(['\\', '|', '&']);
    let mut words = line.split_whitespace();
    let single = match words.next() {
        Some("alias" | "export") => words.count() == 1,
        Some("." | "eval" | "source" | "openclaw" | "clawdbot") => true,
        _ => false,
    };
    single
        && !line.contains("PATH=")
        && !line.contains("PATH+=")
        && !line.contains(['#', ';', '&', '|', '<', '>'])
        && !continues(line)
        && !continues(previous.trim_end())
        && ['"', '\'', '`'].iter().all(|quote| count(*quote) % 2 == 0)
        && count('(') == count(')')
        && count('{') == count('}')
}

/// `text` with each OpenClaw line that stands alone turned off, and the numbers of the others.
fn turn_off_openclaw(text: &str) -> (String, Vec<usize>) {
    let (mut out, mut left, mut previous) = (String::with_capacity(text.len()), Vec::new(), "");
    for (index, (line, quoted)) in shell_lines(text).enumerate() {
        let mut rest = line;
        if uses_openclaw((line, quoted)) {
            if !quoted && stands_alone(previous, line) {
                rest = line.trim_start();
                out.push_str(&line[..line.len() - rest.len()]);
                out.push_str(OFF);
            } else {
                left.push(index + 1);
            }
        }
        out.push_str(rest);
        previous = line;
    }
    (out, left)
}

/// Turns OpenClaw off in `path`, keeping a copy of what it held. Gives that copy, if anything
/// changed, and the numbers of the lines left for the user.
fn clean_file(path: &Path) -> Result<(Option<PathBuf>, Vec<usize>), String> {
    let text = std::fs::read_to_string(path).map_err(|err| err.to_string())?;
    let (cleaned, left) = turn_off_openclaw(&text);
    if cleaned == text {
        return Ok((None, left));
    }
    let copy = save_shell_file(path, &cleaned)?;
    Ok((Some(copy), left))
}

fn save_shell_file(path: &Path, cleaned: &str) -> Result<PathBuf, String> {
    let copy = crate::agent_import::back_up(path)?.ok_or("file disappeared before backup")?;
    hermes_config::atomic_write_bytes(path, cleaned.as_bytes()).map_err(|err| err.to_string())?;
    Ok(copy)
}

pub(super) fn clean_openclaw_shell_refs(
    affected_shells: &[PathBuf],
) -> Result<(), hermes_core::AgentError> {
    for path in affected_shells {
        let shown = path.display();
        let (copy, left) = clean_file(path).map_err(|err| {
            hermes_core::AgentError::Io(format!("Failed to clean {shown}: {err}"))
        })?;
        if let Some(copy) = copy {
            println!("  ✓ Cleaned {shown}. The original is {}", copy.display());
        }
        for line in left {
            println!("  ! {shown}:{line} mentions OpenClaw. Check it manually.");
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "openclaw_shell_tests.rs"]
mod tests;
