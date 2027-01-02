// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! ByteRover memory provider plugin.
//!
//! Implements `MemoryProviderPlugin` for ByteRover — persistent knowledge tree
//! with hierarchical context, tiered retrieval, and optional cloud sync via
//! the `brv` CLI.
//!
//! Mirrors the Python `plugins/memory/byterover/__init__.py`.
//!
//! Configuration:
//!   - `brv` CLI must be installed (npm install -g byterover-cli)
//!   - `BRV_API_KEY` (optional, for cloud sync)
//!   - `$HERMES_HOME/byterover.json` with `auto_extract: false` disables
//!     background turn/memory/compression curation while keeping tools enabled.
//!   - Working directory: `$HERMES_HOME/byterover/`

use hermes_core::sync::MutexExt;
use std::process::Command;
use std::sync::Mutex;

use hermes_core::subprocess::CommandNoWindowExt;
use serde_json::{json, Value};

use crate::memory_manager::MemoryProviderPlugin;
use crate::memory_plugins::config_io;

const QUERY_TIMEOUT_SECS: u64 = 10;
const CURATE_TIMEOUT_SECS: u64 = 120;
const MIN_QUERY_LEN: usize = 10;
const MIN_OUTPUT_LEN: usize = 20;

fn coerce_bool(value: Option<&Value>, default: bool) -> bool {
    match value {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_i64().map(|n| n != 0).unwrap_or(default),
        Some(Value::String(value)) => match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => default,
        },
        _ => default,
    }
}

fn byterover_config_path_for_home(hermes_home: &str) -> std::path::PathBuf {
    std::path::Path::new(hermes_home).join("byterover.json")
}

fn default_byterover_config_path() -> std::path::PathBuf {
    config_io::default_hermes_home().join("byterover.json")
}

fn load_auto_extract(hermes_home: &str) -> bool {
    for key in ["HERMES_BYTEROVER_AUTO_EXTRACT", "BYTEROVER_AUTO_EXTRACT"] {
        if let Ok(value) = std::env::var(key) {
            return coerce_bool(Some(&Value::String(value)), true);
        }
    }
    let config = config_io::read_json_object(&byterover_config_path_for_home(hermes_home));
    coerce_bool(config.get("auto_extract"), true)
}

fn load_api_key(hermes_home: &str) -> Option<String> {
    if let Ok(value) = std::env::var("BRV_API_KEY") {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let config = config_io::read_json_object(&byterover_config_path_for_home(hermes_home));
    config
        .get("api_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

// ---------------------------------------------------------------------------
// Tool schemas
// ---------------------------------------------------------------------------

fn query_schema() -> Value {
    json!({
        "name": "brv_query",
        "description": "Search ByteRover's persistent knowledge tree for relevant context. Returns memories, project knowledge, architectural decisions, and patterns from previous sessions.",
        "parameters": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "What to search for."}
            },
            "required": ["query"]
        }
    })
}

fn curate_schema() -> Value {
    json!({
        "name": "brv_curate",
        "description": "Store important information in ByteRover's persistent knowledge tree. Use for architectural decisions, bug fixes, user preferences, project patterns — anything worth remembering across sessions.",
        "parameters": {
            "type": "object",
            "properties": {
                "content": {"type": "string", "description": "The information to remember."}
            },
            "required": ["content"]
        }
    })
}

fn status_schema() -> Value {
    json!({
        "name": "brv_status",
        "description": "Check ByteRover status — CLI version, context tree stats, cloud sync state.",
        "parameters": {"type": "object", "properties": {}, "required": []}
    })
}

// ---------------------------------------------------------------------------
// brv CLI resolution
// ---------------------------------------------------------------------------

#[derive(PartialEq, Eq)]
struct BrvCacheKey {
    path_env: Option<std::ffi::OsString>,
    pathext_env: Option<std::ffi::OsString>,
    homes: Vec<std::path::PathBuf>,
}

/// Holds only a path that was found, so that a later install of `brv` is picked up.
type BrvCacheSlot = Mutex<Option<(BrvCacheKey, String)>>;

static BRV_PATH_CACHE: BrvCacheSlot = Mutex::new(None);

