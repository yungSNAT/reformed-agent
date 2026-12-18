//! Gateway lifecycle guard for cron job creation.
//!
//! A cron job that restarts or stops the gateway from inside the gateway (`hermes gateway
//! restart`, `launchctl kickstart …gateway`, `systemctl restart hermes-gateway`) kills the
//! process, the supervisor revives it and the job runs again: a SIGTERM-respawn loop.
//! [`CronScheduler::create_job`](crate::CronScheduler::create_job) refuses such jobs, including
//! through the scripts a job runs. Patterns are anchored on concrete command names, so prose
//! cannot trip them.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use hermes_core::runtime_lifecycle::estop::{EstopMarker, EstopState, EstopStatus};
use regex::Regex;

use crate::job::CronJob;
use crate::scheduler::CronError;

mod kill;
mod shell;
mod walk;

use kill::contains_gateway_image_kill;
use shell::{
    command_segments, command_token_index, contains_launchctl_submit_command, executable_name,
    executed_command_index, expand_candidate_path, physical_lines, shlex_tokens, split_segments,
};
use walk::{
    is_device_path, on_cloud_path, read_script, Budget, Limits, ScriptRead, Walk, DEFAULT_LIMITS,
};

/// The gateway's service labels and unit names: upstream's `hermes-gateway` / `ai.hermes.gateway`,
/// and this fork's launchd labels.
const GATEWAY_LABEL: &str = r"\b(?:hermes[.\-]?gateway|reformed[.\-]?gateway|reformed_agent\.gateway|hermes_agent_ultra\.gateway)";

/// Option tokens, each with an optional non-option value (`--profile w`, `--profile "w"`). A quoted
/// phrase is one argument, never a value followed by more words.
const CLI_OPTIONS: &str = r#"(?:\s+-\S+(?:\s+(?:"[^"\s]*"|'[^'\s]*'|[^\s\-"']\S*))?)*"#;

/// The gateway CLI, with the Windows launcher suffixes that are the same command.
const CLI_NAME: &str = r"(?:hermes-agent-ultra|hermes|reformed)(?:\.(?:exe|cmd|bat|com|ps1))?";

/// A whole command segment that runs the CLI's stop, restart or uninstall, read with the executable
/// by its file name (`/usr/local/bin/reformed gateway restart`). The whole segment must match, so
/// a path naming the words (`~/src/reformed gateway restart notes`) is not a command.
static GATEWAY_CLI_RUN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)^{CLI_NAME}{CLI_OPTIONS}\s+gateway{CLI_OPTIONS}\s+(?:restart|stop|uninstall){CLI_OPTIONS}$"
    ))
    .expect("valid regex")
});

/// Command shapes that stop or restart the gateway. `start` is left out of the CLI branch: starting
/// from inside a gateway is harmless. The CLI name must sit in command position, not inside a path
/// or word (`/docs/hermes gateway restart-notes.md`); Windows launcher suffixes are the same command.
/// The CLI parser takes options anywhere, so option tokens (`-v`, `--all`, `--profile w`,
/// `--profile=w`) may sit on either side of `gateway`.
static LIFECYCLE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)(?:(?:^|[^/\w.\-]){CLI_NAME}{CLI_OPTIONS}\s+gateway{CLI_OPTIONS}\s+(?:restart|stop|uninstall)\b)|(?:launchctl\s+(?:kickstart|unload|load|stop|restart|submit|bootstrap|bootout|remove|disable)\b[^\n]*{GATEWAY_LABEL})|(?:systemctl\s+(?:-\S+\s+)*(?:restart|stop|start)\b[^\n]*{GATEWAY_LABEL})|(?:\b(?:p?kill|taskkill|stop-process)\b[^\n]*\b(?:hermes|reformed)\b[^\n]*\bgateway)|(?:\b(?:p?kill|taskkill|stop-process)\b[^\n]*\bgateway\b[^\n]*\b(?:hermes|reformed))"
    ))
    .expect("valid regex")
});

/// `launchctl` verbs that act on an existing job, matched with the label anywhere in the text: a
/// loop can build the label in an earlier `;` segment.
static LAUNCHCTL_LIFECYCLE_VERBS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\blaunchctl\s+(?:kickstart|unload|load|stop|restart|bootout|kill|disable|remove)\b",
    )
    .expect("valid regex")
});
static GATEWAY_LABEL_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?i){GATEWAY_LABEL}\b")).expect("valid regex"));

/// A backslash-newline continuation, collapsed to a space as the shell does.
static SHELL_LINE_CONTINUATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\\\r?\n[ \t]*").expect("valid regex"));
/// Python argv-list punctuation (`subprocess.run(["launchctl", "bootout", …])`).
static ARGV_LIST_PUNCTUATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\[\],]+").expect("valid regex"));

