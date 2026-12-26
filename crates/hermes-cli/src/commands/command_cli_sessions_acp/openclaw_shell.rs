//! Turns OpenClaw off in shell start-up files for `claw cleanup`.

use std::path::{Path, PathBuf};

/// Goes before a line to turn it off. `:` does nothing, so a block that loses its only command
/// still parses.
const OFF: &str = ": # ";

/// Commands that fill a line of their own in a start-up file.
const WHOLE_LINE_COMMANDS: [&str; 5] = [".", "alias", "eval", "export", "source"];

/// The shell configs in `homes` that use OpenClaw.
pub(super) fn find_openclaw_shell_refs(homes: &[PathBuf]) -> Vec<PathBuf> {
    let names = [".bashrc", ".zshrc", ".profile", ".bash_profile"];
    homes
        .iter()
        .flat_map(|home| names.map(|name| home.join(name)))
        .filter(|path| {
            std::fs::read_to_string(path).is_ok_and(|text| text.lines().any(uses_openclaw))
        })
        .collect()
}

/// Whether `line` names OpenClaw outside a comment; a line turned off earlier is one.
fn uses_openclaw(line: &str) -> bool {
    let line = line.trim_start().to_lowercase();
    !line.starts_with('#')
        && !line.starts_with(OFF)
        && (line.contains("openclaw") || line.contains("clawdbot"))
}

/// Whether `line` is one whole command, so the lines around it work without it.
fn stands_alone(previous: &str, line: &str) -> bool {
    let line = line.trim();
    let count = |mark: char| line.matches(mark).count();
    let continues = |line: &str| line.ends_with(['\\', '|', '&']);
    let command = line.split_whitespace().next().unwrap_or_default();
    WHOLE_LINE_COMMANDS.contains(&command)
        && !line.contains("PATH=")
        && !line.contains(';')
        && !line.contains("<<")
        && !continues(line)
        && !continues(previous.trim_end())
        && ['"', '\'', '`'].iter().all(|quote| count(*quote) % 2 == 0)
        && count('(') == count(')')
        && count('{') == count('}')
}

/// `text` with each OpenClaw line that stands alone turned off, and the numbers of the others.
fn turn_off_openclaw(text: &str) -> (String, Vec<usize>) {
    let (mut out, mut left, mut previous) = (String::new(), Vec::new(), "");
    for (index, line) in text.split_inclusive('\n').enumerate() {
        let mut rest = line;
        if uses_openclaw(line) {
            if stands_alone(previous, line) {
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
    let copy = crate::agent_import::back_up(path)?;
    hermes_config::atomic_write_bytes(path, cleaned.as_bytes()).map_err(|err| err.to_string())?;
    Ok((copy, left))
}

pub(super) fn clean_openclaw_shell_refs(affected_shells: &[PathBuf]) {
    for path in affected_shells {
        let shown = path.display();
        match clean_file(path) {
            Ok((copy, left)) => {
                if let Some(copy) = copy {
                    println!("  ✓ Cleaned {shown}; the original is {}", copy.display());
                }
                for line in left {
                    println!("  ! {shown}:{line} still uses OpenClaw; edit it yourself");
                }
            }
            Err(err) => println!("  ✗ Failed to clean {shown}: {err}"),
        }
    }
}

#[cfg(test)]
#[path = "openclaw_shell_tests.rs"]
mod tests;
