use super::*;

const BOOTSTRAP_COMMAND_MAX_BYTES: usize = 2048;
pub(super) const DEFAULT_BOOTSTRAP_COMMAND_TIMEOUT: Duration = Duration::from_secs(15 * 60);
pub(super) const BOOTSTRAP_OUTPUT_MAX_BYTES: usize = 256 * 1024;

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
pub(super) enum StreamCaptureMode {
    Head,
    Tail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BoundedStreamCapture {
    pub(super) bytes: Vec<u8>,
    pub(super) truncated: bool,
}

pub(super) struct GuardedCommandOutput {
    pub(super) status: std::process::ExitStatus,
    pub(super) stdout: BoundedStreamCapture,
    pub(super) stderr: BoundedStreamCapture,
}

/// Skill bootstrap timeout: `HERMES_SKILL_BOOTSTRAP_TIMEOUT_SECS` when it is a
/// positive whole number of seconds, otherwise 15 minutes.
pub(super) fn bootstrap_command_timeout() -> Duration {
    let raw = std::env::var("HERMES_SKILL_BOOTSTRAP_TIMEOUT_SECS").ok();
    bootstrap_command_timeout_from(raw.as_deref())
}

pub(super) fn bootstrap_command_timeout_from(raw: Option<&str>) -> Duration {
    raw.and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map_or(DEFAULT_BOOTSTRAP_COMMAND_TIMEOUT, Duration::from_secs)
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

pub(super) fn parse_guarded_bootstrap_command(
    raw: &str,
) -> Result<ParsedBootstrapCommand, AgentError> {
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

pub(super) fn scrubbed_subprocess_env_from<I, K, V>(
    vars: I,
) -> std::collections::BTreeMap<String, String>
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

pub(super) fn append_bounded_stream_chunk(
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

pub(super) async fn read_bounded_async_stream<R>(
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

pub(super) async fn read_optional_bounded_stream<R>(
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

pub(super) async fn read_bounded_output_pair<R1, R2>(
    stdout: Option<R1>,
    stderr: Option<R2>,
    max_output_bytes: usize,
    mode: StreamCaptureMode,
) -> std::io::Result<(BoundedStreamCapture, BoundedStreamCapture)>
where
    R1: tokio::io::AsyncRead + Unpin,
    R2: tokio::io::AsyncRead + Unpin,
{
    tokio::try_join!(
        read_optional_bounded_stream(stdout, max_output_bytes, mode),
        read_optional_bounded_stream(stderr, max_output_bytes, mode),
    )
}

/// Runs `cmd` with stdin closed and each output stream capped at
/// `max_output_bytes`. The environment is left as the caller set it. Wrap the
/// call in a timeout to stop the process tree on cancellation.
pub(super) async fn run_bounded_command(
    cmd: &mut tokio::process::Command,
    max_output_bytes: usize,
    mode: StreamCaptureMode,
) -> std::io::Result<GuardedCommandOutput> {
    cmd.stdin(Stdio::null()).suppress_windows_console();
    let mut child = hermes_environments::local::piped::PipedChild::spawn(cmd)?;
    let (stdout, stderr) = child.take_pipes();
    let (stdout, stderr) = read_bounded_output_pair(stdout, stderr, max_output_bytes, mode).await?;
    let status = child.wait().await?;
    Ok(GuardedCommandOutput {
        status,
        stdout,
        stderr,
    })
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

/// Runs a skill's bootstrap command (third-party code) with secrets removed
/// from its environment, its output capped and a timeout.
pub(super) async fn execute_bootstrap_command_with_limits(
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
    process
        .args(&command.args)
        .current_dir(skill_dir)
        .env_clear()
        .envs(scrubbed_subprocess_env());
    let run = run_bounded_command(&mut process, max_output_bytes, StreamCaptureMode::Head);
    let output = tokio::time::timeout(timeout, run)
        .await
        .map_err(|_| {
            AgentError::Io(format!(
                "Bootstrap command timed out after {}ms: {}",
                timeout.as_millis(),
                command.display
            ))
        })?
        .map_err(|io_err| {
            AgentError::Io(format!(
                "Failed to execute bootstrap command '{}': {io_err}",
                command.display
            ))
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
