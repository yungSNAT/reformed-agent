// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

struct ForegroundChildGuard {
    child: Option<tokio::process::Child>,
    tree: ProcessTree,
}

impl ForegroundChildGuard {
    fn new(child: tokio::process::Child, tree: ProcessTree) -> Self {
        Self {
            child: Some(child),
            tree,
        }
    }

    fn child_mut(&mut self) -> &mut tokio::process::Child {
        self.child.as_mut().expect("foreground child present")
    }

    fn disarm(&mut self) {
        self.child.take();
    }

    /// Ends the child's whole process tree and reaps the child. The guard
    /// stays armed until then, so a caller cancelled midway still ends it.
    async fn terminate(&mut self) {
        let _ = self.tree.terminate();
        let child = self.child.as_mut().expect("foreground child present");
        // The group is killed even when the shell has exited: a descendant
        // that ignores SIGTERM outlives it. The unreaped shell keeps its
        // group id from being reused meanwhile.
        #[cfg(unix)]
        {
            tokio::time::sleep(PROCESS_TREE_TERM_GRACE).await;
            let _ = self.tree.kill();
        }
        let _ = child.kill().await;
        let _ = child.wait().await;
        self.disarm();
    }
}

impl Drop for ForegroundChildGuard {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let _ = self.tree.terminate();
        #[cfg(unix)]
        {
            std::thread::sleep(std::time::Duration::from_millis(150));
            let _ = self.tree.kill();
        }
        let _ = child.start_kill();
    }
}

fn hermes_home_dir() -> Option<PathBuf> {
    hermes_config::paths::explicit_home()
}

fn current_username() -> Option<String> {
    std::env::var("USER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("LOGNAME")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            std::env::var("USERNAME")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
}

fn is_valid_unix_username(username: &str) -> bool {
    !username.is_empty()
        && username
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

#[cfg(unix)]
fn parse_passwd_home_for_username(passwd: &str, username: &str) -> Option<PathBuf> {
    // Intentionally skip malformed lines (fewer than 6 colon-separated fields)
    // rather than failing lookup so a stray entry does not hide later valid users.
    passwd
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .find_map(|line| {
            let mut parts = line.split(':');
            let user = parts.next()?;
            let home = parts.nth(4)?;
            (user == username && !home.is_empty())
                .then_some(home)
                .map(PathBuf::from)
        })
}

#[cfg(unix)]
fn passwd_home_for_username(username: &str) -> Option<PathBuf> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    parse_passwd_home_for_username(&passwd, username)
}

#[cfg(unix)]
fn lookup_home_for_username(username: &str) -> Option<PathBuf> {
    if current_username().as_deref() == Some(username) {
        return env_home_dir();
    }
    passwd_home_for_username(username)
}

#[cfg(not(unix))]
fn lookup_home_for_username(username: &str) -> Option<PathBuf> {
    if current_username().as_deref() == Some(username) {
        return env_home_dir();
    }
    None
}

fn real_home_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HERMES_REAL_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    #[cfg(unix)]
    let home = home.or_else(|| {
        current_username()
            .as_deref()
            .and_then(passwd_home_for_username)
    });
    home.or_else(env_home_dir)
}

fn ensure_profile_home_dir() -> Option<PathBuf> {
    let home = hermes_home_dir()?.join("home");
    if std::fs::create_dir_all(&home).is_ok() {
        Some(home)
    } else {
        None
    }
}

fn subprocess_home_for_mode(mode: TerminalHomeMode) -> Option<PathBuf> {
    match mode {
        TerminalHomeMode::Auto | TerminalHomeMode::Real => real_home_dir(),
        TerminalHomeMode::Profile => ensure_profile_home_dir().or_else(real_home_dir),
    }
}

/// Asks the profile's tool guard about a command before it runs. Returns the
/// folder it was judged in, which the caller must run it in: `workdir`
/// resolved once, or None for this process's folder.
async fn guard_command(
    command: &str,
    workdir: Option<&str>,
) -> Result<Option<PathBuf>, AgentError> {
    let workdir = workdir.map(resolve_path).transpose()?;
    let cwd = workdir.clone().unwrap_or_else(|| PathBuf::from("."));
    hermes_config::tool_guard::check_command(command, &cwd)
        .await
        .map_err(AgentError::ToolExecution)?;
    if let Some(path) = &workdir {
        if let Some(reason) = missing_workdir_error(path).await {
            return Err(AgentError::ToolExecution(reason));
        }
    }
    Ok(workdir)
}

