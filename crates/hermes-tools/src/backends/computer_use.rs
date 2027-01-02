// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `cua-driver` MCP backend for the Rust `computer_use` tool.

use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use hermes_core::{subprocess::CommandNoWindowExt, ToolError};
use hermes_environments::launcher::ProgramLauncher;
use hermes_environments::local::process_tree::ProcessTree;

use crate::tools::computer_use::ComputerUseBackend;

mod env_guard;

const DEFAULT_CUA_DRIVER_CMD: &str = "cua-driver";
const DEFAULT_MCP_ARG: &str = "mcp";
const DEFAULT_MCP_TIMEOUT_SECS: u64 = 20;
const MANIFEST_TIMEOUT_SECS: u64 = 6;
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_millis(200);
const MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_MANIFEST_STDOUT_BYTES: u64 = 64 * 1024;
// Allow screenshot payloads up to the relaxed MCP limit, including the newline.
const MAX_MCP_LINE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct CuaDriverBackend {
    command: String,
    args: Vec<String>,
    timeout: Duration,
    resolve_manifest: bool,
}

impl CuaDriverBackend {
    pub fn from_env() -> Self {
        let driver = cua_driver_command_from_env();
        Self {
            command: driver,
            args: vec![DEFAULT_MCP_ARG.to_string()],
            timeout: Duration::from_secs(DEFAULT_MCP_TIMEOUT_SECS),
            resolve_manifest: true,
        }
    }

    pub fn new(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            command: command.into(),
            args,
            timeout: Duration::from_secs(DEFAULT_MCP_TIMEOUT_SECS),
            resolve_manifest: false,
        }
    }

    pub fn command_available_from_env() -> bool {
        command_available(&cua_driver_command_from_env())
    }

    async fn spawn_mcp_child(&self) -> Result<(tokio::process::Child, ProcessTree), ToolError> {
        let (command, args) = if self.resolve_manifest {
            resolve_mcp_invocation(&self.command).await
        } else {
            (self.command.clone(), self.args.clone())
        };
        let mut cmd = ProgramLauncher::new(&command);
        env_guard::apply_scrubbed_env(cmd.command_mut());
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .suppress_windows_console();
        cmd.spawn().map_err(|err| {
            ToolError::ExecutionFailed(format!(
                "Failed to start cua-driver MCP backend '{command}': {err}"
            ))
        })
    }

    async fn call_tool_inner(&self, tool: &str, arguments: Value) -> Result<Value, ToolError> {
        let (mut child, tree) = self.spawn_mcp_child().await?;
        let mut stdin = env_guard::take_piped(child.stdin.take(), "stdin")?;
        let stdout = env_guard::take_piped(child.stdout.take(), "stdout")?;
        let mut stdout = BufReader::new(stdout);
        let stderr_pipe = env_guard::take_piped(child.stderr.take(), "stderr")?;
        let mut stderr_task = spawn_stderr_reader(stderr_pipe);

        let run = async {
            let response = exchange_mcp_messages(&mut stdin, &mut stdout, tool, arguments).await;
            // A driver may wait for EOF after sending its response.
            drop(stdin);
            // Drain later notifications while waiting, without blocking on descendants.
            let mut sink = tokio::io::sink();
            let status = tokio::select! {
                status = child.wait() => status,
                _ = tokio::io::copy(&mut stdout, &mut sink) => child.wait().await,
            };
            let stderr = tokio::time::timeout(STDERR_DRAIN_TIMEOUT, &mut stderr_task)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            stderr_task.abort();
            finalize_mcp_response(tool, response?, status.ok(), &stderr)
        };
        match tokio::time::timeout(self.timeout, run).await {
            Ok(result) => result,
            Err(_) => {
                let _ = tree.kill();
                let _ = child.kill().await;
                let _ = tokio::time::timeout(STDERR_DRAIN_TIMEOUT, &mut stderr_task).await;
                stderr_task.abort();
                Err(ToolError::Timeout(format!(
                    "cua-driver MCP call '{tool}' timed out after {}s",
                    self.timeout.as_secs()
                )))
            }
        }
    }
}

