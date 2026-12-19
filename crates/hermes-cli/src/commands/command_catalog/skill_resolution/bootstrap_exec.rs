const BOOTSTRAP_COMMAND_MAX_BYTES: usize = 2048;
const BOOTSTRAP_COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const BOOTSTRAP_OUTPUT_MAX_BYTES: usize = 256 * 1024;

static FORBIDDEN_BOOTSTRAP_SHELL_RE: std::sync::LazyLock<Option<Regex>> =
    std::sync::LazyLock::new(|| Regex::new(r"[`\n\r;]|&&|\|\||\||>>?|<<?|\$\(").ok());

const EXTRA_SCRUB_EXACT_KEYS: &[&str] = &[
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SECURITY_TOKEN",
    "AWS_SESSION_TOKEN",
    "AZURE_CLIENT_SECRET",
    "AZURE_STORAGE_KEY",
    "AZURE_STORAGE_SAS_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "CLOUDFLARE_API_KEY",
    "CLOUDFLARE_API_TOKEN",
    "DOCKER_AUTH_CONFIG",
    "GH_ENTERPRISE_TOKEN",
    "GITLAB_TOKEN",
    "GOOGLE_OAUTH_ACCESS_TOKEN",
    "HERMES_API_TOKEN",
    "HERMES_AUTH_TOKEN",
    "HERMES_GATEWAY_SECRET",
    "HF_TOKEN",
    "HUGGINGFACE_HUB_TOKEN",
    "HUGGING_FACE_HUB_TOKEN",
    "KUBECONFIG_DATA",
    "NODE_AUTH_TOKEN",
    "NPM_TOKEN",
];

const EXTRA_SCRUB_PREFIXES: &[&str] = &[
    "CONTEXTLATTICE_API_",
    "HERMES_AUTH_",
    "HERMES_SECRET_",
    "LUMIO_API_",
    "LUMIO_TOKEN",
];

const EXTRA_SCRUB_SUFFIXES: &[&str] = &[
    "_ACCESS_KEY",
    "_ACCESS_KEY_ID",
    "_ACCESS_TOKEN",
    "_API_KEY",
    "_API_TOKEN",
    "_AUTH_TOKEN",
    "_BEARER_TOKEN",
    "_BOT_TOKEN",
    "_CLIENT_SECRET",
    "_PASSWD",
    "_PASSWORD",
    "_PRIVATE_KEY",
    "_REFRESH_TOKEN",
    "_SECRET_KEY",
    "_SESSION_TOKEN",
    "_SIGNING_SECRET",
    "_WEBHOOK_SECRET",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamCaptureMode {
    Head,
    Tail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BoundedStreamCapture {
    bytes: Vec<u8>,
    truncated: bool,
}

struct GuardedCommandOutput {
    status: std::process::ExitStatus,
    stdout: BoundedStreamCapture,
    stderr: BoundedStreamCapture,
}

enum GuardedCommandError {
    Io(std::io::Error),
    TimedOut(Duration),
}

fn contains_forbidden_bootstrap_shell_syntax(raw: &str) -> bool {
    FORBIDDEN_BOOTSTRAP_SHELL_RE
        .as_ref()
        .is_none_or(|re| re.is_match(raw))
}

fn resolve_bootstrap_executable(
    trimmed: &str,
    executable: String,
    tokens: Vec<String>,
) -> Result<ParsedBootstrapCommand, AgentError> {
    if executable.contains('/') || executable.contains('\\') {
        if Path::new(&executable).is_absolute() {
            return Err(AgentError::Config(format!(
                "Bootstrap executable must be relative (got absolute path): {executable}"
            )));
        }
        ensure_safe_relative_path(&executable)?;
        if executable.ends_with(".sh") {
            let mut args = vec![executable];
            args.extend(tokens);
            return Ok(ParsedBootstrapCommand {
                display: trimmed.to_string(),
                executable: "bash".to_string(),
                args,
            });
        }
        if executable.ends_with(".py") {
            let mut args = vec![executable];
            args.extend(tokens);
            return Ok(ParsedBootstrapCommand {
                display: trimmed.to_string(),
                executable: "python3".to_string(),
                args,
            });
        }
    } else if !is_allowed_bootstrap_executable(&executable) {
        return Err(AgentError::Config(format!(
            "Bootstrap executable '{executable}' is not in the allowlist"
        )));
    }
    Ok(ParsedBootstrapCommand {
        display: trimmed.to_string(),
        executable,
        args: tokens,
    })
}

fn parse_guarded_bootstrap_command(raw: &str) -> Result<ParsedBootstrapCommand, AgentError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AgentError::Config(
            "Bootstrap command cannot be empty".to_string(),
        ));
    }
    if trimmed.len() > BOOTSTRAP_COMMAND_MAX_BYTES {
        return Err(AgentError::Config(
            "Bootstrap command is too long (>2048 bytes)".to_string(),
        ));
    }
    if contains_forbidden_bootstrap_shell_syntax(trimmed) {
        return Err(AgentError::Config(format!(
            "Blocked bootstrap command (contains forbidden shell operators): {trimmed}"
        )));
    }
    let mut tokens = shlex::split(trimmed).ok_or_else(|| {
        AgentError::Config(format!(
            "Unable to parse bootstrap command safely: {trimmed}"
        ))
    })?;
    if tokens.is_empty() {
        return Err(AgentError::Config(
            "Bootstrap command parsed to no executable".to_string(),
        ));
    }
    let executable = tokens.remove(0);
    resolve_bootstrap_executable(trimmed, executable, tokens)
}