async fn missing_workdir_error(path: &std::path::Path) -> Option<String> {
    let error = tokio::fs::symlink_metadata(path).await.err()?;
    if error.kind() != std::io::ErrorKind::NotFound {
        return None;
    }

    let mut message = format!("Working directory {path:?} is missing. Command did not run.");
    if path.is_absolute() {
        for parent in path.ancestors().skip(1) {
            if parent.parent().is_none() {
                break;
            }
            match tokio::fs::symlink_metadata(parent).await {
                Ok(metadata) if metadata.is_dir() => {
                    message.push_str(&format!(" Retry with an explicit workdir of {parent:?}."));
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                _ => break,
            }
        }
    }
    Some(message)
}

/// Where the local backend looks for `input`: `~` is a home folder, and a relative path starts at
/// `TERMINAL_CWD` or, without it, stays relative to this process's folder.
pub fn resolve_path(input: &str) -> Result<PathBuf, AgentError> {
    if !input.starts_with('~') {
        let path = PathBuf::from(input);
        if path.is_absolute() {
            return Ok(path);
        }
        if let Some(cwd) = std::env::var_os("TERMINAL_CWD").filter(|cwd| !cwd.is_empty()) {
            return Ok(PathBuf::from(cwd).join(path));
        }
        return Ok(path);
    }

    let rest = &input[1..];
    if rest.is_empty() {
        return env_home_dir().ok_or_else(|| AgentError::Io("Failed to resolve home dir".into()));
    }

    if rest.starts_with('/') {
        let home =
            env_home_dir().ok_or_else(|| AgentError::Io("Failed to resolve home dir".into()))?;
        let suffix = rest.trim_start_matches('/');
        return Ok(if suffix.is_empty() {
            home
        } else {
            home.join(suffix)
        });
    }

    // ~username or ~username/path. For security, only allow traditional
    // username characters so malicious payloads cannot pass through.
    let (username, suffix) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx + 1..]),
        None => (rest, ""),
    };

    if !is_valid_unix_username(username) {
        return Ok(PathBuf::from(input));
    }

    if let Some(home) = lookup_home_for_username(username) {
        return Ok(if suffix.is_empty() {
            home
        } else {
            home.join(suffix)
        });
    }

    Ok(PathBuf::from(input))
}

#[cfg(unix)]
use hermes_core::subprocess_env::{
    is_always_strip_env_key, normalize_subprocess_path, CREDENTIAL_PATTERN_EXCEPTIONS,
    OP_SESSION_ENV_PREFIX, SUBPROCESS_ALWAYS_STRIP_KEYS, SUBPROCESS_ENV_BLOCKLIST_EXACT,
    SUBPROCESS_ENV_BLOCKLIST_PREFIXES,
};
use hermes_core::subprocess_env::{
    is_forceable_subprocess_env_key, normalize_env_passthrough_name,
    parse_subprocess_env_passthrough, should_strip_subprocess_env_key, warn_withheld_by_pattern,
    SUBPROCESS_ENV_FORCE_PREFIX, SUBPROCESS_ENV_FORCE_TARGETS_VAR, SUBPROCESS_ENV_PASSTHROUGH_VAR,
};

fn should_strip_subprocess_env(key: &str) -> bool {
    should_strip_subprocess_env_key(key, false)
}

/// Whether `_HERMES_FORCE_<target>` may put `target` back: delegates to the shared
/// `hermes-core` predicate so both backends enforce identical Tier-1 and control-var guards.
fn is_forceable_subprocess_env(target: &str) -> bool {
    is_forceable_subprocess_env_key(target)
}

pub(crate) fn subprocess_env_passthrough_set(configured: &[String]) -> BTreeSet<String> {
    let mut values = std::env::var(SUBPROCESS_ENV_PASSTHROUGH_VAR)
        .ok()
        .map(|raw| parse_subprocess_env_passthrough(&raw))
        .unwrap_or_default();
    values.extend(
        configured
            .iter()
            .filter_map(|name| normalize_env_passthrough_name(name)),
    );
    values
}

fn is_subprocess_env_passthrough(key: &str, passthrough: &BTreeSet<String>) -> bool {
    passthrough.contains(key)
}

#[cfg(unix)]
fn append_shell_prefix_cleanup(snippet: &mut String) {
    snippet.push_str("for __hermes_env in $(env | sed 's/=.*//'); do case \"$__hermes_env\" in ");
    snippet.push_str(OP_SESSION_ENV_PREFIX);
    snippet.push_str("*|");
    snippet.push_str(SUBPROCESS_ENV_FORCE_PREFIX);
    snippet.push_str("*) unset \"$__hermes_env\" ;; ");
    for (idx, prefix) in SUBPROCESS_ENV_BLOCKLIST_PREFIXES
        .iter()
        .filter(|prefix| **prefix != OP_SESSION_ENV_PREFIX)
        .enumerate()
    {
        if idx > 0 {
            snippet.push('|');
        }
        snippet.push_str(prefix);
        snippet.push('*');
    }
    snippet.push_str(") case \" ${HERMES_SUBPROCESS_FORCE_TARGETS:-} ${HERMES_SUBPROCESS_ENV_PASSTHROUGH:-} \" in *\" $__hermes_env \"*) ;; *) unset \"$__hermes_env\" ;; esac ;; esac; done; unset __hermes_env; ");
}

/// The credential name pattern of `should_strip_subprocess_env_key` as shell, for names an init
/// file exported. In the C locale, so a value that is not UTF-8 does not stop `sed`.
#[cfg(unix)]
fn append_shell_pattern_cleanup(snippet: &mut String) {
    snippet.push_str(
        r"for __hermes_env in $(env | LC_ALL=C sed -n 's/^\([A-Z_][A-Z0-9_]*\)=.*/\1/p' ",
    );
    snippet.push_str("| command grep -E '(KEY|TOKEN|SECRET|PASSWORD)(_|$)|(^|_)(PASSWD|PASSPHRASE|CREDENTIALS?|PAT)(_|$)|(^|_)(PASS|AUTH|AUTHORIZATION|COOKIE)_*$|[A-Z0-9]_+PWD_*$' ");
    snippet.push_str("| command grep -Ev '(^|_)(PATH|FILE|DIR|ENV|URL|ID|ENDPOINT|TYPE|SECONDS|STDOUT|AT|IN)_*$|^GIT_CONFIG_KEY_[0-9]+$|^HERMES_SESSION_KEY$|^(");
    snippet.push_str(&CREDENTIAL_PATTERN_EXCEPTIONS.join("|"));
    snippet.push_str(")$'); do case \" ${HERMES_SUBPROCESS_FORCE_TARGETS:-} ${HERMES_SUBPROCESS_ENV_PASSTHROUGH:-} \" in *\" $__hermes_env \"*) ;; *) unset \"$__hermes_env\" ;; esac; done; unset __hermes_env; ");
}