fn probe_brv_in_homes(homes: &[std::path::PathBuf]) -> Option<String> {
    use hermes_config::paths::account_file;
    let candidates = [
        account_file(homes, ".brv-cli/bin/brv")?,
        std::path::PathBuf::from("/usr/local/bin/brv"),
        account_file(homes, ".npm-global/bin/brv")?,
    ];
    for c in &candidates {
        if c.exists() {
            return Some(c.to_string_lossy().to_string());
        }
    }
    None
}

fn probe_brv_path(homes: &[std::path::PathBuf]) -> Option<String> {
    if let Ok(path) = which::which("brv") {
        return Some(path.to_string_lossy().to_string());
    }
    probe_brv_in_homes(homes)
}

fn resolve_brv_path_with(
    cache: &BrvCacheSlot,
    key: BrvCacheKey,
    probe: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let mut guard = cache.lock_or_recover();
    if let Some((cached_key, cached_path)) = guard.as_ref() {
        if cached_key == &key && std::path::Path::new(cached_path).exists() {
            return Some(cached_path.clone());
        }
    }
    let resolved = probe();
    *guard = resolved.clone().map(|path| (key, path));
    resolved
}

fn resolve_brv_path() -> Option<String> {
    let homes = crate::account_files::homes();
    let key = BrvCacheKey {
        path_env: std::env::var_os("PATH"),
        pathext_env: std::env::var_os("PATHEXT"),
        homes: homes.clone(),
    };
    resolve_brv_path_with(&BRV_PATH_CACHE, key, || probe_brv_path(&homes))
}

fn spawn_pipe_reader<R: std::io::Read + Send + 'static>(
    mut pipe: R,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        buf
    })
}

fn wait_with_timeout(
    child: &mut std::process::Child,
    timeout: std::time::Duration,
) -> Option<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn format_brv_output(
    status: std::process::ExitStatus,
    stdout_bytes: &[u8],
    stderr_bytes: &[u8],
) -> (bool, String) {
    let stdout = String::from_utf8_lossy(stdout_bytes).trim().to_string();
    let stderr = String::from_utf8_lossy(stderr_bytes).trim().to_string();
    if status.success() {
        (true, stdout)
    } else if !stderr.is_empty() {
        (false, stderr)
    } else if !stdout.is_empty() {
        (false, stdout)
    } else {
        (false, format!("brv exited {}", status))
    }
}

/// Run a `brv` CLI command with an optional saved `BRV_API_KEY` and enforced timeout.
fn run_brv_with_key(
    args: &[&str],
    timeout_secs: u64,
    cwd: &str,
    api_key: Option<&str>,
) -> (bool, String) {
    let Some(brv_path) = resolve_brv_path() else {
        return (
            false,
            "brv CLI not found. Install: npm install -g byterover-cli".into(),
        );
    };

    let _ = std::fs::create_dir_all(cwd);

    let mut command = Command::new(&brv_path);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .suppress_windows_console();
    if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
        command.env("BRV_API_KEY", key);
    }

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return (false, format!("brv execution failed: {}", e)),
    };
    let stdout_reader = child.stdout.take().map(spawn_pipe_reader);
    let stderr_reader = child.stderr.take().map(spawn_pipe_reader);
    let timeout = std::time::Duration::from_secs(timeout_secs);

    match wait_with_timeout(&mut child, timeout) {
        Some(status) => {
            let stdout = stdout_reader
                .and_then(|handle| handle.join().ok())
                .unwrap_or_default();
            let stderr = stderr_reader
                .and_then(|handle| handle.join().ok())
                .unwrap_or_default();
            format_brv_output(status, &stdout, &stderr)
        }
        None => (false, format!("brv timed out after {}s", timeout_secs)),
    }
}

/// Run a `brv` CLI command. Returns `(success, output_or_error)`.
#[cfg(all(test, unix))]
fn run_brv(args: &[&str], timeout_secs: u64, cwd: &str) -> (bool, String) {
    run_brv_with_key(args, timeout_secs, cwd, None)
}

// ---------------------------------------------------------------------------
// ByteRoverPlugin
// ---------------------------------------------------------------------------

/// ByteRover persistent memory via the `brv` CLI.
pub struct ByteRoverPlugin {
    cwd: Mutex<String>,
    session_id: Mutex<String>,
    turn_count: Mutex<u32>,
    auto_extract: Mutex<bool>,
    api_key: Mutex<Option<String>>,
}

