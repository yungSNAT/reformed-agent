//! Commands that the Docker, SSH and Singularity backends hand to a shell, and
//! file content sent to them on standard input instead.
//!
//! The quoted form is read the same way by a POSIX shell, which is what these
//! backends assume, and by zsh and fish.

#[cfg(any(test, feature = "docker", feature = "ssh", feature = "singularity"))]
mod bounded_output;
#[cfg(test)]
mod tests;

#[cfg(any(feature = "docker", feature = "ssh", feature = "singularity"))]
use hermes_core::AgentError;
#[cfg(any(test, feature = "docker", feature = "ssh", feature = "singularity"))]
use std::process::{Output, Stdio};
#[cfg(any(test, feature = "docker", feature = "ssh", feature = "singularity"))]
use tokio::process::Command;

/// Quotes `word` as one shell argument, as Python's `shlex.quote` does, with
/// three changes: `=` is quoted, as zsh expands a leading one; `%` is quoted,
/// as fish expands `%self`; and each backslash goes outside the quotes, as
/// fish reads `\'` and `\\` inside them.
pub(crate) fn quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@+:,./-".contains(c))
    {
        return word.to_owned();
    }
    let mut quoted = String::from("'");
    for c in word.chars() {
        match c {
            '\'' => quoted.push_str(r"'\''"),
            '\\' => quoted.push_str(r"'\\'"),
            _ => quoted.push(c),
        }
    }
    quoted.push('\'');
    quoted
}

/// Quotes a path. A leading `~` or `~/` stays outside the quotes, so the shell
/// still expands it to the home folder; `~user` stays literal. A path that
/// begins with `-` gains `./`, so no command reads it as an option.
pub(crate) fn quote_path(path: &str) -> String {
    if path == "~" {
        path.to_owned()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("~/{}", quote(rest))
    } else if path.starts_with('-') {
        quote(&format!("./{path}"))
    } else {
        quote(path)
    }
}

/// The command that prints the file at `path`, or at most `limit` of its lines
/// from line `offset` (counted from 0). A zero limit prints nothing.
#[cfg(any(test, feature = "docker", feature = "ssh", feature = "singularity"))]
pub(crate) fn read_command(path: &str, offset: Option<u64>, limit: Option<u64>) -> String {
    let path = quote_path(path);
    if offset.is_none() && limit.is_none() {
        return format!("cat {path}");
    }
    let start = offset.unwrap_or(0).saturating_add(1); // sed counts lines from 1
    match limit {
        // sed prints the first line of `'N,N-1p'`.
        Some(0) => ":".to_owned(),
        Some(limit) => format!(
            "sed -n '{start},{}p' {path}",
            start.saturating_add(limit - 1)
        ),
        None => format!("sed -n '{start},$p' {path}"),
    }
}

/// The POSIX `sh` script that writes its standard input, `len` bytes of it, to
/// `path`. For a new or regular file the bytes go to `content` in a private
/// (mode 700) staging directory `<path>.hermes-tmp.<pid>` beside `path` and are
/// renamed over it only once all `len` have arrived, so a cut connection leaves
/// `path` as it was. `cp -p` gives `content` the mode of the file it replaces
/// (and, as root, its owner) at the cost of one extra read of that file, as
/// POSIX `sh` has no other way to copy a mode. When the rename fails, as over a
/// single-file bind mount, the verified bytes are copied into `path` instead.
/// A target that is not a regular file, such as `/dev/null` or a FIFO, is
/// written in place without the length check. When the staging directory
/// cannot be made (a read-only folder, a name near NAME_MAX, an existing
/// `<path>.hermes-tmp.<pid>`) or the copy into it fails (an unreadable target,
/// a full disk), the write fails and leaves `path` as it was. The staging directory is removed when the script stops short,
/// unless the shell itself is killed (SIGKILL).
#[cfg(any(
    all(unix, test),
    feature = "docker",
    feature = "ssh",
    feature = "singularity"
))]
pub(crate) fn write_command(path: &str, len: usize) -> String {
    let path = quote_path(path);
    [
        format!("if [ -e {path} ] && [ ! -f {path} ]; then exec cat > {path}; fi"),
        format!("stage={path}.hermes-tmp.$$"),
        "t= stopped=".to_owned(),
        r#"cleanup() { [ -n "$t" ] || return 0; rm -f -- "$t"; rmdir -- "$stage"; }"#.to_owned(),
        "trap cleanup EXIT".to_owned(),
        // Defer cancellation until the shell knows whether it owns the directory.
        "trap 'stopped=1' HUP INT TERM PIPE".to_owned(),
        r#"if ! (trap '' HUP INT TERM PIPE; mkdir -m 700 -- "$stage"); then
    if [ -e "$stage" ] || [ -L "$stage" ]; then echo "$stage already exists" >&2; fi
    echo "cannot make $stage, so nothing was written" >&2
    exit 1
fi"#
        .to_owned(),
        "t=$stage/content".to_owned(),
        "trap 'exit 1' HUP INT TERM PIPE".to_owned(),
        r#"[ -z "$stopped" ] || exit 1"#.to_owned(),
        format!(r#"if [ -e {path} ]; then cp -p -- {path} "$t" || exit; fi"#),
        r#"cat > "$t" || exit"#.to_owned(),
        format!(
            r#"[ $(($(wc -c < "$t"))) -eq {len} ] || {{ echo 'only part of the content arrived' >&2; exit 1; }}"#
        ),
        format!(r#"mv -f -- "$t" {path} 2>/dev/null || cat -- "$t" > {path}"#),
    ]
    .join("\n")
}

/// Runs `operation`, or fails with a timeout after `secs` seconds. Dropping
/// the operation kills its child only if the caller made it `kill_on_drop`.
#[cfg(any(feature = "docker", feature = "ssh", feature = "singularity"))]
pub(crate) async fn bounded<T>(
    secs: u64,
    what: &str,
    operation: impl std::future::Future<Output = Result<T, AgentError>>,
) -> Result<T, AgentError> {
    tokio::time::timeout(std::time::Duration::from_secs(secs), operation)
        .await
        .unwrap_or_else(|_| {
            Err(AgentError::Timeout(format!(
                "{what} timed out after {secs} seconds"
            )))
        })
}

/// Runs `command` with `content` on its standard input, so no shell parses the
/// content, and waits for it to exit while bounding captured stdout and stderr.
/// A failed write is an error only when the command still exits 0; otherwise
/// its exit status and stderr say why.
#[cfg(any(test, feature = "docker", feature = "ssh", feature = "singularity"))]
pub(crate) async fn output_with_stdin(
    command: &mut Command,
    content: &[u8],
) -> std::io::Result<Output> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = {
        #[cfg(unix)]
        let _spawn_guard = crate::local::process_tree::read_fd_allocation_guard();
        command.spawn()?
    };
    bounded_output::collect_bounded_output(
        &mut child,
        content,
        bounded_output::MAX_SHELL_STREAM_BYTES,
    )
    .await
}