// Shell init files and the in-shell cleanup run only on Unix; see
// `with_login_profile_sources`.
#[cfg(unix)]
fn shell_env_cleanup_snippet(configured_passthrough: &[String]) -> String {
    let mut snippet = String::new();
    let configured_passthrough = configured_passthrough
        .iter()
        .filter_map(|name| normalize_env_passthrough_name(name))
        .collect::<Vec<_>>()
        .join(" ");
    if !configured_passthrough.is_empty() {
        snippet.push_str(
            "HERMES_SUBPROCESS_ENV_PASSTHROUGH=\"${HERMES_SUBPROCESS_ENV_PASSTHROUGH:-} ",
        );
        snippet.push_str(&configured_passthrough);
        snippet.push_str("\"; ");
    }
    // Unconditionally unset every Tier-1 secret (including 1Password vault keys and
    // kanban bindings, while preserving HERMES_KANBAN_WORKER_SCOPE) regardless of
    // HERMES_SUBPROCESS_ENV_PASSTHROUGH or HERMES_SUBPROCESS_FORCE_TARGETS.
    snippet.push_str("unset");
    for key in SUBPROCESS_ALWAYS_STRIP_KEYS {
        snippet.push(' ');
        snippet.push_str(key);
    }
    snippet.push_str("; ");
    append_shell_prefix_cleanup(&mut snippet);
    for key in SUBPROCESS_ENV_BLOCKLIST_EXACT
        .iter()
        .filter(|key| !is_always_strip_env_key(key))
    {
        snippet.push_str("case \" ${HERMES_SUBPROCESS_FORCE_TARGETS:-} ${HERMES_SUBPROCESS_ENV_PASSTHROUGH:-} \" in *\" ");
        snippet.push_str(key);
        snippet.push_str(" \"*) ;; *) unset ");
        snippet.push_str(key);
        snippet.push_str(" ;; esac; ");
    }
    append_shell_pattern_cleanup(&mut snippet);
    snippet.push_str("unset ");
    snippet.push_str(SUBPROCESS_ENV_FORCE_TARGETS_VAR);
    snippet.push(' ');
    snippet.push_str(SUBPROCESS_ENV_PASSTHROUGH_VAR);
    snippet.push_str("; ");
    snippet
}

fn parse_shell_init_list(value: &str) -> Vec<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.starts_with('[') {
        if let Ok(values) = serde_json::from_str::<Vec<String>>(trimmed) {
            return values
                .into_iter()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .collect();
        }
    }
    let delimiter = if trimmed.contains(',') { ',' } else { ':' };
    trimmed
        .split(delimiter)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn bool_env_or_default(name: &str, default: bool) -> bool {
    let Some(value) = std::env::var(name).ok() else {
        return default;
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}

fn terminal_config_from_env() -> (Vec<String>, bool, TerminalHomeMode, Vec<String>) {
    let explicit = std::env::var("TERMINAL_SHELL_INIT_FILES")
        .ok()
        .map(|v| parse_shell_init_list(&v))
        .unwrap_or_default();
    let auto_source_bashrc = bool_env_or_default("TERMINAL_AUTO_SOURCE_BASHRC", true);
    let home_mode = std::env::var("TERMINAL_HOME_MODE")
        .ok()
        .and_then(|v| TerminalHomeMode::from_env_name(&v))
        .unwrap_or_default();
    let env_passthrough = std::env::var(SUBPROCESS_ENV_PASSTHROUGH_VAR)
        .ok()
        .map(|v| parse_subprocess_env_passthrough(&v).into_iter().collect())
        .unwrap_or_default();
    (explicit, auto_source_bashrc, home_mode, env_passthrough)
}

#[cfg(unix)]
fn expand_env_refs(input: &str) -> String {
    let mut output = String::new();
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        output.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find('}') else {
            output.push_str(&rest[start..]);
            return output;
        };
        let name = &after_open[..end];
        if !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            if let Ok(value) = std::env::var(name) {
                output.push_str(&value);
            }
        } else {
            output.push_str("${");
            output.push_str(name);
            output.push('}');
        }
        rest = &after_open[end + 1..];
    }
    output.push_str(rest);
    output
}

#[cfg(unix)]
fn shell_home_dir(home_override: Option<&std::path::Path>) -> Option<PathBuf> {
    home_override.map(PathBuf::from).or_else(env_home_dir)
}

#[cfg(unix)]
fn expand_shell_init_path(input: &str, home_override: Option<&std::path::Path>) -> PathBuf {
    expand_shell_init_path_with_home(input, shell_home_dir(home_override).as_deref())
}

#[cfg(unix)]
fn expand_shell_init_path_with_home(input: &str, home: Option<&std::path::Path>) -> PathBuf {
    let expanded = expand_env_refs(input.trim());
    if expanded == "~" {
        return home
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(expanded));
    }
    if let Some(rest) = expanded.strip_prefix("~/") {
        if let Some(home) = home {
            return home.join(rest);
        }
    }
    PathBuf::from(expanded)
}

#[cfg(unix)]
fn resolve_existing_shell_init_files(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    paths.into_iter().filter(|p| p.is_file()).collect()
}

#[cfg(unix)]
fn auto_shell_init_candidates(
    shell: &str,
    home_override: Option<&std::path::Path>,
) -> Vec<PathBuf> {
    auto_shell_init_candidates_with_home(shell, shell_home_dir(home_override).as_deref())
}