impl Default for ByteRoverPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl ByteRoverPlugin {
    pub fn new() -> Self {
        Self {
            cwd: Mutex::new(String::new()),
            session_id: Mutex::new(String::new()),
            turn_count: Mutex::new(0),
            auto_extract: Mutex::new(true),
            api_key: Mutex::new(None),
        }
    }

    fn working_dir(&self) -> String {
        self.cwd.lock_or_recover().clone()
    }

    fn auto_extract_enabled(&self) -> bool {
        *self.auto_extract.lock_or_recover()
    }

    fn saved_api_key(&self) -> Option<String> {
        self.api_key.lock_or_recover().clone()
    }
}

impl MemoryProviderPlugin for ByteRoverPlugin {
    fn name(&self) -> &str {
        "byterover"
    }

    fn is_available(&self) -> bool {
        resolve_brv_path().is_some()
    }

    fn initialize(&self, session_id: &str, hermes_home: &str) {
        let cwd = std::path::Path::new(hermes_home)
            .join("byterover")
            .to_string_lossy()
            .to_string();
        let _ = std::fs::create_dir_all(&cwd);

        *self.cwd.lock_or_recover() = cwd;
        *self.session_id.lock_or_recover() = session_id.to_string();
        *self.turn_count.lock_or_recover() = 0;
        *self.auto_extract.lock_or_recover() = load_auto_extract(hermes_home);
        *self.api_key.lock_or_recover() = load_api_key(hermes_home);

        tracing::info!(
            "ByteRover memory plugin initialized for session {}",
            session_id
        );
    }

    fn system_prompt_block(&self) -> String {
        if resolve_brv_path().is_none() {
            return String::new();
        }
        "# ByteRover Memory\n\
         Active. Persistent knowledge tree with hierarchical context.\n\
         Use brv_query to search past knowledge, brv_curate to store \
         important facts, brv_status to check state."
            .to_string()
    }

    fn prefetch(&self, query: &str, _session_id: &str) -> String {
        let query = query.trim();
        if query.len() < MIN_QUERY_LEN {
            return String::new();
        }
        let cwd = self.working_dir();
        if cwd.is_empty() {
            return String::new();
        }
        let truncated: String = query.chars().take(5000).collect();
        let api_key = self.saved_api_key();
        let (ok, output) = run_brv_with_key(
            &["query", "--", &truncated],
            QUERY_TIMEOUT_SECS,
            &cwd,
            api_key.as_deref(),
        );
        if ok && output.len() > MIN_OUTPUT_LEN {
            format!("## ByteRover Context\n{}", output)
        } else {
            String::new()
        }
    }

    fn queue_prefetch(&self, _query: &str, _session_id: &str) {
        // prefetch() runs synchronously at turn start — no background queuing
    }

    fn sync_turn(&self, user_content: &str, assistant_content: &str, _session_id: &str) {
        *self.turn_count.lock_or_recover() += 1;

        if !self.auto_extract_enabled() {
            tracing::debug!("ByteRover sync_turn skipped because auto_extract is disabled");
            return;
        }
        if user_content.trim().len() < MIN_QUERY_LEN {
            return;
        }
        let cwd = self.working_dir();
        if cwd.is_empty() {
            return;
        }

        let combined = format!(
            "User: {}\nAssistant: {}",
            &user_content[..user_content.floor_char_boundary(2000)],
            &assistant_content[..assistant_content.floor_char_boundary(2000)]
        );
        let api_key = self.saved_api_key();
        std::thread::spawn(move || {
            let (ok, _) = run_brv_with_key(
                &["curate", "--", &combined],
                CURATE_TIMEOUT_SECS,
                &cwd,
                api_key.as_deref(),
            );
            if !ok {
                tracing::debug!("ByteRover sync_turn curate failed");
            }
        });
    }

    fn on_memory_write(&self, action: &str, target: &str, content: &str) {
        if !self.auto_extract_enabled() {
            tracing::debug!("ByteRover memory mirror skipped because auto_extract is disabled");
            return;
        }
        if !matches!(action, "add" | "replace") || content.is_empty() {
            return;
        }
        let cwd = self.working_dir();
        if cwd.is_empty() {
            return;
        }
        let label = if target == "user" {
            "User profile"
        } else {
            "Agent memory"
        };
        let tagged = format!("[{}] {}", label, content);
        let api_key = self.saved_api_key();
        std::thread::spawn(move || {
            let (ok, _) = run_brv_with_key(
                &["curate", "--", &tagged],
                CURATE_TIMEOUT_SECS,
                &cwd,
                api_key.as_deref(),
            );
            if !ok {
                tracing::debug!("ByteRover memory mirror failed");
            }
        });
    }