/// Executables whose arguments are data (patterns, SQL, log filters) and cannot run them.
const DATA_SINK_EXECUTABLES: [&str; 9] = [
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "ag",
    "ack",
    "journalctl",
    "sqlite3",
    "psql",
];
/// Argument shapes that smuggle execution back into a data sink; any one disables masking.
const UNSAFE_DATA_ARG_MARKERS: [&str; 5] = ["`", "$(", "<(", ">(", "\\!"];
static DOT_COMMAND_ARGUMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\.[A-Za-z]").expect("valid regex"));
/// A data sink piped into a shell or interpreter can feed matched lines to execution.
static PIPE_TO_INTERPRETER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\|\s*&?\s*(?:sudo\s+)?(?:sh|bash|dash|ksh|zsh|xargs|eval|source)\b")
        .expect("valid regex")
});

const BLOCKED_MESSAGE: &str = "Blocked: cron job contains a gateway lifecycle command or persistent launchctl submit operation. This is blocked to prevent agent-driven SIGTERM-respawn loops under launchd/systemd supervision. Run `reformed gateway restart` from a shell outside the running gateway instead.";
const CLOUD_SCRIPT_MESSAGE: &str = "Blocked: the cron script lives on a cloud-synced path (iCloud Drive / ~/Library/CloudStorage). Opening an evicted FileProvider placeholder can hang the guard's preflight scan indefinitely, so it is refused without being read. Move the script to a local, non-cloud path (e.g. ~/.reformed-agent/scripts/) and recreate the job.";

fn segment_has_gateway_lifecycle(segment: &[String]) -> bool {
    // A quoted phrase is one argument: its words must not join the segment's other tokens.
    let words: Vec<String> = segment
        .iter()
        .map(|token| token.replace(char::is_whitespace, "_"))
        .collect();
    let joined = words.join(" ");
    let stripped = ARGV_LIST_PUNCTUATION.replace_all(&joined, " ");
    let by_path = executed_command_index(segment).is_some_and(|index| {
        let name = executable_name(&segment[index]);
        let command = format!("{name} {}", words[index + 1..].join(" "));
        GATEWAY_CLI_RUN.is_match(command.trim_end())
    });
    by_path
        || LIFECYCLE_PATTERN.is_match(&joined)
        || LIFECYCLE_PATTERN.is_match(&stripped)
        || segment
            .iter()
            .any(|token| token.contains(char::is_whitespace) && LIFECYCLE_PATTERN.is_match(token))
}

/// Whether `text` holds a gateway lifecycle command: the raw-text pattern, the same pattern on each
/// shell-tokenized segment (quotes and escapes resolved, so `kick"start"` is `kickstart`) and on
/// each quoted phrase alone (`eval "reformed gateway restart"`), with argv-list punctuation
/// stripped, the CLI run by path, the order-independent `launchctl` pass and killers aimed at the
/// gateway's own image.
fn contains_gateway_lifecycle_command(text: &str) -> bool {
    let normalized = SHELL_LINE_CONTINUATION.replace_all(text, " ");
    if LIFECYCLE_PATTERN.is_match(&normalized) {
        return true;
    }
    let tokenized = command_segments(&normalized)
        .iter()
        .any(|segment| segment_has_gateway_lifecycle(segment));
    tokenized
        || (LAUNCHCTL_LIFECYCLE_VERBS.is_match(&normalized)
            && GATEWAY_LABEL_PATTERN.is_match(&normalized))
        || contains_gateway_image_kill(&normalized)
}

fn is_safe_data_sink_segment(segment: &[String], index: usize) -> bool {
    DATA_SINK_EXECUTABLES.contains(&executable_name(&segment[index]))
        && !segment[index + 1..].iter().any(|argument| {
            DOT_COMMAND_ARGUMENT.is_match(argument)
                || UNSAFE_DATA_ARG_MARKERS.iter().any(|m| argument.contains(m))
        })
}

fn mask_line_data_sinks(line: &str) -> (String, bool) {
    let tokens = match shlex_tokens(line) {
        Ok(tokens) if !PIPE_TO_INTERPRETER.is_match(line) => tokens,
        _ => return (line.to_string(), false),
    };
    let mut changed = false;
    let mut rebuilt = Vec::new();
    for mut segment in split_segments(tokens, true) {
        if let Some(index) =
            command_token_index(&segment).filter(|&i| is_safe_data_sink_segment(&segment, i))
        {
            changed = true;
            for argument in &mut segment[index + 1..] {
                *argument = String::from("arg");
            }
        }
        rebuilt.extend(segment);
    }
    (rebuilt.join(" "), changed)
}