#[cfg(unix)]
fn auto_shell_init_candidates_with_home(
    shell: &str,
    home: Option<&std::path::Path>,
) -> Vec<PathBuf> {
    let Some(home) = home else {
        return Vec::new();
    };
    match shell {
        "zsh" => [".zshenv", ".zprofile", ".zshrc", ".profile"]
            .into_iter()
            .map(|file| home.join(file))
            .collect(),
        _ => [".profile", ".bash_profile", ".bashrc"]
            .into_iter()
            .map(|file| home.join(file))
            .collect(),
    }
}

#[cfg(unix)]
fn resolve_shell_init_files_for_shell(
    shell: &str,
    explicit_files: &[String],
    auto_source_bashrc: bool,
    home_override: Option<&std::path::Path>,
) -> Vec<PathBuf> {
    if !explicit_files.is_empty() {
        return resolve_existing_shell_init_files(
            explicit_files
                .iter()
                .map(|path| expand_shell_init_path(path.as_str(), home_override)),
        );
    }
    if !auto_source_bashrc {
        return Vec::new();
    }
    resolve_existing_shell_init_files(auto_shell_init_candidates(shell, home_override))
}

#[cfg(unix)]
fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(unix)]
fn shell_source_prelude(files: &[PathBuf]) -> String {
    let mut prelude = String::new();
    if files.is_empty() {
        return prelude;
    }
    prelude.push_str("set +e; ");
    for file in files {
        let quoted = shell_single_quote(&file.to_string_lossy());
        prelude.push_str("[ -r ");
        prelude.push_str(&quoted);
        prelude.push_str(" ] && . ");
        prelude.push_str(&quoted);
        prelude.push_str(" || true; ");
    }
    prelude
}

#[cfg(unix)]
fn apply_shell_cleanup_metadata(
    cmd: &mut TokioCommand,
    forced_targets: &[String],
    passthrough: BTreeSet<String>,
) {
    if forced_targets.is_empty() {
        cmd.env_remove(SUBPROCESS_ENV_FORCE_TARGETS_VAR);
    } else {
        cmd.env(SUBPROCESS_ENV_FORCE_TARGETS_VAR, forced_targets.join(" "));
    }
    if passthrough.is_empty() {
        cmd.env_remove(SUBPROCESS_ENV_PASSTHROUGH_VAR);
    } else {
        cmd.env(
            SUBPROCESS_ENV_PASSTHROUGH_VAR,
            passthrough.into_iter().collect::<Vec<_>>().join(" "),
        );
    }
}

#[cfg(not(unix))]
fn apply_shell_cleanup_metadata(
    cmd: &mut TokioCommand,
    _forced_targets: &[String],
    _passthrough: BTreeSet<String>,
) {
    cmd.env_remove(SUBPROCESS_ENV_FORCE_TARGETS_VAR);
    cmd.env_remove(SUBPROCESS_ENV_PASSTHROUGH_VAR);
}

fn scrub_subprocess_env(cmd: &mut TokioCommand, configured_passthrough: &[String]) {
    let passthrough = subprocess_env_passthrough_set(configured_passthrough);
    let mut forced = Vec::new();
    // `std::env::vars` panics on a name or value that is not UTF-8. Such a
    // name is judged by its lossy form, so a secret-like one is still removed.
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if let Some(target) = name.strip_prefix(SUBPROCESS_ENV_FORCE_PREFIX) {
            cmd.env_remove(&key);
            if is_forceable_subprocess_env(target) {
                if let (Some(_), Ok(value)) = (key.to_str(), std::env::var(&key)) {
                    forced.push((target.to_string(), value));
                }
            }
        } else if should_strip_subprocess_env(&name)
            && !is_subprocess_env_passthrough(&name, &passthrough)
        {
            cmd.env_remove(&key);
            warn_withheld_by_pattern(&name);
        }
    }
    let forced_targets: Vec<String> = forced.iter().map(|(target, _)| target.clone()).collect();
    for (target, value) in forced {
        cmd.env(target, value);
    }
    apply_shell_cleanup_metadata(cmd, &forced_targets, passthrough);

    // Windows keeps the inherited PATH. `SANE_PATH_ENTRIES` are POSIX
    // directories (`/usr/bin` would search `C:\usr\bin`), and a `:`-joined
    // list hides every Windows directory from the shell.
    #[cfg(unix)]
    {
        let normalized_path = normalize_subprocess_path(std::env::var("PATH").ok().as_deref());
        cmd.env("PATH", normalized_path);
    }
}

fn apply_subprocess_home_policy(cmd: &mut TokioCommand, subprocess_home: Option<&PathBuf>) {
    if let Some(real_home) = real_home_dir() {
        cmd.env("HERMES_REAL_HOME", real_home);
    }
    if let Some(home) = subprocess_home {
        cmd.env("HOME", home);
    }
}