fn spawn_stderr_reader(
    mut stderr_pipe: tokio::process::ChildStderr,
) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        let mut tail = std::collections::VecDeque::new();
        let mut chunk = [0_u8; 4096];
        while let Ok(n) = stderr_pipe.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            let excess = (tail.len() + n).saturating_sub(MAX_STDERR_BYTES);
            tail.drain(..excess);
            tail.extend(&chunk[..n]);
        }
        String::from_utf8_lossy(tail.make_contiguous()).into_owned()
    })
}

async fn exchange_mcp_messages(
    stdin: &mut tokio::process::ChildStdin,
    stdout: &mut BufReader<tokio::process::ChildStdout>,
    tool: &str,
    arguments: Value,
) -> Result<Value, ToolError> {
    let init_req = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} });
    write_json_line(stdin, init_req).await?;
    let _ = read_json_response(stdout, 1).await?;
    let call_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments },
    });
    write_json_line(stdin, call_req).await?;
    read_json_response(stdout, 2).await
}

fn finalize_mcp_response(
    tool: &str,
    response: Value,
    status: Option<std::process::ExitStatus>,
    stderr: &str,
) -> Result<Value, ToolError> {
    if let Some(error) = response.get("error") {
        return Err(ToolError::ExecutionFailed(format!(
            "cua-driver MCP error for '{tool}': {error}"
        )));
    }
    if status.is_some_and(|exit| !exit.success()) && response.get("result").is_none() {
        return Err(ToolError::ExecutionFailed(format!(
            "cua-driver exited unsuccessfully for '{tool}': {}",
            stderr_tail(stderr)
        )));
    }
    Ok(response.get("result").cloned().unwrap_or(Value::Null))
}

#[async_trait]
impl ComputerUseBackend for CuaDriverBackend {
    async fn call_tool(&self, tool: &str, arguments: Value) -> Result<Value, ToolError> {
        self.call_tool_inner(tool, arguments).await
    }
}

pub fn cua_driver_command_from_env() -> String {
    std::env::var("HERMES_CUA_DRIVER_CMD")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_CUA_DRIVER_CMD.to_string())
}

pub fn command_available(command: &str) -> bool {
    let command = command.trim();
    if command.is_empty() {
        return false;
    }
    let path = Path::new(command);
    if path.components().count() > 1 || path.is_absolute() {
        return path.is_file();
    }
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(command))
                .any(|candidate| executable_candidate_exists(&candidate))
        })
        .unwrap_or(false)
}

fn executable_candidate_exists(path: &Path) -> bool {
    if path.is_file() {
        return true;
    }
    #[cfg(windows)]
    {
        for ext in ["exe", "cmd", "bat", "ps1"] {
            if path.with_extension(ext).is_file() {
                return true;
            }
        }
    }
    false
}

pub async fn resolve_mcp_invocation(driver_cmd: &str) -> (String, Vec<String>) {
    resolve_mcp_invocation_with_timeout(driver_cmd, Duration::from_secs(MANIFEST_TIMEOUT_SECS))
        .await
}

async fn resolve_mcp_invocation_with_timeout(
    driver_cmd: &str,
    timeout: Duration,
) -> (String, Vec<String>) {
    let fallback = (driver_cmd.to_string(), vec![DEFAULT_MCP_ARG.to_string()]);
    let Some(stdout) = run_manifest_probe(driver_cmd, timeout).await else {
        return fallback;
    };
    env_guard::parse_manifest_invocation(driver_cmd, DEFAULT_MCP_ARG, &stdout).unwrap_or(fallback)
}

