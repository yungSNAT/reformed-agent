// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Code execution tool: run local non-Python snippets through hermes_tools RPC.

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_core::windows_shell::{
    find_path_key, has_path_segment_ci, is_local_absolute_path, join_segments, last_path_segment,
    resolve_windows_shell_or_default, split_path_entries, unquote_path_entry,
};
use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[path = "code_execution_limits.rs"]
mod limits;

pub(crate) use limits::resolve_effective_timeout;
pub use limits::{ToolCallBudget, DEFAULT_EXECUTION_TIMEOUT_SECS};

// ---------------------------------------------------------------------------
// CodeExecutionBackend trait
// ---------------------------------------------------------------------------

/// Backend for code execution operations.
#[async_trait]
pub trait CodeExecutionBackend: Send + Sync {
    /// Execute code and return the output.
    async fn execute(
        &self,
        code: &str,
        language: Option<&str>,
        timeout: Option<u64>,
    ) -> Result<String, ToolError>;

    /// Default execution timeout in seconds. A value of `0` disables the default deadline.
    fn default_timeout_secs(&self) -> u64 {
        DEFAULT_EXECUTION_TIMEOUT_SECS
    }

    /// Maximum nested tool calls allowed per execution, or `None` when unbounded.
    fn max_tool_calls(&self) -> Option<usize> {
        None
    }

    /// Execute code while recording nested tool-call dispatches and refusals in `budget`.
    async fn execute_with_budget(
        &self,
        code: &str,
        language: Option<&str>,
        timeout: Option<u64>,
        _budget: &mut ToolCallBudget,
    ) -> Result<String, ToolError> {
        self.execute(code, language, timeout).await
    }
}

// ---------------------------------------------------------------------------
// ExecuteCodeHandler
// ---------------------------------------------------------------------------

/// Tool for executing code in a sandboxed environment.
pub struct ExecuteCodeHandler {
    backend: Arc<dyn CodeExecutionBackend>,
}