fn with_login_profile_sources(
    command: &str,
    explicit_files: &[String],
    auto_source_bashrc: bool,
    env_passthrough: &[String],
    subprocess_home: Option<&std::path::Path>,
) -> String {
    #[cfg(unix)]
    {
        let cleanup = shell_env_cleanup_snippet(env_passthrough);
        let bash_prelude = shell_source_prelude(&resolve_shell_init_files_for_shell(
            "bash",
            explicit_files,
            auto_source_bashrc,
            subprocess_home,
        ));
        let zsh_prelude = shell_source_prelude(&resolve_shell_init_files_for_shell(
            "zsh",
            explicit_files,
            auto_source_bashrc,
            subprocess_home,
        ));
        // The command goes into the script once, as a variable each branch
        // appends. With a copy per shell branch, the one `sh -c` argument
        // held the command 2 or 3 times and passed Linux's 128 KiB cap on a
        // single argument for commands of about 40,000 characters.
        let command_var = shell_single_quote(command);
        let bash_setup = shell_single_quote(&format!("{bash_prelude}{cleanup}"));
        let zsh_setup = shell_single_quote(&format!("{zsh_prelude}{cleanup}"));
        let bash_command = format!("{bash_setup}\"$__hermes_command\"");
        let zsh_command = format!("{zsh_setup}\"$__hermes_command\"");
        let preferred_shell = std::env::var("SHELL")
            .ok()
            .and_then(|raw| {
                std::path::Path::new(raw.trim())
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.to_ascii_lowercase())
            })
            .filter(|name| matches!(name.as_str(), "bash" | "zsh"));
        let preferred_branch = match preferred_shell.as_deref() {
            Some("zsh") => {
                format!("if command -v zsh >/dev/null 2>&1; then exec zsh -lc {zsh_command}; fi; ")
            }
            Some("bash") => format!(
                "if command -v bash >/dev/null 2>&1; then exec bash -lc {bash_command}; fi; "
            ),
            _ => String::new(),
        };
        format!(
            "__hermes_command={command_var}; {preferred_branch}if command -v bash >/dev/null 2>&1; then exec bash -lc {bash_command}; \
elif command -v zsh >/dev/null 2>&1; then exec zsh -lc {zsh_command}; \
else printf '%s\n' \"Hermes could not find bash or zsh in PATH. Run 'exec zsh -l' or set your default shell where env vars are available.\" >&2; exit 127; fi"
        )
    }
    #[cfg(not(unix))]
    {
        let _ = explicit_files;
        let _ = auto_source_bashrc;
        let _ = env_passthrough;
        let _ = subprocess_home;
        command.to_string()
    }
}

/// CreateProcess takes at most 32,767 UTF-16 units for the whole command
/// line, and quoting can double a script, so a longer script goes to a file.
#[cfg(windows)]
const WINDOWS_INLINE_SCRIPT_MAX_UTF16: usize = 16_000;

#[cfg(windows)]
fn create_temp_script_in(
    dir: &std::path::Path,
    script: &str,
) -> Result<tempfile::TempPath, AgentError> {
    use std::io::Write;

    let script_error = |e: std::io::Error| {
        AgentError::Io(format!("Failed to write the command to a script file: {e}"))
    };
    // Owner-only from creation, so a shared `TEMP` lets no other local
    // user read the command, nor one left behind by a crash.
    let mut file = tempfile::Builder::new()
        .prefix("hermes-command-")
        .suffix(".sh")
        .make_in(dir, hermes_config::owner_only::create_new)
        .map_err(script_error)?;
    file.write_all(script.as_bytes()).map_err(script_error)?;
    Ok(file.into_temp_path())
}

/// `sh -c <script>`, or on Windows `sh <file>` when the script is too long
/// for a command line. Keep the returned file until the shell has exited.
fn shell_command(script: &str) -> Result<(TokioCommand, Option<tempfile::TempPath>), AgentError> {
    shell_command_from(posix_shell("sh"), script)
}

fn shell_command_from(
    shell: std::io::Result<String>,
    script: &str,
) -> Result<(TokioCommand, Option<tempfile::TempPath>), AgentError> {
    let shell = shell.map_err(|e| AgentError::Io(format!("Failed to spawn command: {e}")))?;
    let mut cmd = TokioCommand::new(shell);
    #[cfg(windows)]
    if script.encode_utf16().count() > WINDOWS_INLINE_SCRIPT_MAX_UTF16 {
        let path = create_temp_script_in(&std::env::temp_dir(), script)?;
        cmd.arg(&*path);
        return Ok((cmd, Some(path)));
    }
    cmd.arg("-c").arg(script);
    Ok((cmd, None))
}

fn rewrite_compound_background(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut pending_heredocs: std::collections::VecDeque<(String, bool)> =
        std::collections::VecDeque::new();
    let mut quote = None;
    let mut arith_parens = 0usize;
    for line in command.split_inclusive('\n') {
        let (body, newline) = line
            .strip_suffix('\n')
            .map(|body| (body, "\n"))
            .unwrap_or((line, ""));
        if let Some((delim, strip_tabs)) = pending_heredocs.front() {
            let trimmed = body.trim_end_matches('\r');
            let candidate = if *strip_tabs {
                trimmed.trim_start_matches('\t')
            } else {
                trimmed
            };
            if candidate == delim {
                pending_heredocs.pop_front();
            }
            out.push_str(body);
            out.push_str(newline);
            continue;
        }
        collect_heredoc_delimiters(body, &mut quote, &mut arith_parens, &mut pending_heredocs);
        out.push_str(&rewrite_compound_background_line(body));
        out.push_str(newline);
    }
    out
}

fn parse_heredoc_operator(
    bytes: &[u8],
    mut i: usize,
    pending: &mut std::collections::VecDeque<(String, bool)>,
) -> usize {
    if bytes.get(i + 2) == Some(&b'<') {
        return i + 3;
    }
    i += 2;
    let strip_tabs = bytes.get(i) == Some(&b'-');
    i += usize::from(strip_tabs);
    while bytes.get(i).is_some_and(|c| matches!(c, b' ' | b'\t')) {
        i += 1;
    }
    let (delim, next_i) = parse_heredoc_word(bytes, i);
    if !delim.is_empty() {
        pending.push_back((delim, strip_tabs));
    }
    next_i
}