/// Replace a data sink's arguments with a placeholder, so a match that survives is a real command.
/// Fails closed: a line piped into a shell, an argument with an execution marker, or a line that
/// cannot be tokenized keeps its text. Masking can only allow what the plain scan blocks.
fn mask_data_sink_arguments(text: &str) -> String {
    let mut changed = false;
    let masked: Vec<String> = physical_lines(text)
        .into_iter()
        .map(|line| {
            let (out, line_changed) = mask_line_data_sinks(line);
            changed |= line_changed;
            out
        })
        .collect();
    if changed {
        masked.join("\n")
    } else {
        text.to_string()
    }
}

/// The lifecycle scan with matches inside data-sink arguments exempted: the cheap scan first, then
/// a re-scan with those arguments masked; only a surviving match blocks.
fn lifecycle_scan_with_data_exemption(text: &str) -> bool {
    contains_gateway_lifecycle_command(text) && {
        let normalized = SHELL_LINE_CONTINUATION.replace_all(text, " ");
        contains_gateway_lifecycle_command(&mask_data_sink_arguments(&normalized))
    }
}

/// Pure-string scans: the lifecycle pattern (data-exempted) and `launchctl submit`.
fn direct_scan(command: &str) -> bool {
    lifecycle_scan_with_data_exemption(command) || contains_launchctl_submit_command(command)
}

/// `(unsafe, refusal)` for `command` and every script it runs; `refusal` names a reason other than
/// a lifecycle command that the walk failed closed (budget, size, special file, cloud path).
fn scan_gateway_lifecycle(
    command: &str,
    cwd: Option<&Path>,
    home: &Path,
    limits: Limits,
) -> (bool, Option<String>) {
    let mut walk = Walk::new(Budget::new(limits), home);
    let unsafe_command = walk.scan(command, cwd, 0, true, false, false);
    (
        unsafe_command,
        walk.budget.refusal.filter(|_| unsafe_command),
    )
}

/// Refuse a job whose prompt or script stops or restarts the gateway. A script file is read and
/// joined to the prompt, so a command cannot slip through split across the two; inline script text
/// is joined as it is.
pub(crate) fn check_job(job: &CronJob) -> Result<(), CronError> {
    check_gateway_lifecycle(
        job.prompt.trim(),
        job.script.as_deref(),
        job.workdir.as_deref(),
        &hermes_config::hermes_home(),
        DEFAULT_LIMITS,
    )
    .map_err(CronError::InvalidJob)
}

struct ResolvedJobScript {
    text: String,
    python_script: bool,
    cwd: Option<PathBuf>,
    refusal: Option<String>,
}

fn resolve_job_script(
    script: &str,
    home: &Path,
    default_cwd: Option<PathBuf>,
) -> Result<ResolvedJobScript, String> {
    // Relative script paths live under `<home>/scripts/`, where the runner looks for them.
    // A device path is never probed: `exists` would open it.
    let path = expand_candidate_path(script)
        .map(|path| home.join("scripts").join(path))
        .filter(|path| is_device_path(path) || path.exists());
    let Some(path) = path else {
        return Ok(ResolvedJobScript {
            text: script.to_string(),
            python_script: false,
            cwd: default_cwd,
            refusal: None,
        });
    };
    if on_cloud_path(&path) {
        return Err(CLOUD_SCRIPT_MESSAGE.into());
    }
    let python_script = path.extension().is_some_and(|ext| ext == "py");
    let cwd = path.parent().map(Path::to_path_buf);
    let (text, refusal) = match read_script(&path, walk::MAX_REFERENCED_SCRIPT_BYTES, home) {
        ScriptRead::Text(text) => (text, None),
        ScriptRead::Nothing => (String::new(), None),
        ScriptRead::Unsafe(reason) | ScriptRead::Stalled(reason) => (String::new(), Some(reason)),
    };
    Ok(ResolvedJobScript {
        text,
        python_script,
        cwd,
        refusal,
    })
}

fn scan_python_lifecycle(combined: &str, limits: Limits) -> (bool, Option<String>) {
    // Python never runs through a shell, and the shell walk misreads its sources; the direct
    // scan still reads the whole text, under the same budget.
    let mut budget = Budget::new(limits);
    let unsafe_job = if budget.charge_text(combined, false) {
        lifecycle_scan_with_data_exemption(combined)
    } else {
        budget.exhausted("text", 0)
    };
    (unsafe_job, budget.refusal)
}