impl ExecuteCodeHandler {
    pub fn new(backend: Arc<dyn CodeExecutionBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolHandler for ExecuteCodeHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let code = params
            .get("code")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'code' parameter".into()))?;

        let language = params
            .get("language")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ToolError::InvalidParams(
                    "Missing 'language' parameter; Python is not a default in Reformed Agent"
                        .into(),
                )
            })?;
        let timeout = limits::parse_timeout_param(params.get("timeout"))?;
        let mut budget = ToolCallBudget::new(self.backend.max_tool_calls());
        self.backend
            .execute_with_budget(code, Some(language), timeout, &mut budget)
            .await
            .map(|output| budget.decorate_output(output))
            .map_err(|error| budget.decorate_error(error))
    }

    fn schema(&self) -> ToolSchema {
        let default_timeout_secs = self.backend.default_timeout_secs();
        let max_tool_calls = self.backend.max_tool_calls();
        let mut props = IndexMap::new();
        props.insert(
            "code".into(),
            json!({
                "type": "string",
                "description": "The code to execute"
            }),
        );
        props.insert(
            "language".into(),
            json!({
                "type": "string",
                "description": "Programming language. Python execution is disabled in Reformed Agent's Rust-only runtime.",
                "enum": ["javascript", "typescript", "bash", "sh"]
            }),
        );
        props.insert(
            "timeout".into(),
            limits::timeout_param_schema(default_timeout_secs),
        );

        tool_schema(
            "execute_code",
            limits::format_tool_description(default_timeout_secs, max_tool_calls),
            JsonSchema::object(props, vec!["code".into(), "language".into()]),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MsixGitEntry {
    PackagedSubdir {
        rel: &'static [&'static str],
        has_direct_git: bool,
    },
    SharedAliasDir,
}

fn format_path_entry(path: &Path, sep: char) -> String {
    let raw = path.to_string_lossy();
    if raw.contains(sep) {
        format!("\"{raw}\"")
    } else {
        raw.into_owned()
    }
}

/// The `bash` to start for a command line. Windows searches its system folder
/// before `PATH`, where WSL's launcher answers to bare `bash`, so on Windows
/// this is the Git or MSYS2 `bash.exe` that `PATH` reaches, else `bash`.
pub fn host_bash() -> String {
    let env = std::env::var_os("PATH")
        .map(|path| BTreeMap::from([("PATH".to_string(), path.to_string_lossy().into_owned())]))
        .unwrap_or_default();
    resolve_windows_shell_or_default(
        "bash",
        "bash",
        &env,
        cfg!(windows).then_some(';'),
        Path::is_file,
    )
}

fn msix_git_bin_entry(dir: &Path, is_file: fn(&Path) -> bool) -> Option<MsixGitEntry> {
    let parent = dir.parent()?;
    let has_direct_git = is_file(&dir.join("git.exe"));
    if last_path_segment(&parent.to_string_lossy()).eq_ignore_ascii_case("usr")
        && (has_direct_git
            || parent
                .parent()
                .is_some_and(|root| is_file(&root.join("cmd").join("git.exe"))))
    {
        return Some(MsixGitEntry::PackagedSubdir {
            rel: &["usr", "bin"],
            has_direct_git,
        });
    }
    if has_direct_git || is_file(&parent.join("cmd").join("git.exe")) {
        return Some(MsixGitEntry::PackagedSubdir {
            rel: &["bin"],
            has_direct_git,
        });
    }
    None
}

fn msix_git_entry(entry: &str, is_file: fn(&Path) -> bool) -> Option<MsixGitEntry> {
    let clean = unquote_path_entry(entry);
    if !is_local_absolute_path(&clean) || !has_path_segment_ci(&clean, "WindowsApps") {
        return None;
    }
    let dir = Path::new(clean.as_ref());
    let last = last_path_segment(&clean);
    if last.eq_ignore_ascii_case("cmd") {
        return is_file(&dir.join("git.exe")).then_some(MsixGitEntry::PackagedSubdir {
            rel: &["cmd"],
            has_direct_git: true,
        });
    }
    if last.eq_ignore_ascii_case("bin") {
        return msix_git_bin_entry(dir, is_file);
    }
    if last.eq_ignore_ascii_case("WindowsApps") {
        return is_file(&dir.join("git.exe")).then_some(MsixGitEntry::SharedAliasDir);
    }
    None
}

fn is_verified_non_msix_git_root(root: &Path, is_file: fn(&Path) -> bool) -> bool {
    let text = root.to_string_lossy();
    is_local_absolute_path(&text)
        && !has_path_segment_ci(&text, "WindowsApps")
        && is_file(&root.join("cmd").join("git.exe"))
}

fn non_msix_git_root_from_entry(entry: &str, is_file: fn(&Path) -> bool) -> Option<PathBuf> {
    let clean = unquote_path_entry(entry);
    if !is_local_absolute_path(&clean) {
        return None;
    }
    let last = last_path_segment(&clean);
    if !last.eq_ignore_ascii_case("cmd") && !last.eq_ignore_ascii_case("bin") {
        return None;
    }
    let parent = Path::new(clean.as_ref()).parent()?;
    is_verified_non_msix_git_root(parent, is_file).then(|| parent.to_path_buf())
}

fn find_non_msix_git_root(
    entries: &[&str],
    env: &BTreeMap<String, String>,
    hermes_home: Option<&Path>,
    is_file: fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(root) = entries
        .iter()
        .find_map(|e| non_msix_git_root_from_entry(e, is_file))
    {
        return Some(root);
    }
    let home_dir = hermes_home.map(|home| home.join("tools").join("git"));
    let env_dirs = [
        ("ProgramFiles", &["Git"][..]),
        ("ProgramFiles(x86)", &["Git"][..]),
        ("LOCALAPPDATA", &["Programs", "Git"][..]),
    ]
    .into_iter()
    .filter_map(|(var, rel)| {
        let base = env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(var))
            .map(|(_, v)| v.as_str())?;
        Some(join_segments(
            Path::new(unquote_path_entry(base).as_ref()),
            rel,
        ))
    });
    home_dir
        .into_iter()
        .chain(env_dirs)
        .find(|root| is_verified_non_msix_git_root(root, is_file))
}