fn step_heredoc_quote(bytes: &[u8], i: usize, quote: &mut Option<u8>) -> Option<usize> {
    let b = bytes[i];
    if let Some(q) = *quote {
        if q == b'"' && b == b'\\' && i + 1 < bytes.len() {
            return Some(i + 2);
        }
        if b == q {
            *quote = None;
        }
        return Some(i + 1);
    }
    if b == b'\\' && i + 1 < bytes.len() {
        return Some(i + 2);
    }
    if matches!(b, b'\'' | b'"') {
        *quote = Some(b);
        return Some(i + 1);
    }
    None
}

fn is_shell_token_boundary(bytes: &[u8], i: usize) -> bool {
    i == 0
        || bytes[i - 1].is_ascii_whitespace()
        || matches!(bytes[i - 1], b';' | b'&' | b'|' | b'(' | b')')
}

fn collect_heredoc_delimiters(
    line: &str,
    quote: &mut Option<u8>,
    arith_parens: &mut usize,
    pending: &mut std::collections::VecDeque<(String, bool)>,
) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next_i) = step_heredoc_quote(bytes, i, quote) {
            i = next_i;
            continue;
        }
        let b = bytes[i];
        if b == b'#' && is_shell_token_boundary(bytes, i) {
            break;
        }
        if bytes[i..].starts_with(b"$((") {
            *arith_parens += 2;
            i += 3;
            continue;
        }
        if bytes[i..].starts_with(b"((") && is_shell_token_boundary(bytes, i) {
            *arith_parens += 2;
            i += 2;
            continue;
        }
        if *arith_parens > 0 {
            if b == b'(' {
                *arith_parens += 1;
            } else if b == b')' {
                *arith_parens -= 1;
            }
            i += 1;
            continue;
        }
        if b == b'<' && bytes.get(i + 1) == Some(&b'<') {
            i = parse_heredoc_operator(bytes, i, pending);
            continue;
        }
        i += 1;
    }
}

fn parse_heredoc_word(bytes: &[u8], mut i: usize) -> (String, usize) {
    let mut word = Vec::new();
    let mut quote = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if q == b'"'
                && b == b'\\'
                && i + 1 < bytes.len()
                && matches!(bytes[i + 1], b'"' | b'\\')
            {
                word.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            } else {
                word.push(b);
            }
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            word.push(bytes[i + 1]);
            i += 2;
            continue;
        }
        if matches!(b, b'\'' | b'"') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() || matches!(b, b';' | b'|' | b'&' | b'<' | b'>' | b'(' | b')') {
            break;
        }
        word.push(b);
        i += 1;
    }
    (String::from_utf8_lossy(&word).into_owned(), i)
}

fn rewrite_compound_background_line(line: &str) -> String {
    if line.trim_start().starts_with('#') {
        return line.to_string();
    }
    let Some(amp_idx) = trailing_background_ampersand(line) else {
        return line.to_string();
    };
    let Some(op) = last_top_level_chain_operator(line, amp_idx) else {
        return line.to_string();
    };

    let tail = &line[op.end..amp_idx];
    let tail_start = amp_idx - tail.trim_start().len();
    if line[tail_start..amp_idx].trim().is_empty() {
        return line.to_string();
    }

    let mut rewritten = String::with_capacity(line.len() + 4);
    rewritten.push_str(&line[..tail_start]);
    rewritten.push_str("{ ");
    rewritten.push_str(&line[tail_start..=amp_idx]);
    rewritten.push_str(" }");
    rewritten.push_str(&line[amp_idx + 1..]);
    rewritten
}

#[derive(Clone, Copy)]
struct ChainOperator {
    end: usize,
}

fn trailing_background_ampersand(line: &str) -> Option<usize> {
    let mut idx = line.len();
    while idx > 0 {
        let (prev, ch) = line[..idx].char_indices().next_back()?;
        if !ch.is_whitespace() {
            idx = prev;
            break;
        }
        idx = prev;
    }
    if line[idx..].chars().next()? != '&' || is_escaped(line, idx) {
        return None;
    }
    if idx > 0 && line[..idx].ends_with('&') {
        return None;
    }
    Some(idx)
}

fn is_escaped(input: &str, idx: usize) -> bool {
    let backslashes = input[..idx]
        .chars()
        .rev()
        .take_while(|&c| c == '\\')
        .count();
    backslashes % 2 == 1
}

/// Backtick extraction removes one backslash before the inner command is
/// parsed. A closing backtick is still escaped using the outer command's
/// raw backslash run.
fn is_escaped_for_scan(input: &str, idx: usize, backtick_context: bool) -> bool {
    let backslashes = input[..idx]
        .chars()
        .rev()
        .take_while(|&c| c == '\\')
        .count();
    let effective = if backtick_context && !input[idx..].starts_with('`') {
        backslashes.saturating_sub(1)
    } else {
        backslashes
    };
    effective % 2 == 1
}

/// One quoting/grouping context. Context 0 is the command line itself; each
/// `$(...)` pushes a fresh context so quotes and parentheses inside one
/// substitution never leak into its parent, and a literal `)` inside a string
/// within a substitution cannot close the substitution early. `delim` records
/// what closes this context: `)` for `$(` substitutions, a backtick for
/// legacy `` `...` `` substitutions, and `None` for the command line.
struct ScanContext {
    single: bool,
    ansi_c: bool,
    double: bool,
    paren_depth: usize,
    /// Open `${...}` expansions in this context: their default values may
    /// contain `)` or `}` and only the matching `}` ends them.
    expansion_depth: usize,
    /// Open `case ... esac` blocks: their arm patterns end in `)`, which must
    /// not be mistaken for a context delimiter until `esac` closes the block.
    case_depth: usize,
    /// Whether the next shell word can be a reserved word. This is local to
    /// each substitution context, so `echo case` is not a `case` command.
    command_start: bool,
    delim: Option<u8>,
}

