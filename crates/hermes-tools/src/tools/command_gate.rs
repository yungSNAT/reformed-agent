// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The approval step for text the model gives a shell or an interpreter: a `terminal` command and
//! its stdin, and `process` input.

use hermes_core::authority::ExecutionAuthority;
use hermes_core::ToolError;
use serde_json::{json, Value};

use crate::approval::{
    is_session_yolo_enabled, is_whole_input, local_yolo_requested, may_be_interactive,
    reads_password, replays_history, shell_readings, stdin_use, ApprovalDecision, ApprovalManager,
    StdinUse,
};
use crate::gateway_approval::GatewayApprovalBinding;

/// Text a shell or an interpreter is about to run.
pub(crate) struct GatedText {
    tool: &'static str,
    /// The command as logs and errors name it: without its stdin, which may be secret.
    command: String,
    /// What the command guard reads; the strictest decision holds.
    judged: Vec<Judged>,
    /// What the user is shown, with `command` holding merged display text when stdin runs as code.
    params: Value,
    /// Exact unmerged parameters bound to the pending approval request and one-shot grant.
    grant_params: Value,
    /// The stdin may be a password, so no approval request may show it.
    may_hold_password: bool,
}

impl GatedText {
    /// A `terminal` call: the command, and its stdin when the command runs that as code.
    pub(crate) fn terminal(command: &str, params: &Value) -> Result<Self, ToolError> {
        let mut text = Self {
            tool: "terminal",
            command: command.to_string(),
            judged: vec![Judged::Shell(command.to_string())],
            params: params.clone(),
            grant_params: params.clone(),
            may_hold_password: false,
        };
        let stdin = params.get("stdin_data").and_then(Value::as_str);
        if let Some(stdin) = stdin.filter(|stdin| !stdin.is_empty()) {
            let pty = params.get("pty").and_then(Value::as_bool) == Some(true);
            text.may_hold_password = reads_password(command, pty);
            let stdin_use = stdin_use(command);
            // Any other shell takes `!` and terminal control bytes literally.
            if stdin_use != StdinUse::Data && (pty || may_be_interactive(command)) {
                if stdin.chars().any(|c| c.is_control() && c != '\n') {
                    return Err(ToolError::ExecutionFailed(
                        "Input was not sent: interactive or PTY terminal stdin must not contain \
                         tab or other control characters besides newline."
                            .into(),
                    ));
                }
                refuse_history(stdin_use, stdin)?;
            }
            text.judged.extend(stdin_as_judged(stdin_use, stdin));
            if stdin_use != StdinUse::Data {
                if let Some(fields) = text.params.as_object_mut() {
                    fields.remove("stdin_data");
                    fields.insert("command".into(), with_stdin(command, stdin).into());
                    // The same text as a plain command is another call.
                    text.tool = "terminal with stdin";
                }
            }
        }
        Ok(text)
    }

    /// Input for a `process` session that runs `command`, if known, or `None` when the session
    /// reads it as data. Input is judged on its own, so it must be whole.
    pub(crate) fn process_input(
        command: Option<&str>,
        action: &str,
        session_id: &str,
        input: &str,
    ) -> Result<Option<Self>, ToolError> {
        let input_use = command.map_or(StdinUse::Shell, stdin_use);
        // Ctrl-C and Ctrl-D alone run nothing, as no earlier input is left unfinished.
        if input_use == StdinUse::Data || matches!(without_newline(input), "\u{3}" | "\u{4}") {
            return Ok(None);
        }
        if command.is_some() && !is_whole_input(input, input_use) {
            return Err(ToolError::ExecutionFailed(format!(
                "Input was not sent: session {session_id} runs a shell or an interpreter, which \
                 takes whole commands only. End the input with a newline (`submit` adds one), \
                 leave no quote, here-document or continued line open, and use no tab or other \
                 control character."
            )));
        }
        refuse_history(input_use, input)?;
        let command = command.unwrap_or("(unknown command)");
        Ok(Some(Self {
            tool: "process",
            command: command.to_string(),
            judged: stdin_as_judged(input_use, input),
            params: json!({
                "action": action,
                "session_id": session_id,
                "command": with_stdin(command, input),
            }),
            grant_params: json!({
                "action": action,
                "session_id": session_id,
                "command": command,
                "input": input,
            }),
            may_hold_password: reads_password(command, true),
        }))
    }
}

/// Refuses shell input that history expansion could turn into another command.
fn refuse_history(input_use: StdinUse, input: &str) -> Result<(), ToolError> {
    if input_use == StdinUse::Shell && replays_history(input) {
        return Err(ToolError::ExecutionFailed(
            "Input was not sent: a shell may replace `!`, a leading `^`, `fc` or `r` with an \
             earlier command. Write the command out, and put a literal `!` in single quotes."
                .into(),
        ));
    }
    Ok(())
}

/// `program` as the argument of `interpreter`, for the guard alone: its single quotes become
/// double, so that no quote in it ends the argument.
fn as_argument(interpreter: &str, program: &str) -> String {
    format!("{interpreter} '{}'", program.replace('\'', "\""))
}

fn without_newline(text: &str) -> &str {
    text.strip_suffix('\n').unwrap_or(text)
}

/// `command` and the stdin it runs, as the user is shown them.
fn with_stdin(command: &str, stdin: &str) -> String {
    format!("{command}\n--- input ---\n{}", without_newline(stdin))
}

/// What the guard reads.
enum Judged {
    /// Shell code; what cannot be read as that is refused.
    Shell(String),
    /// As `Shell`, but perhaps PowerShell, `cmd` or prose.
    MaybeShell(String),
    /// Lines that `cmd` or PowerShell may run as commands.
    Commands(String),
    /// The source of a program, or input to one that may run commands from it.
    Source(String),
}

