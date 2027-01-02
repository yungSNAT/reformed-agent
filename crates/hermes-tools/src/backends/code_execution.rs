// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Real code execution backend: run snippets through the program launcher.

use async_trait::async_trait;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;

use crate::ansi_strip::strip_ansi;
use crate::tools::code_execution::{
    apply_msix_git_path_in_env, resolve_effective_timeout, CodeExecutionBackend,
    DEFAULT_EXECUTION_TIMEOUT_SECS,
};
use hermes_core::{
    subprocess::CommandNoWindowExt, windows_shell::resolve_windows_shell_or_default, ToolError,
};
use hermes_environments::launcher::ProgramLauncher;

/// Code execution backend using local non-Python interpreters.
pub struct LocalCodeExecutionBackend {
    default_timeout_secs: u64,
    max_tool_calls: Option<usize>,
}

impl LocalCodeExecutionBackend {
    pub fn new(default_timeout_secs: u64) -> Self {
        Self {
            default_timeout_secs,
            max_tool_calls: None,
        }
    }

    /// Sets the default execution timeout in seconds (`0` disables the default deadline).
    #[must_use]
    pub fn with_default_timeout_secs(mut self, secs: u64) -> Self {
        self.default_timeout_secs = secs;
        self
    }

    /// Sets the maximum nested tool calls allowed per execution (`None` when unbounded).
    #[must_use]
    pub fn with_max_tool_calls(mut self, max: Option<usize>) -> Self {
        self.max_tool_calls = max;
        self
    }

    async fn execute_in(
        &self,
        code: &str,
        language: Option<&str>,
        timeout: Option<u64>,
        temp_dir: &std::path::Path,
        interpreter_override: Option<&str>,
    ) -> Result<String, ToolError> {
        let spec = resolve_language_spec(language)?;
        let timeout_secs = resolve_effective_timeout(timeout, self.default_timeout_secs)?;
        let (interpreter, mut cmd) =
            prepare_code_command(spec, code, temp_dir, interpreter_override).await?;
        let (exit_code, stdout, stderr) =
            run_code_command(&interpreter, &mut cmd, timeout_secs).await?;

        Ok(json!({
            "exit_code": exit_code,
            "stdout": strip_ansi(&String::from_utf8_lossy(&stdout)).into_owned(),
            "stderr": strip_ansi(&String::from_utf8_lossy(&stderr)).into_owned(),
            "language": spec.0,
        })
        .to_string())
    }
}

impl Default for LocalCodeExecutionBackend {
    fn default() -> Self {
        Self::new(DEFAULT_EXECUTION_TIMEOUT_SECS)
    }
}

async fn run_code_command(
    interpreter: &str,
    cmd: &mut ProgramLauncher,
    timeout_secs: Option<u64>,
) -> Result<(i32, Vec<u8>, Vec<u8>), ToolError> {
    let exec = async {
        let output = cmd.output().await.map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to spawn {interpreter}: {e}"))
        })?;
        Ok::<_, ToolError>((
            output.status.code().unwrap_or(-1),
            output.stdout,
            output.stderr,
        ))
    };
    let Some(secs) = timeout_secs else {
        return exec.await;
    };
    tokio::time::timeout(std::time::Duration::from_secs(secs), exec)
        .await
        .map_err(|_| ToolError::Timeout(format!("Code execution timed out after {secs}s")))?
}

fn resolve_language_spec(
    language: Option<&str>,
) -> Result<(&str, &'static str, &'static str), ToolError> {
    let Some(lang) = language else {
        return Err(ToolError::InvalidParams(
            "Missing language parameter; Reformed Agent does not default to Python in the Rust-only runtime".into(),
        ));
    };
    let (default_interpreter, flag) = match lang {
        "python" | "python3" => {
            return Err(ToolError::InvalidParams(
                "Python execution is disabled in Reformed Agent's Rust-only runtime".into(),
            ))
        }
        "javascript" | "js" | "node" => ("node", "-e"),
        "typescript" | "ts" => ("npx", ""),
        "bash" | "sh" => ("bash", "-c"),
        other => {
            return Err(ToolError::InvalidParams(format!(
                "Unsupported language: {}",
                other
            )))
        }
    };
    Ok((lang, default_interpreter, flag))
}

