// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Gateway event-hook system.
//!
//! Mirrors Python's `gateway/hooks.py` event registry while remaining
//! zero-Python: instead of dynamically loading `handler.py`, user-defined
//! hooks declare a shell `command` in `HOOK.yaml` that the registry
//! spawns as a subprocess (with the event payload on stdin). In-process
//! handlers can also be registered programmatically via the
//! [`HookHandler`] trait — the typical use case for built-in hooks like
//! [`BootMdHook`].
//!
//! ## Event taxonomy (mirrors Python)
//!
//! - `gateway:startup`   — Gateway process started
//! - `session:start`     — New session created
//! - `session:end`       — Session ended (`/new` or `/reset`)
//! - `session:reset`     — Session reset completed
//! - `agent:start`       — Agent begins processing a message
//! - `agent:step`        — Each tool-calling loop iteration
//! - `agent:end`         — Agent finishes processing
//! - `command:*`         — Any slash command (wildcard match)
//!
//! ## Wildcard matching
//!
//! A handler registered for `"foo:*"` will fire on any `"foo:..."` event.
//! Plain `"foo"` (no colon) matches exactly. Wildcards on the second
//! segment (`"foo:bar:*"`) are not supported (Python parity).
//!
//! ## Error containment
//!
//! Handler errors and panics are **caught and logged** but never block
//! the main pipeline. This is critical for gateway uptime: a buggy
//! third-party hook should not take down message delivery.
//!
//! ## Discovery
//!
//! [`HookRegistry::discover_and_load`] scans `~/.hermes/hooks/` (or a
//! custom path) for sub-directories containing both `HOOK.yaml` and a
//! `command:` field. Each becomes a [`CommandHookHandler`].
//!
//! ## Built-in hooks
//!
//! [`HookRegistry::register_builtins`] wires hard-coded handlers into the
//! registry. Currently only [`BootMdHook`] is shipped, mirroring Python's
//! `boot_md` hook (read `~/.hermes/BOOT.md` on `gateway:startup`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use hermes_core::subprocess::CommandNoWindowExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::session::Session;

pub(crate) mod exec_guard;

/// A single fired event. Mirrors Python's `(event_type, context)` tuple.
#[derive(Debug, Clone, Serialize)]
pub struct HookEvent {
    /// Colon-namespaced event identifier, e.g. `"agent:start"`.
    pub event_type: String,
    /// Free-form context payload. Always an object (defaults to `{}`).
    pub context: Value,
}

impl HookEvent {
    /// Convenience constructor.
    pub fn new(event_type: impl Into<String>, context: Value) -> Self {
        Self {
            event_type: event_type.into(),
            context,
        }
    }

    /// Convenience constructor for hooks that do not need event context.
    pub fn empty(event_type: impl Into<String>) -> Self {
        Self {
            event_type: event_type.into(),
            context: json!({}),
        }
    }
}

/// In-process hook handler. Implementations should be cheap and
/// non-blocking; long work should be spawned on a background task.
#[async_trait]
pub trait HookHandler: Send + Sync {
    /// Handle one event. Errors are logged but never propagate to the
    /// gateway pipeline.
    async fn handle(&self, event: &HookEvent) -> Result<(), String>;

    /// Handle a session-end event with access to the ended conversation.
    /// The snapshot is available in process only, outside the event payload.
    async fn handle_finalized_session(
        &self,
        event: &HookEvent,
        _session: &Session,
    ) -> Result<(), String> {
        self.handle(event).await
    }

    /// Handle one event and optionally return a decision/result payload.
    ///
    /// Most hooks are fire-and-forget, so the default implementation delegates
    /// to [`HookHandler::handle`] and returns no collected value. Decision
    /// hooks can override this without changing the normal emit path.
    async fn handle_collect(&self, event: &HookEvent) -> Result<Option<Value>, String> {
        self.handle(event).await?;
        Ok(None)
    }

    /// Stable identifier used in logs. Need not be unique but should help
    /// operators correlate events with hooks.
    fn name(&self) -> &str;
}

/// Metadata about a loaded hook (returned by
/// [`HookRegistry::loaded_hooks`]).
#[derive(Debug, Clone, Serialize)]
pub struct LoadedHookInfo {
    pub name: String,
    pub description: String,
    pub events: Vec<String>,
    /// Filesystem path the hook was loaded from, or `"(builtin)"`.
    pub path: String,
}

/// On-disk manifest. Mirrors Python's `HOOK.yaml` shape but uses an
/// explicit `command` field instead of a sibling `handler.py`.
#[derive(Debug, Clone, Deserialize)]
struct HookManifest {
    name: Option<String>,
    #[serde(default)]
    description: String,
    #[serde(default)]
    events: Vec<String>,
    /// Argv to spawn for each matching event. Empty argv = invalid.
    #[serde(default)]
    command: Vec<String>,
    /// Optional working directory override (defaults to the hook's own
    /// directory).
    #[serde(default)]
    cwd: Option<String>,
    /// Per-process timeout in seconds. Defaults to 30s.
    #[serde(default)]
    timeout_secs: Option<u64>,
}