async fn run_manifest_probe(driver_cmd: &str, timeout: Duration) -> Option<Vec<u8>> {
    let mut cmd = ProgramLauncher::new(driver_cmd);
    env_guard::apply_scrubbed_env(cmd.command_mut());
    cmd.arg("manifest")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .suppress_windows_console();
    let (mut child, tree) = cmd.spawn().ok()?;
    let stdout_pipe = child.stdout.take()?;
    let read_and_wait = async {
        let mut limited = tokio::io::AsyncReadExt::take(stdout_pipe, MAX_MANIFEST_STDOUT_BYTES + 1);
        let mut stdout = Vec::new();
        let read_res = tokio::io::AsyncReadExt::read_to_end(&mut limited, &mut stdout).await;
        read_res.ok()?;
        drop(limited);
        if stdout.len() > MAX_MANIFEST_STDOUT_BYTES as usize {
            return None;
        }
        let status = child.wait().await.ok()?;
        (status.success() && !stdout.is_empty()).then_some(stdout)
    };
    match tokio::time::timeout(timeout, read_and_wait).await {
        Ok(result) => result,
        Err(_) => {
            let _ = tree.kill();
            let _ = child.kill().await;
            None
        }
    }
}

async fn write_json_line(
    stdin: &mut tokio::process::ChildStdin,
    value: Value,
) -> Result<(), ToolError> {
    let mut line = serde_json::to_vec(&value)
        .map_err(|err| ToolError::ExecutionFailed(format!("serialize MCP request: {err}")))?;
    line.push(b'\n');
    stdin
        .write_all(&line)
        .await
        .map_err(|err| ToolError::ExecutionFailed(format!("write MCP request: {err}")))?;
    stdin
        .flush()
        .await
        .map_err(|err| ToolError::ExecutionFailed(format!("flush MCP request: {err}")))?;
    Ok(())
}

async fn read_json_response(
    stdout: &mut (impl tokio::io::AsyncBufRead + Unpin),
    id: i64,
) -> Result<Value, ToolError> {
    let read_error = |err| ToolError::ExecutionFailed(format!("read MCP response: {err}"));
    let mut line = String::new();
    loop {
        line.clear();
        let n = (&mut *stdout)
            .take(MAX_MCP_LINE_BYTES as u64)
            .read_line(&mut line)
            .await
            .map_err(read_error)?;
        if n == 0 {
            break;
        }
        if n == MAX_MCP_LINE_BYTES
            && !line.ends_with('\n')
            && !stdout.fill_buf().await.map_err(read_error)?.is_empty()
        {
            return Err(ToolError::ExecutionFailed(format!(
                "cua-driver MCP line exceeds {MAX_MCP_LINE_BYTES} bytes"
            )));
        }
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(&line).map_err(|err| {
            ToolError::ExecutionFailed(format!(
                "cua-driver emitted non-JSON MCP line at column {}",
                err.column()
            ))
        })?;
        if value.get("id").and_then(Value::as_i64) == Some(id) {
            return Ok(value);
        }
    }
    Err(ToolError::ExecutionFailed(format!(
        "cua-driver closed stdout before MCP response id {id}"
    )))
}