impl Default for ScanContext {
    fn default() -> Self {
        Self {
            single: false,
            ansi_c: false,
            double: false,
            paren_depth: 0,
            expansion_depth: 0,
            case_depth: 0,
            command_start: true,
            delim: None,
        }
    }
}

/// Legacy backtick substitutions alternate open/close like quotes: the first
/// unescaped backtick pushes a context closed by the next one, so the quotes
/// and operators inside belong to the substitution instead of the surrounding
/// word.
fn toggle_backtick_context(contexts: &mut Vec<ScanContext>) {
    let top_is_backtick = contexts
        .last()
        .is_some_and(|ctx| ctx.delim == Some(b'`'));
    if top_is_backtick {
        contexts.pop();
    } else {
        contexts.push(ScanContext {
            delim: Some(b'`'),
            ..ScanContext::default()
        });
    }
}

/// True when `word` starts at `start` as a whole shell word, so `case` and
/// `esac` keywords are not matched inside longer tokens or expansions.
fn is_shell_word(line: &str, start: usize, word: &str) -> bool {
    let end = start + word.len();
    let not_word_char = |c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '{'));
    line.get(start..end) == Some(word)
        && line[..start].chars().next_back().is_none_or(not_word_char)
        && line[end..].chars().next().is_none_or(not_word_char)
}

fn is_shell_reserved_word(
    line: &str,
    start: usize,
    word: &str,
    command_start: bool,
) -> bool {
    command_start && is_shell_word(line, start, word)
}

/// Track whether the next word starts a command. Quotes and expansions are
/// marked as word content by their opening character; control operators start
/// a new command position.
fn note_command_position(context: &mut ScanContext, ch: char) {
    if ch.is_whitespace() {
        return;
    }
    context.command_start = matches!(ch, ';' | '&' | '|' | '(' | ')');
}

fn last_top_level_chain_operator(line: &str, stop: usize) -> Option<ChainOperator> {
    let mut last = None;
    let mut contexts = vec![ScanContext::default()];
    let mut iter = line[..stop].char_indices().peekable();

    while let Some((idx, ch)) = iter.next() {
        let command_start = contexts.last().expect("scan context").command_start;
        let backtick_context = contexts
            .last()
            .is_some_and(|context| context.delim == Some(b'`'));
        let quote_active = contexts.last().is_some_and(|context| {
            context.single || context.ansi_c || context.double
        });
        let in_expansion = contexts
            .last()
            .is_some_and(|context| context.expansion_depth > 0);
        let escaped = is_escaped_for_scan(line, idx, backtick_context);
        if !quote_active && !in_expansion && !escaped {
            note_command_position(contexts.last_mut().expect("scan context"), ch);
        }

        // Quote-state dispatch uses short-lived borrows: the match below
        // pushes and pops contexts, so no borrow may span those.
        // Inside plain single quotes the shell does no escape processing: a
        // backslash before the closing quote stays literal, so check the
        // quote state before the escape rule (Fixes #1922).
        if contexts.last().expect("scan context").single {
            if ch == '\'' {
                contexts.last_mut().expect("scan context").single = false;
            }
            continue;
        }
        // The escape rule applies everywhere else, including ANSI-C `$'...'`
        // (where `\'` stays inside the string) and double quotes.
        if escaped {
            continue;
        }
        if contexts.last().expect("scan context").ansi_c {
            if ch == '\'' {
                contexts.last_mut().expect("scan context").ansi_c = false;
            }
            continue;
        }
        if contexts.last().expect("scan context").double {
            if ch == '"' {
                contexts.last_mut().expect("scan context").double = false;
                continue;
            }
            if ch == '$' && iter.peek().is_some_and(|(_, next)| *next == '(') {
                contexts.push(ScanContext {
                    delim: Some(b')'),
                    ..ScanContext::default()
                });
                iter.next();
                continue;
            }
            if ch == '`' {
                toggle_backtick_context(&mut contexts);
                continue;
            }
            // A `)` reached with this context's quotes open is inside its
            // string, so it is literal; only the unquoted `)` below can close
            // a substitution. The match arm handles that (Fixes #1923).
            continue;
        }

        match ch {
            '\'' => {
                // `$'...'` is ANSI-C quoting: the escape rule above applies,
                // so `\'` stays inside the string; a plain `'...'` closes at
                // the first quote. A `\$` before the quote is an escaped
                // dollar, so the quote is plain.
                let ansi_c = idx > 0
                    && line[..idx].ends_with('$')
                    && !is_escaped(line, idx - 1);
                if ansi_c {
                    contexts.last_mut().expect("scan context").ansi_c = true;
                } else {
                    contexts.last_mut().expect("scan context").single = true;
                }
            }
            '"' => contexts.last_mut().expect("scan context").double = true,
            '`' => toggle_backtick_context(&mut contexts),
            '$' if iter.peek().is_some_and(|(_, next)| *next == '(') => {
                contexts.push(ScanContext {
                    delim: Some(b')'),
                    ..ScanContext::default()
                });
                iter.next();
            }
            '$' if iter.peek().is_some_and(|(_, next)| *next == '{') => {
                contexts
                    .last_mut()
                    .expect("scan context")
                    .expansion_depth += 1;
            }
            '}' if contexts.last().expect("scan context").expansion_depth > 0 => {
                contexts.last_mut().expect("scan context").expansion_depth -= 1;
            }
            'c' if contexts.last().expect("scan context").expansion_depth == 0
                && is_shell_reserved_word(
                    line,
                    idx,
                    "case",
                    command_start,
                ) =>
            {
                contexts.last_mut().expect("scan context").case_depth += 1;
            }
            'e' if contexts.last().expect("scan context").expansion_depth == 0
                && is_shell_reserved_word(
                    line,
                    idx,
                    "esac",
                    command_start,
                ) =>
            {
                let ctx = contexts.last_mut().expect("scan context");
                if ctx.case_depth > 0 {
                    ctx.case_depth -= 1;
                }
            }
            // Grouping parens nest inside whichever context holds them; the
            // substitution's own '(' was consumed by the push above, so its
            // matching ')' arrives at paren_depth 0 and pops the context.
            // Parentheses in a ${...} default value are literal word text.
            '(' if contexts.last().expect("scan context").expansion_depth == 0 => {
                contexts.last_mut().expect("scan context").paren_depth += 1
            }
            ')' if contexts.last().expect("scan context").expansion_depth == 0
                && contexts.last().expect("scan context").paren_depth > 0 =>
            {
                contexts.last_mut().expect("scan context").paren_depth -= 1;
            }
            // Only a `$(...)` context pops on `)`, and only when no `${...}`
            // expansion or `case` block inside it is still open: their arm
            // patterns and default values may contain `)`.
            ')' if contexts.len() > 1
                && contexts.last().expect("scan context").delim == Some(b')')
                && contexts.last().expect("scan context").expansion_depth == 0
                && contexts.last().expect("scan context").case_depth == 0 =>
            {
                contexts.pop();
            }
            ';' if contexts.len() == 1
                && contexts.last().expect("scan context").paren_depth == 0 =>
            {
                last = None;
            }
            '|' if contexts.len() == 1
                && contexts.last().expect("scan context").paren_depth == 0 =>
            {
                if iter.peek().is_some_and(|(_, next)| *next == '|') {
                    iter.next();
                    last = Some(ChainOperator { end: idx + 2 });
                } else {
                    last = None;
                }
            }
            '&' if contexts.len() == 1
                && contexts.last().expect("scan context").paren_depth == 0
                && iter.peek().is_some_and(|(_, next)| *next == '&') =>
            {
                iter.next();
                last = Some(ChainOperator { end: idx + 2 });
            }
            _ => {}
        }
    }
    last
}