const DEFAULT_HOOK_TIMEOUT_SECS: u64 = 30;

/// Discovers, loads, and fires event hooks. Cheaply cloneable via `Arc`.
///
/// ```ignore
/// let mut reg = HookRegistry::new();
/// reg.register_builtins();
/// reg.discover_and_load(Path::new("/home/me/.hermes/hooks"));
/// reg.emit(&HookEvent::new("agent:start", json!({"platform": "telegram"}))).await;
/// ```
pub struct HookRegistry {
    handlers: HashMap<String, Vec<Arc<dyn HookHandler>>>,
    loaded: Vec<LoadedHookInfo>,
}

impl HookRegistry {
    pub fn new() -> Self {
        Self {
            handlers: HashMap::new(),
            loaded: Vec::new(),
        }
    }

    /// Returns metadata for every loaded hook (built-ins + on-disk).
    pub fn loaded_hooks(&self) -> &[LoadedHookInfo] {
        &self.loaded
    }

    /// Total handler count across all events. Useful for tests.
    pub fn handler_count(&self) -> usize {
        self.handlers.values().map(Vec::len).sum()
    }

    /// Register an in-process handler for a single event type. Use
    /// `"foo:*"` to wildcard-match any `"foo:..."` event.
    pub fn register_in_process(
        &mut self,
        event_type: impl Into<String>,
        handler: Arc<dyn HookHandler>,
    ) {
        let evt = event_type.into();
        tracing::info!(event = %evt, hook = %handler.name(), "Registered in-process gateway hook");
        self.handlers.entry(evt).or_default().push(handler);
    }

    /// Register hard-coded built-in hooks. Call this once before
    /// [`Self::discover_and_load`].
    pub fn register_builtins(&mut self) {
        // boot-md: run ~/.hermes/BOOT.md on gateway:startup.
        let boot = Arc::new(BootMdHook::with_default_path());
        self.handlers
            .entry("gateway:startup".into())
            .or_default()
            .push(boot.clone());
        self.loaded.push(LoadedHookInfo {
            name: boot.name().to_string(),
            description: "Run ~/.hermes/BOOT.md on gateway startup".into(),
            events: vec!["gateway:startup".into()],
            path: "(builtin)".into(),
        });
    }

    /// Scan `hooks_dir` for subdirectories containing a valid `HOOK.yaml`
    /// and register a [`CommandHookHandler`] for each.
    ///
    /// Behavior parity with Python:
    /// - Missing directory → silent no-op
    /// - Subentries that aren't directories → skipped silently
    /// - Missing `HOOK.yaml` → skipped silently
    /// - Invalid YAML → logged, skipped
    /// - Empty events list → logged, skipped
    /// - Missing `command` field (Rust-only) → logged, skipped
    pub fn discover_and_load(&mut self, hooks_dir: &Path) {
        if !hooks_dir.exists() {
            return;
        }

        let mut entries: Vec<PathBuf> = match std::fs::read_dir(hooks_dir) {
            Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).collect(),
            Err(e) => {
                tracing::warn!(?hooks_dir, %e, "Failed to read hooks directory");
                return;
            }
        };
        entries.sort();