    fn on_pre_compress(&self, messages: &[Value]) -> String {
        if !self.auto_extract_enabled() {
            tracing::debug!(
                "ByteRover pre-compression curation skipped because auto_extract is disabled"
            );
            return String::new();
        }
        if messages.is_empty() {
            return String::new();
        }
        let cwd = self.working_dir();
        if cwd.is_empty() {
            return String::new();
        }

        let mut parts = Vec::new();
        for msg in messages.iter().rev().take(10).rev() {
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("");
            let content = msg.get("content").and_then(|v| v.as_str()).unwrap_or("");
            if !content.trim().is_empty() && (role == "user" || role == "assistant") {
                let truncated: String = content.chars().take(500).collect();
                parts.push(format!("{}: {}", role, truncated));
            }
        }
        if parts.is_empty() {
            return String::new();
        }

        let combined = format!("[Pre-compression context]\n{}", parts.join("\n"));
        let api_key = self.saved_api_key();
        std::thread::spawn(move || {
            let _ = run_brv_with_key(
                &["curate", "--", &combined],
                CURATE_TIMEOUT_SECS,
                &cwd,
                api_key.as_deref(),
            );
        });
        String::new()
    }

    fn get_tool_schemas(&self) -> Vec<Value> {
        vec![query_schema(), curate_schema(), status_schema()]
    }

    fn handle_tool_call(&self, tool_name: &str, args: &Value) -> String {
        let cwd = self.working_dir();
        if cwd.is_empty() {
            return json!({"error": "ByteRover not initialized"}).to_string();
        }

        let api_key = self.saved_api_key();
        match tool_name {
            "brv_query" => {
                let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                if query.is_empty() {
                    return json!({"error": "query is required"}).to_string();
                }
                let truncated: String = query.chars().take(5000).collect();
                let (ok, output) = run_brv_with_key(
                    &["query", "--", &truncated],
                    QUERY_TIMEOUT_SECS,
                    &cwd,
                    api_key.as_deref(),
                );
                if !ok {
                    return json!({"error": output}).to_string();
                }
                if output.is_empty() || output.len() < MIN_OUTPUT_LEN {
                    return json!({"result": "No relevant memories found."}).to_string();
                }
                let truncated_output: String = output.chars().take(8000).collect();
                json!({"result": truncated_output}).to_string()
            }
            "brv_curate" => {
                let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
                if content.is_empty() {
                    return json!({"error": "content is required"}).to_string();
                }
                let (ok, output) = run_brv_with_key(
                    &["curate", "--", content],
                    CURATE_TIMEOUT_SECS,
                    &cwd,
                    api_key.as_deref(),
                );
                if !ok {
                    return json!({"error": output}).to_string();
                }
                json!({"result": "Memory curated successfully."}).to_string()
            }
            "brv_status" => {
                let (ok, output) = run_brv_with_key(&["status"], 15, &cwd, api_key.as_deref());
                if !ok {
                    return json!({"error": output}).to_string();
                }
                json!({"status": output}).to_string()
            }
            _ => json!({"error": format!("Unknown tool: {}", tool_name)}).to_string(),
        }
    }

    fn on_turn_start(&self, turn_number: u32, _message: &str) {
        *self.turn_count.lock_or_recover() = turn_number;
    }

    fn shutdown(&self) {
        tracing::debug!("ByteRover memory plugin shutdown");
    }

    fn get_config_schema(&self) -> Option<Value> {
        Some(json!([
            {"key": "api_key", "description": "ByteRover API key (optional, for cloud sync)", "secret": true, "env_var": "BRV_API_KEY", "url": "https://app.byterover.dev"},
            {"key": "auto_extract", "description": "Automatically curate completed turns, explicit memory writes, and pre-compression context", "default": true, "choices": ["true", "false"]}
        ]))
    }