/// `stdin` in the forms the guard's patterns expect; none when it is data. A shell can start an
/// interpreter that reads the same stdin, so its input is judged as both.
fn stdin_as_judged(input_use: StdinUse, stdin: &str) -> Vec<Judged> {
    let as_program = Judged::Shell(as_argument("python3 -c", stdin));
    let stdin = stdin.to_string();
    match input_use {
        StdinUse::Data => Vec::new(),
        StdinUse::Script => vec![Judged::Source(stdin), as_program],
        StdinUse::Shell => vec![Judged::Shell(stdin), as_program],
        StdinUse::WindowsShell | StdinUse::MaybeShell => {
            let (whole, lines) = shell_readings(&stdin);
            // Text that no shell syntax explains is data, or PowerShell where that is named.
            let by_line = if input_use == StdinUse::WindowsShell {
                Judged::Commands
            } else {
                Judged::Source
            };
            let shell = whole.then(|| Judged::MaybeShell(stdin.clone()));
            let by_line = lines.then(|| by_line(stdin));
            shell
                .into_iter()
                .chain(by_line)
                .chain([as_program])
                .collect()
        }
    }
}

/// Decides whether a tool call may run its text, asking the bound user where there is one.
#[derive(Default)]
pub(crate) struct CommandGate {
    pub(crate) approval: ApprovalManager,
    /// With this, text that needs confirmation runs only on that user's approval, as
    /// [`crate::gateway_approval`] describes; without, it is refused.
    pub(crate) gateway: Option<GatewayApprovalBinding>,
}

impl CommandGate {
    /// `Ok` when `text` may run now, once.
    pub(crate) async fn authorise(&self, text: &GatedText) -> Result<(), ToolError> {
        let (decision, authority) = self.decide(text)?;
        let command = text.command.as_str();
        match decision {
            ApprovalDecision::Approved => Ok(()),
            ApprovalDecision::Denied => Err(ToolError::ExecutionFailed(format!(
                "Command denied by security policy: {command}"
            ))),
            ApprovalDecision::RequiresConfirmation if text.may_hold_password => {
                tracing::warn!(
                    command,
                    "input requires confirmation but may contain a password; refusing without prompting"
                );
                Err(ToolError::ExecutionFailed(format!(
                    "Input needs explicit user approval and was not sent: `{command}` may read a password from it, so it was shown to nobody and cannot be approved. Do NOT retry, rephrase, or achieve the same outcome via a different command."
                )))
            }
            ApprovalDecision::RequiresConfirmation => {
                let Some(binding) = &self.gateway else {
                    tracing::warn!(
                        command,
                        "command requires explicit confirmation; denying because no user approval was supplied"
                    );
                    return Err(ToolError::ExecutionFailed(format!(
                        "Command requires explicit user approval and was not executed: {command}. Do NOT retry, rephrase, or achieve the same outcome via a different command. Silence is not consent."
                    )));
                };
                crate::gateway_approval::authorise_tool_exact(
                    binding,
                    text.tool,
                    command,
                    &text.params,
                    &text.grant_params,
                )
                .await
                .map_err(ToolError::ExecutionFailed)?;
                self.approval
                    .record_confirmed_execution(&authority)
                    .map_err(ToolError::ExecutionFailed)
            }
        }
    }

    fn decide(
        &self,
        text: &GatedText,
    ) -> Result<(ApprovalDecision, ExecutionAuthority), ToolError> {
        let Some(binding) = &self.gateway else {
            let session_yolo = std::env::var("HERMES_SESSION_KEY")
                .ok()
                .is_some_and(|key| is_session_yolo_enabled(&key));
            let authority = self
                .approval
                .resolve_execution_authority(session_yolo, false);
            let yolo = local_yolo_requested(session_yolo, &authority);
            return Ok((self.judge(text, yolo, &authority), authority));
        };
        let session_yolo = is_session_yolo_enabled(&binding.session_key);
        let authority = self
            .approval
            .resolve_execution_authority(session_yolo, true);
        let decision = binding
            .generation
            .while_current(|| self.judge(text, session_yolo, &authority))
            .ok_or_else(|| {
                ToolError::ExecutionFailed("The gateway conversation has ended.".into())
            })?;
        Ok((decision, authority))
    }

    fn judge(
        &self,
        text: &GatedText,
        yolo: bool,
        authority: &ExecutionAuthority,
    ) -> ApprovalDecision {
        let sudo_password = std::env::var("SUDO_PASSWORD").is_ok_and(|v| !v.trim().is_empty());
        let mut strictest = ApprovalDecision::Approved;
        for judged in &text.judged {
            let approval = &self.approval;
            let decision = match judged {
                Judged::Shell(command) => {
                    approval.check_text(command, "local", yolo, sudo_password, authority, true)
                }
                Judged::MaybeShell(text) => {
                    approval.check_text(text, "local", yolo, sudo_password, authority, false)
                }
                Judged::Commands(text) => {
                    approval.check_lines_with_authority(text, true, sudo_password, authority)
                }
                Judged::Source(text) => {
                    approval.check_lines_with_authority(text, false, sudo_password, authority)
                }
            };
            match decision {
                ApprovalDecision::Approved => {}
                ApprovalDecision::Denied => return ApprovalDecision::Denied,
                ApprovalDecision::RequiresConfirmation => {
                    strictest = ApprovalDecision::RequiresConfirmation;
                }
            }
        }
        strictest
    }
}

#[cfg(test)]
#[path = "command_gate_tests.rs"]
mod tests;