fn is_scrubbed_subprocess_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    hermes_core::subprocess_env::should_strip_subprocess_env_key(&upper, false)
        || EXTRA_SCRUB_EXACT_KEYS.contains(&upper.as_str())
        || EXTRA_SCRUB_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
        || EXTRA_SCRUB_SUFFIXES
            .iter()
            .any(|suffix| upper.ends_with(suffix))
}

fn scrubbed_subprocess_env_from<I, K, V>(vars: I) -> std::collections::BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Into<String>,
{
    let filtered = vars
        .into_iter()
        .map(|(k, v)| -> (String, String) { (k.into(), v.into()) })
        .filter(|(k, _)| !is_scrubbed_subprocess_env_key(k));
    hermes_core::subprocess_env::hermes_subprocess_env_from(filtered, false)
}

fn scrubbed_subprocess_env() -> std::collections::BTreeMap<String, String> {
    let vars = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
    scrubbed_subprocess_env_from(vars)
}

fn append_bounded_stream_chunk(
    buf: &mut Vec<u8>,
    slice: &[u8],
    max_bytes: usize,
    mode: StreamCaptureMode,
    truncated: &mut bool,
) {
    match mode {
        StreamCaptureMode::Head => {
            let remaining = max_bytes.saturating_sub(buf.len());
            if slice.len() > remaining {
                buf.extend_from_slice(&slice[..remaining]);
                *truncated = true;
            } else {
                buf.extend_from_slice(slice);
            }
        }
        StreamCaptureMode::Tail => {
            if slice.len() > max_bytes {
                buf.clear();
                buf.extend_from_slice(&slice[slice.len() - max_bytes..]);
                *truncated = true;
            } else {
                let total = buf.len() + slice.len();
                if total > max_bytes {
                    buf.drain(..total - max_bytes);
                    *truncated = true;
                }
                buf.extend_from_slice(slice);
            }
        }
    }
}

async fn read_bounded_async_stream<R>(
    mut reader: R,
    max_bytes: usize,
    mode: StreamCaptureMode,
) -> std::io::Result<BoundedStreamCapture>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt as _;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut truncated = false;
    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        append_bounded_stream_chunk(&mut buf, &chunk[..n], max_bytes, mode, &mut truncated);
    }
    Ok(BoundedStreamCapture {
        bytes: buf,
        truncated,
    })
}