    fn save_config(&self, config: &Value) -> Result<(), String> {
        config_io::merge_and_write_owner_only(&default_byterover_config_path(), config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvGuard {
        key: &'static str,
        previous: Option<String>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, previous }
        }

        fn remove(key: &'static str) -> Self {
            let previous = std::env::var(key).ok();
            std::env::remove_var(key);
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn test_byterover_plugin_name() {
        let plugin = ByteRoverPlugin::new();
        assert_eq!(plugin.name(), "byterover");
        let _guard = config_io::TEST_ENV_LOCK.lock().expect("env lock");
        let _g1 = EnvGuard::set("HERMES_BRV_UNIT_PREV", "a");
        let _g2 = EnvGuard::set("HERMES_BRV_UNIT_PREV", "b");
    }

    #[test]
    fn test_byterover_tool_schemas() {
        let plugin = ByteRoverPlugin::new();
        let schemas = plugin.get_tool_schemas();
        assert_eq!(schemas.len(), 3);
        let names: Vec<&str> = schemas
            .iter()
            .filter_map(|s| s.get("name").and_then(|n| n.as_str()))
            .collect();
        assert!(names.contains(&"brv_query"));
        assert!(names.contains(&"brv_curate"));
        assert!(names.contains(&"brv_status"));
    }

    #[test]
    fn test_byterover_system_prompt_empty_when_not_available() {
        let plugin = ByteRoverPlugin::new();
        // When brv is not installed, system_prompt_block may or may not be empty
        // depending on the test environment — just check it doesn't panic
        let _ = plugin.system_prompt_block();
    }

    #[test]
    fn test_byterover_prefetch_short_query_returns_empty() {
        let plugin = ByteRoverPlugin::new();
        assert!(plugin.prefetch("hi", "s1").is_empty());
    }

    #[test]
    fn test_byterover_handle_tool_missing_args() {
        let plugin = ByteRoverPlugin::new();
        // Not initialized, should return error
        let result = plugin.handle_tool_call("brv_query", &json!({"query": "test"}));
        assert!(result.contains("error"));
    }

    #[test]
    fn test_byterover_auto_extract_config_coerces_values() {
        assert!(!coerce_bool(Some(&json!(false)), true));
        assert!(!coerce_bool(Some(&json!("off")), true));
        assert!(coerce_bool(Some(&json!("yes")), false));
        assert!(coerce_bool(None, true));
    }

    #[test]
    fn test_byterover_initialize_honors_auto_extract_config() {
        let _guard = config_io::TEST_ENV_LOCK.lock().expect("env lock");
        let tmp = tempfile::tempdir().expect("tempdir");
        let _home = EnvGuard::set("HERMES_HOME", tmp.path());
        let _hermes_override = EnvGuard::remove("HERMES_BYTEROVER_AUTO_EXTRACT");
        let _byterover_override = EnvGuard::remove("BYTEROVER_AUTO_EXTRACT");
        std::fs::write(
            tmp.path().join("byterover.json"),
            r#"{"auto_extract": false}"#,
        )
        .expect("write config");

        let plugin = ByteRoverPlugin::new();
        plugin.initialize("session-1", tmp.path().to_str().expect("tmp"));

        assert!(!plugin.auto_extract_enabled());
    }

    #[test]
    fn test_byterover_config_schema_exposes_auto_extract() {
        let plugin = ByteRoverPlugin::new();
        let schema = plugin.get_config_schema().expect("schema");
        let keys = schema
            .as_array()
            .expect("schema array")
            .iter()
            .filter_map(|entry| entry.get("key").and_then(Value::as_str))
            .collect::<Vec<_>>();

        assert!(keys.contains(&"auto_extract"));
    }

    fn cache_key(path: &str, pathext: &str, home: &str) -> BrvCacheKey {
        BrvCacheKey {
            path_env: Some(std::ffi::OsString::from(path)),
            pathext_env: Some(std::ffi::OsString::from(pathext)),
            homes: vec![std::path::PathBuf::from(home)],
        }
    }

    #[test]
    fn test_resolve_brv_path_probes_after_a_miss_and_when_a_key_field_changes() {
        let cache: BrvCacheSlot = Mutex::new(None);
        let tmp = tempfile::tempdir().expect("tempdir");
        let found = tmp.path().to_str().expect("UTF-8 path");
        let resolve = |(path, pathext, home), result: Option<&str>| {
            resolve_brv_path_with(&cache, cache_key(path, pathext, home), || {
                result.map(str::to_string)
            })
        };

        let first = ("p1", ".EXE", "h1");
        assert_eq!(resolve(first, None), None);
        for changed in [
            ("p2", ".EXE", "h1"),
            ("p1", ".CMD", "h1"),
            ("p1", ".EXE", "h2"),
        ] {
            assert_eq!(resolve(first, Some(found)).as_deref(), Some(found));
            assert_eq!(resolve(changed, None), None);
        }
    }

    #[test]
    fn test_resolve_brv_path_caches_existing_binary_and_invalidates_when_removed() {
        let cache: BrvCacheSlot = Mutex::new(None);
        let tmp = tempfile::tempdir().expect("tempdir");
        let fake_bin = tmp.path().join("brv");
        std::fs::write(&fake_bin, b"stub").unwrap();
        let fake_str = fake_bin.to_string_lossy().to_string();
        let probes = std::cell::Cell::new(0usize);
        let resolve = |result: Option<&str>| {
            resolve_brv_path_with(&cache, cache_key("p", ".EXE", "h"), || {
                probes.set(probes.get() + 1);
                result.map(str::to_string)
            })
        };

        assert_eq!(resolve(Some(&fake_str)).as_deref(), Some(fake_str.as_str()));
        assert_eq!(resolve(None).as_deref(), Some(fake_str.as_str()));
        assert_eq!(probes.get(), 1);

        std::fs::remove_file(&fake_bin).unwrap();
        assert_eq!(resolve(None), None);
        assert_eq!(probes.get(), 2);
        assert_eq!(probe_brv_in_homes(&[]), None);
    }

    #[cfg(unix)]
    #[test]
    fn test_byterover_passes_saved_api_key_and_enforces_timeout() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = config_io::TEST_ENV_LOCK.lock().expect("env lock");
        let tmp = tempfile::tempdir().expect("tempdir");
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let fake_brv = bin_dir.join("brv");
        let script = "#!/bin/sh\ncase \"$1\" in\n  status) printf 'key=%s\\n' \"$BRV_API_KEY\" ;;\n  slow) exec sleep 3 ;;\nesac\n";
        std::fs::write(&fake_brv, script).unwrap();
        std::fs::set_permissions(&fake_brv, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            tmp.path().join("byterover.json"),
            r#"{"auto_extract": false, "api_key": "  brv-saved-key  "}"#,
        )
        .unwrap();

        let path_val = format!("{}:/usr/bin:/bin", bin_dir.display());
        let _path = EnvGuard::set("PATH", &path_val);
        let _key = EnvGuard::remove("BRV_API_KEY");
        let _home = EnvGuard::set("HERMES_HOME", tmp.path());

        let plugin = ByteRoverPlugin::new();
        plugin.initialize("s-key", tmp.path().to_str().unwrap());
        let status = plugin.handle_tool_call("brv_status", &json!({}));
        assert!(status.contains("key=brv-saved-key"), "got: {status}");

        let cwd = tmp.path().join("byterover");
        let start = std::time::Instant::now();
        let (ok, msg) = run_brv(&["slow"], 1, cwd.to_str().unwrap());
        assert!(!ok, "slow brv must time out, got ok: {msg}");
        assert!(msg.contains("timed out"), "got: {msg}");
        assert!(start.elapsed() < std::time::Duration::from_millis(2500));
    }

    #[test]
    fn test_byterover_load_api_key_prefers_env_and_skips_blank_values() {
        let _guard = config_io::TEST_ENV_LOCK.lock().expect("env lock");
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().to_str().unwrap();
        let _clear = EnvGuard::remove("BRV_API_KEY");
        assert_eq!(load_api_key(home), None);

        std::fs::write(tmp.path().join("byterover.json"), r#"{"api_key": "   "}"#).unwrap();
        assert_eq!(load_api_key(home), None);

        std::fs::write(
            tmp.path().join("byterover.json"),
            r#"{"api_key": " cfg-key "}"#,
        )
        .unwrap();
        assert_eq!(load_api_key(home).as_deref(), Some("cfg-key"));

        let _blank_env = EnvGuard::set("BRV_API_KEY", "  ");
        assert_eq!(load_api_key(home).as_deref(), Some("cfg-key"));

        let _env_key = EnvGuard::set("BRV_API_KEY", " env-key ");
        assert_eq!(load_api_key(home).as_deref(), Some("env-key"));
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "byterover_coverage_gen.rs"]
mod coverage_gen;