#[cfg(all(test, unix))]
mod login_wrapper_size_tests {
    use super::*;

    #[test]
    fn login_wrapper_holds_the_command_once() {
        let wrapped = with_login_profile_sources("echo marker-7f3a", &[], true, &[], None);
        assert_eq!(wrapped.matches("marker-7f3a").count(), 1, "{wrapped}");
    }

    /// Linux caps one argument at 128 KiB (MAX_ARG_STRLEN). With a copy of
    /// the command for each login shell branch (2 or 3), a 70,000-character
    /// command passed it. macOS has no per-argument cap, so it runs on Linux.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_70000_character_command_runs_through_the_login_wrapper() {
        let command = format!("x={}; echo ${{#x}}", "a".repeat(70_000));
        let backend = LocalBackend::new(30, 1_048_576);
        let output = backend
            .execute_command(&command, None, None, false, false)
            .await
            .unwrap();
        assert_eq!(output.exit_code, 0, "stderr={}", output.stderr);
        assert_eq!(output.stdout.trim(), "70000");
    }
}

#[cfg(test)]
mod named_home_tests {
    use super::*;

    #[test]
    fn named_home_accepts_each_login_variable() {
        const EXPECTED_HOME: &str = "HERMES_TEST_NAMED_HOME_FIXTURE";
        const USER: &str = "wattle-fixture";
        if let Some(expected) = std::env::var_os(EXPECTED_HOME) {
            let home = PathBuf::from(expected);
            assert_eq!(resolve_path(&format!("~{USER}")).unwrap(), home);
            assert_eq!(
                resolve_path(&format!("~{USER}/notes.txt")).unwrap(),
                home.join("notes.txt")
            );
            return;
        }

        let home = tempfile::tempdir().expect("fixture home");
        // Keep the isolated child runs in the parent coverage report.
        let profile = std::env::var_os("LLVM_PROFILE_FILE");
        let qualified = concat!(module_path!(), "::named_home_accepts_each_login_variable");
        let (_, test) = qualified.split_once("::").expect("test name");
        for (login, home_var) in [
            ("USER", "HOME"),
            ("LOGNAME", "HOME"),
            ("USERNAME", "USERPROFILE"),
        ] {
            let child = std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args(["--exact", test])
                .env_clear()
                .envs(profile.iter().map(|file| ("LLVM_PROFILE_FILE", file)))
                .envs([("USER", " "), ("LOGNAME", " "), ("USERNAME", " ")])
                .env(login, USER)
                .env(home_var, home.path())
                .env(EXPECTED_HOME, home.path())
                .output()
                .expect("run named-home test");
            let stdout = String::from_utf8_lossy(&child.stdout);
            assert!(
                child.status.success() && stdout.contains("1 passed"),
                "{login}: {stdout}"
            );
        }
    }
}

#[cfg(test)]
#[path = "env_shell_force_tests.rs"]
mod env_shell_force_tests;