fn check_gateway_lifecycle(
    prompt: &str,
    script: Option<&str>,
    workdir: Option<&str>,
    home: &Path,
    limits: Limits,
) -> Result<(), String> {
    let mut combined = prompt.to_string();
    let mut python_script = false;
    let mut refusal = None;
    let mut cwd = workdir.map(PathBuf::from);
    if let Some(script) = script.map(str::trim).filter(|s| !s.is_empty()) {
        let resolved = resolve_job_script(script, home, cwd)?;
        python_script = resolved.python_script;
        cwd = resolved.cwd;
        refusal = resolved.refusal;
        if !resolved.text.is_empty() {
            combined = format!("{combined}\n{}", resolved.text);
        }
    }
    let (unsafe_job, refusal) = if refusal.is_some() {
        (true, refusal)
    } else if python_script {
        scan_python_lifecycle(&combined, limits)
    } else {
        scan_gateway_lifecycle(&combined, cwd.as_deref(), home, limits)
    };
    match (unsafe_job, refusal) {
        (false, _) => Ok(()),
        (true, Some(reason)) => Err(format!(
            "Blocked: the lifecycle guard could not scan this cron job or referenced script: {reason}. Nothing in the job is known to contain a gateway lifecycle command, but a script the job executes must be scannable (a regular text file under 1 MiB) before it can run."
        )),
        (true, None) => Err(BLOCKED_MESSAGE.into()),
    }
}

/// Dispatch decision produced by the fail-closed Emergency Stop (`estop`) cron gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CronDispatchGate {
    /// No emergency stop is active; due cron jobs may dispatch normally.
    Allow,
    /// Emergency stop is explicitly engaged; due cron jobs defer cleanly without running.
    DeferEngaged(EstopState),
    /// Emergency-stop marker is unreadable, symlinked, oversized, or corrupt; fail closed.
    DeferCorruptFailClosed { reason: String },
}

impl CronDispatchGate {
    /// Returns `true` only when due cron dispatch is explicitly allowed.
    #[must_use]
    pub(crate) const fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow)
    }

    /// Human-readable deferral message when ESTOP blocks dispatch.
    #[must_use]
    pub(crate) fn deferral_message(&self) -> Option<String> {
        match self {
            Self::Allow => None,
            Self::DeferEngaged(state) => Some(format!(
                "Deferred due cron dispatch: emergency stop engaged by '{}' at {}ms ({})",
                state.actor, state.engaged_at_ms, state.reason
            )),
            Self::DeferCorruptFailClosed { reason } => Some(format!(
                "Deferred due cron dispatch (fail-closed): corrupt or unsafe emergency stop marker ({reason})"
            )),
        }
    }

    /// Convert this gate decision into a scheduler error when ESTOP blocks dispatch.
    pub(crate) fn into_result(self) -> Result<(), CronError> {
        match self.deferral_message() {
            None => Ok(()),
            Some(msg) => Err(CronError::Scheduler(msg)),
        }
    }
}

fn gate_from_estop_status(status: EstopStatus) -> CronDispatchGate {
    match status {
        EstopStatus::Clear => CronDispatchGate::Allow,
        EstopStatus::Engaged(state) => CronDispatchGate::DeferEngaged(state),
        EstopStatus::CorruptFailClosed { reason } => {
            CronDispatchGate::DeferCorruptFailClosed { reason }
        }
    }
}

/// Check `<hermes_home>/estop.json` before dispatching due cron jobs.
#[must_use]
pub(crate) fn check_dispatch_estop(hermes_home: &Path) -> CronDispatchGate {
    gate_from_estop_status(EstopMarker::for_hermes_home(hermes_home).status())
}

/// Async fail-closed ESTOP check executed on Tokio's blocking pool (zero blocking I/O on executor).
pub(crate) async fn check_dispatch_estop_async(hermes_home: PathBuf) -> CronDispatchGate {
    gate_from_estop_status(
        EstopMarker::for_hermes_home(hermes_home)
            .status_async()
            .await,
    )
}

/// Convenience result-returning ESTOP gate for callers that surface deferral as [`CronError`].
pub(crate) fn check_dispatch_allowed(hermes_home: &Path) -> Result<(), CronError> {
    check_dispatch_estop(hermes_home).into_result()
}

/// Check the configured default `HERMES_HOME` emergency-stop marker for due cron dispatch.
#[must_use]
pub(crate) fn check_default_dispatch_estop() -> CronDispatchGate {
    check_dispatch_estop(&hermes_config::hermes_home())
}

#[cfg(test)]
#[path = "lifecycle_guard/estop_tests.rs"]
mod estop_tests;

#[cfg(test)]
#[path = "lifecycle_guard/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "lifecycle_guard/walk_tests.rs"]
mod walk_tests;

#[cfg(test)]
#[path = "lifecycle_guard/job_tests.rs"]
mod job_tests;

#[cfg(test)]
#[path = "lifecycle_guard/walk_limit_tests.rs"]
mod walk_limit_tests;

#[cfg(test)]
#[path = "lifecycle_guard/edge_tests.rs"]
mod edge_tests;