        for hook_dir in entries {
            if !hook_dir.is_dir() {
                continue;
            }

            let manifest_path = hook_dir.join("HOOK.yaml");
            if !manifest_path.exists() {
                continue;
            }

            let raw = match std::fs::read_to_string(&manifest_path) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(?manifest_path, %e, "Failed to read HOOK.yaml");
                    continue;
                }
            };

            let manifest: HookManifest = match serde_yaml::from_str(&raw) {
                Ok(m) => m,
                Err(e) => {
                    tracing::warn!(?manifest_path, %e, "Invalid HOOK.yaml");
                    continue;
                }
            };

            let dir_name = hook_dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("<unnamed>")
                .to_string();
            let hook_name = manifest.name.clone().unwrap_or_else(|| dir_name.clone());

            if manifest.events.is_empty() {
                tracing::warn!(hook = %hook_name, "Skipping: no events declared");
                continue;
            }
            if manifest.command.is_empty() {
                tracing::warn!(
                    hook = %hook_name,
                    "Skipping: HOOK.yaml needs a non-empty `command:` list \
                     (zero-Python: handlers are spawned as subprocesses)."
                );
                continue;
            }

            let timeout = manifest.timeout_secs.unwrap_or(DEFAULT_HOOK_TIMEOUT_SECS);
            let cwd = manifest
                .cwd
                .map(PathBuf::from)
                .unwrap_or_else(|| hook_dir.clone());

            let handler = Arc::new(CommandHookHandler {
                name: hook_name.clone(),
                argv: manifest.command.clone(),
                cwd,
                timeout_secs: timeout,
            }) as Arc<dyn HookHandler>;

            for event in &manifest.events {
                self.handlers
                    .entry(event.clone())
                    .or_default()
                    .push(handler.clone());
            }

            tracing::info!(
                hook = %hook_name,
                events = ?manifest.events,
                "Loaded command hook"
            );
            self.loaded.push(LoadedHookInfo {
                name: hook_name,
                description: manifest.description,
                events: manifest.events,
                path: hook_dir.display().to_string(),
            });
        }
    }

    /// Fire all handlers registered for `event.event_type`, plus any
    /// `scope:*` wildcard matches. Errors and panics are logged and
    /// swallowed.
    pub async fn emit(&self, event: &HookEvent) {
        self.emit_event(event, None).await;
    }

    pub(crate) async fn emit_finalized_session(&self, event: &HookEvent, session: Arc<Session>) {
        self.emit_event(event, Some(session)).await;
    }

    async fn emit_event(&self, event: &HookEvent, session: Option<Arc<Session>>) {
        for handler in self.matching_handlers(&event.event_type) {
            let name = handler.name().to_string();
            let evt_for_call = event.clone();
            let session = session.clone();
            let result = tokio::spawn(async move {
                match session {
                    Some(session) => {
                        handler
                            .handle_finalized_session(&evt_for_call, &session)
                            .await
                    }
                    None => handler.handle(&evt_for_call).await,
                }
            })
            .await;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    tracing::warn!(
                        hook = %name,
                        event = %event.event_type,
                        error = %e,
                        "Hook handler returned error"
                    );
                }
                Err(join_error) => {
                    tracing::warn!(
                        hook = %name,
                        event = %event.event_type,
                        error = %join_error,
                        "Hook handler panicked"
                    );
                }
            }
        }
    }

    /// Fire matching handlers and collect non-empty decision payloads.
    ///
    /// Exact handlers run before `scope:*` wildcard handlers, matching
    /// [`HookRegistry::emit`]. Handler errors are logged and skipped so one
    /// failing hook cannot prevent later hooks from contributing decisions.
    pub async fn emit_collect(&self, event: &HookEvent) -> Vec<Value> {
        let mut collected = Vec::new();
        for handler in self.matching_handlers(&event.event_type) {
            let name = handler.name().to_string();
            let evt_for_call = event.clone();
            match tokio::spawn(async move { handler.handle_collect(&evt_for_call).await }).await {
                Ok(Ok(Some(value))) => collected.push(value),
                Ok(Ok(None)) => {}
                Ok(Err(e)) => {
                    tracing::warn!(
                        hook = %name,
                        event = %event.event_type,
                        error = %e,
                        "Hook handler returned error while collecting"
                    );
                }
                Err(join_error) => {
                    tracing::warn!(
                        hook = %name,
                        event = %event.event_type,
                        error = %join_error,
                        "Hook handler panicked while collecting"
                    );
                }
            }
        }
        collected
    }

    fn matching_handlers(&self, event_type: &str) -> Vec<Arc<dyn HookHandler>> {
        let mut to_call: Vec<Arc<dyn HookHandler>> = Vec::new();

        if let Some(list) = self.handlers.get(event_type) {
            to_call.extend(list.iter().cloned());
        }

        if let Some((scope, _)) = event_type.split_once(':') {
            let wildcard = format!("{scope}:*");
            if wildcard != event_type {
                if let Some(list) = self.handlers.get(&wildcard) {
                    to_call.extend(list.iter().cloned());
                }
            }
        }

        to_call
    }
}

impl Default for HookRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// CommandHookHandler — zero-Python subprocess handler
// ---------------------------------------------------------------------------

/// Handler that spawns a subprocess for each event and pipes the event
/// JSON in via stdin. The exit code is checked; non-zero exits log a
/// warning. Stdout/stderr are captured and trace-logged.
///
/// This is the user-facing handler type — it lets hook authors write
/// hooks in any language (bash, deno, node, go, ...) without ever
/// touching Rust or Python.
#[derive(Debug)]
pub struct CommandHookHandler {
    name: String,
    argv: Vec<String>,
    cwd: PathBuf,
    timeout_secs: u64,
}

impl CommandHookHandler {
    /// Construct directly (mostly for tests; production code should go
    /// through `HookRegistry::discover_and_load`).
    pub fn new(
        name: impl Into<String>,
        argv: Vec<String>,
        cwd: PathBuf,
        timeout_secs: u64,
    ) -> Self {
        Self {
            name: name.into(),
            argv,
            cwd,
            timeout_secs,
        }
    }
}