async fn prepare_code_command(
    (lang, default_interpreter, flag): (&str, &str, &str),
    code: &str,
    temp_dir: &std::path::Path,
    interpreter_override: Option<&str>,
) -> Result<(String, ProgramLauncher), ToolError> {
    // Model-written code gets the environment without provider keys and
    // other credentials, except those the user passed through, as the
    // terminal tool does. On Windows, inherited MSIX Git directories on
    // PATH are swapped for a verified non-WindowsApps Git copy in place.
    let passthrough = crate::tools::env_passthrough::get_all_passthrough();
    let env = prepare_code_subprocess_env(&passthrough);
    let interpreter = resolve_interpreter(lang, default_interpreter, interpreter_override, &env);
    let mut cmd = ProgramLauncher::new(&interpreter);
    if lang == "typescript" {
        let tmp = temp_dir.join(format!("hermes_exec_{}.ts", uuid::Uuid::new_v4()));
        tokio::fs::write(&tmp, code)
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("Failed to write temp file: {}", e)))?;
        cmd.arg("ts-node").arg(tmp.to_str().unwrap_or(""));
    } else {
        cmd.arg(flag).arg(code);
    }
    cmd.env_clear().envs(&env);
    apply_code_subprocess_home(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd.suppress_windows_console();
    Ok((interpreter, cmd))
}

fn prepare_code_subprocess_env(passthrough: &BTreeSet<String>) -> BTreeMap<String, String> {
    let mut env = hermes_core::subprocess_env::hermes_subprocess_env_with_passthrough(passthrough);
    apply_msix_git_path_in_env(
        &mut env,
        cfg!(windows).then_some(';'),
        hermes_home_dir().as_deref(),
        std::path::Path::is_file,
        std::path::Path::is_dir,
    );
    env
}

fn resolve_interpreter(
    lang: &str,
    default_interpreter: &str,
    interpreter_override: Option<&str>,
    env: &BTreeMap<String, String>,
) -> String {
    if let Some(custom) = interpreter_override {
        return custom.to_string();
    }
    if matches!(lang, "bash" | "sh") {
        return resolve_windows_shell_or_default(
            lang,
            default_interpreter,
            env,
            cfg!(windows).then_some(';'),
            std::path::Path::is_file,
        );
    }
    default_interpreter.to_string()
}

fn hermes_home_dir() -> Option<std::path::PathBuf> {
    hermes_config::paths::explicit_home()
}

fn real_home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HERMES_REAL_HOME")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(hermes_config::paths::env_home_dir)
}

fn code_subprocess_home() -> Option<std::path::PathBuf> {
    match std::env::var("TERMINAL_HOME_MODE")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("profile") | Some("isolated") => {
            let home = hermes_home_dir()?.join("home");
            if std::fs::create_dir_all(&home).is_ok() {
                Some(home)
            } else {
                real_home_dir()
            }
        }
        _ => real_home_dir(),
    }
}

fn apply_code_subprocess_home(cmd: &mut ProgramLauncher) {
    if let Some(real_home) = real_home_dir() {
        cmd.env("HERMES_REAL_HOME", real_home);
    }
    if let Some(home) = code_subprocess_home() {
        cmd.env("HOME", home);
    }
}

#[async_trait]
impl CodeExecutionBackend for LocalCodeExecutionBackend {
    async fn execute(
        &self,
        code: &str,
        language: Option<&str>,
        timeout: Option<u64>,
    ) -> Result<String, ToolError> {
        self.execute_in(code, language, timeout, &std::env::temp_dir(), None)
            .await
    }

    fn default_timeout_secs(&self) -> u64 {
        self.default_timeout_secs
    }

    fn max_tool_calls(&self) -> Option<usize> {
        self.max_tool_calls
    }
}

#[cfg(test)]
#[path = "code_execution_tests.rs"]
mod tests;