struct MsixRewriteCtx<'a> {
    root: &'a Path,
    cmd_entry: &'a str,
    sep: char,
    is_file: fn(&Path) -> bool,
    is_dir: fn(&Path) -> bool,
}

fn push_dedup_cmd(out: &mut Vec<String>, cmd_entry: &str) {
    let target = unquote_path_entry(cmd_entry);
    let target = target.trim_end_matches(['\\', '/']);
    if !out.iter().any(|p| {
        unquote_path_entry(p)
            .trim_end_matches(['\\', '/'])
            .eq_ignore_ascii_case(target)
    }) {
        out.push(cmd_entry.to_string());
    }
}

fn push_rewritten_msix_entry(
    out: &mut Vec<String>,
    entry: &str,
    kind: Option<MsixGitEntry>,
    ctx: &MsixRewriteCtx<'_>,
) {
    match kind {
        Some(MsixGitEntry::PackagedSubdir {
            rel,
            has_direct_git,
        }) => {
            let candidate = join_segments(ctx.root, rel);
            let usable = (ctx.is_dir)(&candidate)
                && (!has_direct_git || (ctx.is_file)(&candidate.join("git.exe")));
            if usable {
                out.push(format_path_entry(&candidate, ctx.sep));
            } else {
                if has_direct_git {
                    push_dedup_cmd(out, ctx.cmd_entry);
                }
                out.push(entry.to_string());
            }
        }
        Some(MsixGitEntry::SharedAliasDir) => {
            push_dedup_cmd(out, ctx.cmd_entry);
            out.push(entry.to_string());
        }
        None => out.push(entry.to_string()),
    }
}

/// Preserves `PATH` order while substituting inherited MSIX `WindowsApps` Git
/// directories with a verified non-`WindowsApps` Git root so external children
/// spawned by `execute_code` can invoke `git` without `Access is denied`.
pub(crate) fn apply_msix_git_path_in_env(
    env: &mut BTreeMap<String, String>,
    sep: Option<char>,
    hermes_home: Option<&Path>,
    is_file: fn(&Path) -> bool,
    is_dir: fn(&Path) -> bool,
) {
    let Some((sep, path_key)) = sep.zip(find_path_key(env, true)) else {
        return;
    };
    let path_val = env[&path_key].as_str();
    if !path_val.to_ascii_lowercase().contains("windowsapps") {
        return;
    }
    let entries = split_path_entries(path_val, sep);
    let kinds: Vec<Option<MsixGitEntry>> =
        entries.iter().map(|e| msix_git_entry(e, is_file)).collect();
    if kinds.iter().all(Option::is_none) {
        return;
    }
    let Some(root) = find_non_msix_git_root(&entries, env, hermes_home, is_file) else {
        return;
    };
    let cmd_entry = format_path_entry(&root.join("cmd"), sep);
    let ctx = MsixRewriteCtx {
        root: &root,
        cmd_entry: &cmd_entry,
        sep,
        is_file,
        is_dir,
    };
    let mut out = Vec::with_capacity(entries.len() + 1);
    for (entry, kind) in entries.iter().zip(kinds) {
        push_rewritten_msix_entry(&mut out, entry, kind, &ctx);
    }
    env.retain(|key, _| !key.eq_ignore_ascii_case("PATH"));
    env.insert(path_key, out.join(&sep.to_string()));
}

#[cfg(test)]
#[path = "code_execution_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "code_execution_limits_tests.rs"]
mod limits_tests;