fn format_hook_stream_trace(bytes: &[u8]) -> Option<std::borrow::Cow<'_, str>> {
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(bytes))
}

fn map_hook_exec_error(
    name: &str,
    timeout_secs: u64,
    error: exec_guard::BoundedCommandError,
) -> String {
    match error {
        exec_guard::BoundedCommandError::Spawn(err) => {
            format!("Failed to spawn hook `{name}`: {err}")
        }
        exec_guard::BoundedCommandError::Wait(err) => {
            format!("Wait failed for hook `{name}`: {err}")
        }
        exec_guard::BoundedCommandError::TimedOut => {
            format!("Hook `{name}` timed out after {timeout_secs}s")
        }
    }
}

#[async_trait]
impl HookHandler for CommandHookHandler {
    async fn handle(&self, event: &HookEvent) -> Result<(), String> {
        if self.argv.is_empty() {
            return Err("CommandHookHandler has empty argv".into());
        }

        let payload = json!({
            "event_type": event.event_type,
            "context": event.context,
        })
        .to_string();

        let mut cmd = tokio::process::Command::new(&self.argv[0]);
        cmd.env_clear()
            .envs(
                hermes_core::subprocess_env::hermes_subprocess_env_with_passthrough(
                    &hermes_tools::tools::env_passthrough::get_all_passthrough(),
                ),
            )
            .args(&self.argv[1..])
            .current_dir(&self.cwd)
            .env("HERMES_HOOK_EVENT", &event.event_type);
        cmd.suppress_windows_console();

        let output = exec_guard::run_bounded_command(
            cmd,
            Some(payload.as_bytes()),
            std::time::Duration::from_secs(self.timeout_secs),
        )
        .await
        .map_err(|error| map_hook_exec_error(&self.name, self.timeout_secs, error))?;

        if let Some(out) = format_hook_stream_trace(&output.stdout) {
            let cut = output.stdout_truncated;
            tracing::trace!(hook = %self.name, truncated = cut, stdout = %out, "Hook stdout");
        }
        if let Some(err) = format_hook_stream_trace(&output.stderr) {
            let cut = output.stderr_truncated;
            tracing::trace!(hook = %self.name, truncated = cut, stderr = %err, "Hook stderr");
        }

        if !output.status.success() {
            return Err(format!(
                "Hook `{}` exited non-zero ({:?})",
                self.name,
                output.status.code()
            ));
        }
        Ok(())
    }

    fn name(&self) -> &str {
        &self.name
    }
}

// ---------------------------------------------------------------------------
// BootMdHook — built-in equivalent of Python's gateway/builtin_hooks/boot_md.py
// ---------------------------------------------------------------------------

/// Built-in hook that, on `gateway:startup`, reads `~/.hermes/BOOT.md` and
/// emits a structured log entry containing the boot instructions.
///
/// **Difference from Python**: the Python version spawns a one-shot
/// `AIAgent` to execute the BOOT.md instructions. Doing that in Rust
/// would require `hermes-gateway` depending on `hermes-agent` (a higher
/// crate), which is a layering inversion. Instead, this Rust hook
/// surfaces the BOOT.md content via a `tracing::info!` event with the
/// `boot_md` target, and stores the content in the hook itself so a
/// downstream wiring layer (e.g. `hermes-cli`) can register a follow-on
/// in-process handler that actually runs the agent.
///
/// In practice, most operators run BOOT.md from `hermes-cli` startup
/// directly anyway; the hook surface is preserved purely for parity.
#[derive(Debug)]
pub struct BootMdHook {
    boot_path: PathBuf,
}

impl BootMdHook {
    /// Use a custom BOOT.md path. Useful for tests.
    pub fn new(boot_path: PathBuf) -> Self {
        Self { boot_path }
    }

    /// Use `$HERMES_HOME/BOOT.md` (defaults to `~/.hermes/BOOT.md`).
    pub fn with_default_path() -> Self {
        Self {
            boot_path: hermes_config::paths::hermes_home().join("BOOT.md"),
        }
    }
}

#[async_trait]
impl HookHandler for BootMdHook {
    async fn handle(&self, _event: &HookEvent) -> Result<(), String> {
        if !self.boot_path.exists() {
            return Ok(());
        }
        let content = match tokio::fs::read_to_string(&self.boot_path).await {
            Ok(s) => s,
            Err(e) => return Err(format!("Failed to read BOOT.md: {e}")),
        };
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        tracing::info!(
            target: "boot_md",
            chars = trimmed.len(),
            path = %self.boot_path.display(),
            "BOOT.md detected — downstream layer should run agent"
        );
        Ok(())
    }

    fn name(&self) -> &str {
        "boot-md"
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod exec_guard_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_loader;