async fn read_optional_bounded_stream<R>(
    pipe: Option<R>,
    max_bytes: usize,
    mode: StreamCaptureMode,
) -> std::io::Result<BoundedStreamCapture>
where
    R: tokio::io::AsyncRead + Unpin,
{
    match pipe {
        Some(reader) => read_bounded_async_stream(reader, max_bytes, mode).await,
        None => Ok(BoundedStreamCapture {
            bytes: Vec::new(),
            truncated: false,
        }),
    }
}

async fn run_scrubbed_bounded_command(
    cmd: &mut tokio::process::Command,
    timeout: Duration,
    max_output_bytes: usize,
    mode: StreamCaptureMode,
) -> Result<GuardedCommandOutput, GuardedCommandError> {
    cmd.env_clear()
        .envs(scrubbed_subprocess_env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .suppress_windows_console()
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(GuardedCommandError::Io)?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let run = async {
        let stdout_fut = read_optional_bounded_stream(stdout_pipe, max_output_bytes, mode);
        let stderr_fut = read_optional_bounded_stream(stderr_pipe, max_output_bytes, mode);
        let (status, stdout, stderr) = tokio::try_join!(child.wait(), stdout_fut, stderr_fut)?;
        Ok::<_, std::io::Error>(GuardedCommandOutput {
            status,
            stdout,
            stderr,
        })
    };
    match tokio::time::timeout(timeout, run).await {
        Ok(result) => result.map_err(GuardedCommandError::Io),
        Err(_) => {
            let _ = child.start_kill();
            Err(GuardedCommandError::TimedOut(timeout))
        }
    }
}

fn format_captured_stream(capture: &BoundedStreamCapture) -> String {
    let mut text = String::from_utf8_lossy(&capture.bytes).trim().to_string();
    if capture.truncated {
        text.push_str("\n...[truncated]");
    }
    text
}

fn format_bootstrap_failure_body(stdout: String, stderr: String) -> (&'static str, String) {
    if stdout.is_empty() {
        ("", stderr)
    } else if stderr.is_empty() {
        ("stdout:", stdout)
    } else {
        ("stdout:", format!("{stdout}\nstderr:\n{stderr}"))
    }
}

async fn execute_bootstrap_command_with_limits(
    skill_dir: &Path,
    command: &ParsedBootstrapCommand,
    timeout: Duration,
    max_output_bytes: usize,
) -> Result<(), AgentError> {
    let exec_path = if command.executable.contains('/') || command.executable.contains('\\') {
        skill_dir.join(&command.executable)
    } else {
        PathBuf::from(&command.executable)
    };
    let mut process = tokio::process::Command::new(&exec_path);
    process.args(&command.args).current_dir(skill_dir);
    let output = run_scrubbed_bounded_command(
        &mut process,
        timeout,
        max_output_bytes,
        StreamCaptureMode::Head,
    )
    .await
    .map_err(|err| match err {
        GuardedCommandError::Io(io_err) => AgentError::Io(format!(
            "Failed to execute bootstrap command '{}': {io_err}",
            command.display
        )),
        GuardedCommandError::TimedOut(elapsed) => AgentError::Io(format!(
            "Bootstrap command timed out after {}ms: {}",
            elapsed.as_millis(),
            command.display
        )),
    })?;
    let stdout = format_captured_stream(&output.stdout);
    let stderr = format_captured_stream(&output.stderr);
    if output.status.success() {
        if !stdout.is_empty() {
            println!(
                "    stdout: {}",
                stdout.lines().take(3).collect::<Vec<_>>().join(" | ")
            );
        }
        return Ok(());
    }
    let (label, detail) = format_bootstrap_failure_body(stdout, stderr);
    Err(AgentError::Config(format!(
        "Bootstrap command failed (exit={}): {}\n{label}\n{detail}",
        output.status, command.display
    )))
}