fn stderr_tail(stderr: &str) -> String {
    let mut lines: Vec<&str> = stderr.lines().rev().take(3).collect();
    lines.reverse();
    if lines.is_empty() {
        "(empty stderr)".into()
    } else {
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_available_accepts_existing_absolute_path() {
        let current = std::env::current_exe().expect("current exe");
        assert!(command_available(&current.to_string_lossy()));
        #[cfg(windows)]
        {
            let tmp = tempfile::tempdir().expect("tempdir");
            std::fs::write(tmp.path().join("fake-cua.cmd"), "@echo off\r\n").expect("write cmd");
            assert!(executable_candidate_exists(&tmp.path().join("fake-cua")));
        }
    }

    #[test]
    fn stderr_tail_reports_empty_output_and_omits_older_lines() {
        assert_eq!(stderr_tail(""), "(empty stderr)");
        assert_eq!(
            stderr_tail("starting\nready\nretrying\nfinished\n"),
            "ready\nretrying\nfinished"
        );
    }

    #[test]
    fn finalize_mcp_response_accepts_missing_result_without_failed_exit() {
        let value = finalize_mcp_response("click", json!({"id": 2}), None, "").unwrap();
        assert_eq!(value, Value::Null);
    }

    #[tokio::test]
    async fn mcp_response_reports_malformed_output_and_missing_ids() {
        for (output, expected) in [
            ("starting fixture", "emitted non-JSON MCP line"),
            (
                "\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}",
                "closed stdout before MCP response id 2",
            ),
        ] {
            let mut input = output.as_bytes();
            let error = read_json_response(&mut input, 2).await.unwrap_err();
            assert!(matches!(
                error,
                ToolError::ExecutionFailed(message)
                    if message.contains(expected) && !message.contains("starting fixture")
            ));
        }
        let mut invalid_utf8 = &b"\xff\n"[..];
        assert!(matches!(
            read_json_response(&mut invalid_utf8, 2).await,
            Err(ToolError::ExecutionFailed(message)) if message.contains("read MCP response")
        ));
    }

    #[tokio::test]
    async fn mcp_response_limits_each_line_including_its_terminator() {
        let limit = 8 * 1024 * 1024;
        let prefix = b"\n{\"id\":1}\r\n";
        let mut wire = prefix.to_vec();
        wire.extend_from_slice(br#"{"id":2}"#);
        wire.resize(prefix.len() + limit - 2, b' ');
        wire.extend_from_slice(b"\r\n{\"id\":3}\n");
        let mut input = wire.as_slice();
        assert_eq!(
            read_json_response(&mut input, 2).await.unwrap(),
            json!({"id": 2})
        );
        assert_eq!(
            read_json_response(&mut input, 3).await.unwrap(),
            json!({"id": 3})
        );

        // Accept a final line at the limit even without a newline.
        wire.truncate(prefix.len() + limit - 2);
        wire.extend_from_slice(b"  ");
        let mut input = wire.as_slice();
        assert_eq!(
            read_json_response(&mut input, 2).await.unwrap(),
            json!({"id": 2})
        );

        // Peek at the next byte without growing the line or consuming the excess.
        wire.push(b' ');
        let mut input = wire.as_slice();
        let error = read_json_response(&mut input, 2).await.unwrap_err();
        assert!(
            matches!(error, ToolError::ExecutionFailed(message) if message.contains("exceeds"))
        );
        assert_eq!(input.len(), 1);
    }

    /// Writes an executable script through a child `sh`, so this process never
    /// holds a write handle to it. A handle held here is copied into any child
    /// another test thread forks meanwhile, and running the script whilst that
    /// copy is open fails with ETXTBSY ('Text file busy').
    #[cfg(unix)]
    fn write_script(path: &Path, body: &str) {
        use std::io::Write;

        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(r#"cat > "$1" && chmod 755 "$1""#)
            .arg("sh")
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .expect("spawn sh");
        child
            .stdin
            .take()
            .expect("sh stdin")
            .write_all(body.as_bytes())
            .expect("write script");
        assert!(child.wait().expect("wait for sh").success());
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn resolves_manifest_invocation_and_calls_mcp_tool() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let script = tmp.path().join("fake-cua-driver");
        let log = tmp.path().join("stdin.log");
        let body = format!(
            r#"#!/bin/sh
if [ "$1" = "manifest" ]; then
  printf '%s\n' '{{"mcp_invocation":{{"args":["serve-stdio"],"command":""}}}}'
  exit 0
fi
if [ "$1" = "serve-stdio" ]; then
  while IFS= read -r line; do
    printf '%s\n' "$line" >> "{}"
    case "$line" in
      *'"id":1'*|*'"id": 1'*)
        printf '%s\n' '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2024-11-05"}}}}'
        ;;
      *'"tools/call"'*)
        printf '%s\n' '{{"jsonrpc":"2.0","id":2,"result":{{"structuredContent":{{"ok":true,"called":true}},"content":[{{"type":"text","text":"done"}}]}}}}'
        # Stay open until the caller closes stdin.
        if IFS= read -r extra; then exit 65; fi
        # A driver can flush more than a pipeful of notifications on exit.
        head -c 2097152 /dev/zero || exit 66
        exit 0
        ;;
    esac
  done
fi
exit 64
"#,
            log.display()
        );
        write_script(&script, &body);

        let (command, args) = resolve_mcp_invocation(&script.to_string_lossy()).await;
        assert_eq!(std::path::PathBuf::from(&command), script);
        assert_eq!(args, vec!["serve-stdio".to_string()]);

        let mut backend = CuaDriverBackend::new(command, args);
        backend.timeout = Duration::from_secs(2);
        let result = backend
            .call_tool("type_text", json!({"text": "hello"}))
            .await
            .expect("call");
        assert_eq!(result["structuredContent"]["called"], true);
        let logged = std::fs::read_to_string(log).expect("read log");
        assert!(
            logged.contains("\"name\":\"type_text\"") || logged.contains("\"name\": \"type_text\"")
        );
        assert!(logged.contains("\"text\":\"hello\"") || logged.contains("\"text\": \"hello\""));
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn handles_spawn_timeout_rpc_error_nonzero_exit_and_bad_manifests() {
        assert!(!command_available("   "));

        let missing = CuaDriverBackend::new("/nonexistent/cua-driver-bin", vec![]);
        let err = missing.call_tool("click", json!({})).await.unwrap_err();
        assert!(err.to_string().contains("Failed to start cua-driver"));

        let tmp = tempfile::tempdir().unwrap();
        let slow = tmp.path().join("slow");
        write_script(&slow, "#!/bin/sh\nsleep 5 &\nwait\n");
        let mut slow_backend = CuaDriverBackend::new(slow.to_string_lossy().into_owned(), vec![]);
        slow_backend.timeout = Duration::from_millis(50);
        let started = std::time::Instant::now();
        let err = tokio::time::timeout(
            Duration::from_secs(2),
            slow_backend.call_tool("click", json!({})),
        )
        .await
        .expect("call_tool must honour its own timeout")
        .unwrap_err();
        assert!(matches!(err, ToolError::Timeout(_)));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout should not block on descendant holding stderr open"
        );

        let rpc_err = tmp.path().join("rpc-err");
        write_script(
            &rpc_err,
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"id":1'*|*'"id": 1'*) printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{}}' ;;
    *'"tools/call"'*) printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-1,"message":"boom"}}'; exit 0 ;;
  esac
done
"#,
        );
        let err = CuaDriverBackend::new(rpc_err.to_string_lossy().into_owned(), vec![])
            .call_tool("click", json!({}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("cua-driver MCP error"));

        let bad_exit = tmp.path().join("bad-exit");
        write_script(
            &bad_exit,
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"id":1'*|*'"id": 1'*) printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{}}' ;;
    *'"tools/call"'*) printf '%s\n' '{"jsonrpc":"2.0","id":2}'; echo "fatal stderr" >&2; exit 1 ;;
  esac
done
"#,
        );
        let err = CuaDriverBackend::new(bad_exit.to_string_lossy().into_owned(), vec![])
            .call_tool("click", json!({}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("exited unsuccessfully"));

        let bad_json = tmp.path().join("bad-json");
        write_script(&bad_json, "#!/bin/sh\nprintf 'not-json\\n'\n");
        let (_, args) = resolve_mcp_invocation(&bad_json.to_string_lossy()).await;
        assert_eq!(args, vec!["mcp".to_string()]);

        let no_inv = tmp.path().join("no-inv");
        write_script(&no_inv, "#!/bin/sh\nprintf '{}\\n'\n");
        let (_, args) = resolve_mcp_invocation(&no_inv.to_string_lossy()).await;
        assert_eq!(args, vec!["mcp".to_string()]);
    }
}

#[cfg(test)]
#[path = "computer_use_sec_tests.rs"]
mod sec_tests;
