// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! RetainDB memory provider — cloud long-term memory API.
//!
//! Mirrors Python `plugins/memory/retaindb/__init__.py` (core memory + ingest).

use hermes_core::sync::MutexExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use reqwest::blocking::{
    multipart::{Form, Part},
    Client, RequestBuilder,
};
use reqwest::Method;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use super::mem0::http_guard;
use crate::memory_manager::MemoryProviderPlugin;

const DEFAULT_BASE: &str = "https://api.retaindb.com";
const RETAINDB_TIMEOUT: Duration = Duration::from_secs(45);

fn profile_schema() -> Value {
    json!({
        "name": "retaindb_profile",
        "description": "Get the user's stable profile from RetainDB.",
        "parameters": {"type": "object", "properties": {}, "required": []}
    })
}

fn search_schema() -> Value {
    json!({
        "name": "retaindb_search",
        "description": "Semantic search across RetainDB memories.",
        "parameters": {
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "top_k": {"type": "integer"}
            },
            "required": ["query"]
        }
    })
}

fn context_schema() -> Value {
    json!({
        "name": "retaindb_context",
        "description": "Synthesized context for the current task from RetainDB.",
        "parameters": {
            "type": "object",
            "properties": { "query": {"type": "string"} },
            "required": ["query"]
        }
    })
}

fn remember_schema() -> Value {
    json!({
        "name": "retaindb_remember",
        "description": "Persist a fact to RetainDB long-term memory.",
        "parameters": {
            "type": "object",
            "properties": {
                "content": {"type": "string"},
                "memory_type": {"type": "string"},
                "importance": {"type": "number"}
            },
            "required": ["content"]
        }
    })
}

fn forget_schema() -> Value {
    json!({
        "name": "retaindb_forget",
        "description": "Delete a RetainDB memory by id.",
        "parameters": {
            "type": "object",
            "properties": { "memory_id": {"type": "string"} },
            "required": ["memory_id"]
        }
    })
}

fn upload_file_schema() -> Value {
    json!({
        "name": "retaindb_upload_file",
        "description": "Upload a file to the shared RetainDB file store. Returns an rdb:// URI any agent can reference.",
        "parameters": {
            "type": "object",
            "properties": {
                "local_path": {"type": "string", "description": "Local file to upload (up to 4 MiB)."},
                "remote_path": {"type": "string", "description": "Destination path, e.g. /reports/q1.pdf"},
                "scope": {"type": "string", "enum": ["USER", "PROJECT", "ORG"], "description": "Access scope (default: PROJECT)."},
                "ingest": {"type": "boolean", "description": "Also extract memories from file after upload (default: false)."}
            },
            "required": ["local_path"]
        }
    })
}

fn list_files_schema() -> Value {
    json!({
        "name": "retaindb_list_files",
        "description": "List files in the shared RetainDB file store.",
        "parameters": {
            "type": "object",
            "properties": {
                "prefix": {"type": "string", "description": "Path prefix to filter by, e.g. /reports/"},
                "limit": {"type": "integer", "description": "Max results (default: 50)."}
            },
            "required": []
        }
    })
}

fn read_file_schema() -> Value {
    json!({
        "name": "retaindb_read_file",
        "description": "Read the text content of a stored RetainDB file by file ID.",
        "parameters": {
            "type": "object",
            "properties": { "file_id": {"type": "string", "description": "File ID returned from upload or list."} },
            "required": ["file_id"]
        }
    })
}

fn ingest_file_schema() -> Value {
    json!({
        "name": "retaindb_ingest_file",
        "description": "Chunk, embed, and extract memories from a stored RetainDB file.",
        "parameters": {
            "type": "object",
            "properties": { "file_id": {"type": "string", "description": "File ID to ingest."} },
            "required": ["file_id"]
        }
    })
}

fn delete_file_schema() -> Value {
    json!({
        "name": "retaindb_delete_file",
        "description": "Delete a stored RetainDB file.",
        "parameters": {
            "type": "object",
            "properties": { "file_id": {"type": "string", "description": "File ID to delete."} },
            "required": ["file_id"]
        }
    })
}

#[derive(Clone)]
struct RetainState {
    client: Client,
    base: String,
    token: String,
    project: String,
    user_id: String,
    agent_id: String,
    session_id: String,
    queue_db_path: PathBuf,
}

fn bearer_token(raw: &str) -> String {
    raw.trim()
        .strip_prefix("Bearer ")
        .unwrap_or(raw)
        .to_string()
}

fn with_retain_headers(req: RequestBuilder, token: &str) -> RequestBuilder {
    with_retain_auth_headers(req, token)
        .header("X-API-Key", bearer_token(token))
        .header("Content-Type", "application/json")
}

fn with_retain_auth_headers(req: RequestBuilder, token: &str) -> RequestBuilder {
    let t = bearer_token(token);
    req.timeout(RETAINDB_TIMEOUT)
        .header("Authorization", format!("Bearer {}", t))
        .header("x-sdk-runtime", "hermes-agent-rust")
}

pub struct RetainDbMemoryPlugin {
    state: Mutex<Option<RetainState>>,
    prefetch_ctx: std::sync::Arc<Mutex<String>>,
}

impl Default for RetainDbMemoryPlugin {
    fn default() -> Self {
        Self::new()
    }
}

fn resolve_retaindb_project(hermes_home: &str) -> String {
    std::env::var("RETAINDB_PROJECT").unwrap_or_else(|_| {
        let profile = Path::new(hermes_home)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("default");
        if profile.is_empty() || super::config_io::is_default_home_dir_name(profile) {
            "default".into()
        } else {
            format!("hermes-{profile}")
        }
    })
}

impl RetainDbMemoryPlugin {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(None),
            prefetch_ctx: std::sync::Arc::new(Mutex::new(String::new())),
        }
    }

    fn initialize_with_builder(
        &self,
        session_id: &str,
        hermes_home: &str,
        build_client: impl FnOnce(bool) -> Result<Client, String>,
    ) {
        *self.state.lock_or_recover() = None;
        let api_key = std::env::var("RETAINDB_API_KEY").unwrap_or_default();
        if api_key.is_empty() {
            return;
        }
        let raw_base =
            std::env::var("RETAINDB_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE.to_string());
        let validated = match http_guard::validate_base_url(&raw_base, "RetainDB") {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("RetainDB base URL rejected: {e}");
                return;
            }
        };
        let client = match build_client(validated.is_loopback) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("RetainDB client build failed: {e}");
                return;
            }
        };
        let state = RetainState {
            client,
            base: validated.base,
            token: api_key,
            project: resolve_retaindb_project(hermes_home),
            user_id: "default".into(),
            agent_id: "hermes".into(),
            session_id: session_id.to_string(),
            queue_db_path: Path::new(hermes_home).join("retaindb_queue.db"),
        };
        *self.state.lock_or_recover() = Some(state.clone());
        tracing::info!("RetainDB memory plugin initialized");
        ensure_retaindb_queue(&state.queue_db_path);
        seed_retaindb_soul(&state, Path::new(hermes_home));
        drain_retaindb_queue_async(state);
    }

    #[cfg(test)]
    pub(super) fn initialize_with_client(
        &self,
        session_id: &str,
        hermes_home: &str,
        build_client: fn() -> Result<Client, String>,
    ) {
        self.initialize_with_builder(session_id, hermes_home, |_| build_client());
    }
}

impl MemoryProviderPlugin for RetainDbMemoryPlugin {
    fn name(&self) -> &str {
        "retaindb"
    }

    fn is_available(&self) -> bool {
        !std::env::var("RETAINDB_API_KEY")
            .unwrap_or_default()
            .is_empty()
    }

    fn initialize(&self, session_id: &str, hermes_home: &str) {
        self.initialize_with_builder(session_id, hermes_home, |is_loopback| {
            http_guard::pooled_client(is_loopback, RETAINDB_TIMEOUT, "RetainDB")
        });
    }

    fn system_prompt_block(&self) -> String {
        let guard = self.state.lock_or_recover();
        let proj = guard
            .as_ref()
            .map(|s| s.project.as_str())
            .unwrap_or("retaindb");
        format!(
            "# RetainDB Memory\n\
             Active. Project: {}.\n\
             Use retaindb_search, retaindb_remember, retaindb_profile, retaindb_context, and RetainDB file tools.",
            proj
        )
    }

    fn queue_prefetch(&self, query: &str, _session_id: &str) {
        let st = match self.state.lock_or_recover().clone() {
            Some(s) => s,
            None => return,
        };
        let q = query.to_string();
        let out = std::sync::Arc::clone(&self.prefetch_ctx);
        let st2 = st.clone();
        std::thread::spawn(move || {
            if let Ok(text) = retaindb_prefetch_overlay(&st2, &q) {
                if !text.is_empty() {
                    *out.lock_or_recover() = text;
                }
            }
        });
    }

    fn prefetch(&self, _query: &str, _session_id: &str) -> String {
        let mut lock = self.prefetch_ctx.lock_or_recover();
        let r = lock.clone();
        lock.clear();
        r
    }

    fn sync_turn(&self, user_content: &str, assistant_content: &str, session_id: &str) {
        let st = match self.state.lock_or_recover().clone() {
            Some(s) => s,
            None => return,
        };
        if user_content.trim().is_empty() {
            return;
        }
        let now = hermes_core::time::now_rfc3339();
        let sid = if session_id.is_empty() {
            st.session_id.clone()
        } else {
            session_id.to_string()
        };
        let body = json!({
            "session_id": sid,
            "user_id": st.user_id,
            "messages": [
                {"role": "user", "content": user_content, "timestamp": now},
                {"role": "assistant", "content": assistant_content, "timestamp": now}
            ]
        });
        if let Some(row_id) = enqueue_retaindb_turn(&st.queue_db_path, &body) {
            std::thread::spawn(move || {
                let _ = flush_retaindb_queue_row(&st, row_id, body);
                drain_retaindb_queue(&st);
            });
        }
    }

    fn get_tool_schemas(&self) -> Vec<Value> {
        vec![
            profile_schema(),
            search_schema(),
            context_schema(),
            remember_schema(),
            forget_schema(),
            upload_file_schema(),
            list_files_schema(),
            read_file_schema(),
            ingest_file_schema(),
            delete_file_schema(),
        ]
    }

    fn handle_tool_call(&self, tool_name: &str, args: &Value) -> String {
        let st = match self.state.lock_or_recover().as_ref() {
            Some(s) => s.clone(),
            None => return json!({"error": "RetainDB not initialized"}).to_string(),
        };
        match tool_dispatch(&st, tool_name, args) {
            Ok(v) => v.to_string(),
            Err(e) => json!({"error": e}).to_string(),
        }
    }

    fn shutdown(&self) {
        *self.state.lock_or_recover() = None;
    }

    fn get_config_schema(&self) -> Option<Value> {
        Some(json!([
            {"key": "api_key", "description": "RetainDB API key", "secret": true, "env_var": "RETAINDB_API_KEY", "url": "https://retaindb.com"},
            {"key": "base_url", "description": "API base URL", "default": DEFAULT_BASE},
            {"key": "project", "description": "Project id", "env_var": "RETAINDB_PROJECT"}
        ]))
    }
}

fn retain_request(
    st: &RetainState,
    method: Method,
    path: &str,
    json_headers: bool,
) -> Result<RequestBuilder, String> {
    let validated = http_guard::validate_base_url(&st.base, "RetainDB")?;
    let url = http_guard::build_request_url(&validated, path, "RetainDB")?;
    let req = st.client.request(method, url);
    Ok(if json_headers {
        with_retain_headers(req, &st.token)
    } else {
        with_retain_auth_headers(req, &st.token)
    })
}

fn retain_send_checked(
    req: RequestBuilder,
    token: &str,
    op: &str,
) -> Result<reqwest::blocking::Response, String> {
    let resp = req
        .send()
        .map_err(|e| http_guard::format_transport_error(op, e, Some(token)))?;
    let status = resp.status();
    if status.is_redirection() {
        return Err(format!("{op} {status} (redirect blocked)"));
    }
    if !status.is_success() {
        return Err(format!("{op} {status}"));
    }
    Ok(resp)
}

fn retain_read_json(
    resp: reqwest::blocking::Response,
    token: &str,
    op: &str,
) -> Result<Value, String> {
    http_guard::read_bounded_json(
        resp,
        http_guard::MAX_JSON_RESPONSE_BYTES,
        op,
        false,
        Some(token),
    )
}

fn retain_json_bytes(
    st: &RetainState,
    method: Method,
    path: &str,
    body: Option<&Value>,
    op: &str,
) -> Result<Vec<u8>, String> {
    let mut req = retain_request(st, method, path, true)?;
    if let Some(payload) = body {
        req = req.json(payload);
    }
    let resp = retain_send_checked(req, &st.token, op)?;
    http_guard::read_bounded_response(resp, http_guard::MAX_JSON_RESPONSE_BYTES, op)
}

fn retain_get(st: &RetainState, path: &str, op: &str) -> Result<Value, String> {
    let bytes = retain_json_bytes(st, Method::GET, path, None, op)?;
    http_guard::parse_json_body(&bytes, op, false, Some(&st.token))
}

fn retain_post(st: &RetainState, path: &str, body: &Value, op: &str) -> Result<Value, String> {
    let bytes = retain_json_bytes(st, Method::POST, path, Some(body), op)?;
    http_guard::parse_json_body(&bytes, op, false, Some(&st.token))
}

fn retain_ok(
    st: &RetainState,
    method: Method,
    path: &str,
    body: Option<&Value>,
    op: &str,
) -> Result<Value, String> {
    let bytes = retain_json_bytes(st, method, path, body, op)?;
    Ok(serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"ok": true})))
}

fn context_query_body(st: &RetainState, query: &str) -> Value {
    json!({
        "project": st.project,
        "query": query,
        "user_id": st.user_id,
        "session_id": st.session_id,
        "include_memories": true,
        "max_tokens": 1200u32,
    })
}

fn retaindb_prefetch_overlay(st: &RetainState, query: &str) -> Result<String, String> {
    let qbody = context_query_body(st, query);
    let query_result = retain_post(st, "/v1/context/query", &qbody, "context query")?;
    let profile = dispatch_profile(st).unwrap_or_else(|_| json!({}));

    let mut parts = Vec::new();
    let overlay = build_overlay(&profile, &query_result);
    if !overlay.trim().is_empty() {
        parts.push(overlay);
    }
    if let Ok(answer) = retaindb_user_synthesis(st, query) {
        if !answer.trim().is_empty() {
            parts.push(format!("[RetainDB User Synthesis]\n{}", answer.trim()));
        }
    }
    if let Ok(model) = retaindb_agent_self_model(st) {
        if !model.trim().is_empty() {
            parts.push(model);
        }
    }
    Ok(parts.join("\n\n"))
}

fn urlencoding_query(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' | '~' => c.to_string(),
            _ => format!("%{:02X}", c as u8),
        })
        .collect()
}

fn build_overlay(profile: &Value, query_result: &Value) -> String {
    let mut lines = vec!["[RetainDB Context]".to_string(), "Profile:".to_string()];
    let mems = profile
        .get("memories")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default();
    if mems.is_empty() {
        lines.push("- None".into());
    } else {
        for m in mems.iter().take(5) {
            if let Some(c) = m.get("content").and_then(|x| x.as_str()) {
                let short: String = c.chars().take(200).collect();
                lines.push(format!("- {}", short));
            }
        }
    }
    lines.push("Relevant memories:".into());
    let results = query_result
        .get("results")
        .and_then(|r| r.as_array())
        .cloned()
        .unwrap_or_default();
    if results.is_empty() {
        lines.push("- None".into());
    } else {
        for r in results.iter().take(5) {
            if let Some(c) = r.get("content").and_then(|x| x.as_str()) {
                let short: String = c.chars().take(200).collect();
                lines.push(format!("- {}", short));
            }
        }
    }
    lines.join("\n")
}

fn retaindb_user_synthesis(st: &RetainState, query: &str) -> Result<String, String> {
    let body = json!({
        "project": st.project,
        "query": query,
        "reasoning_level": reasoning_level_for_query(query),
    });
    let path = format!("/v1/memory/profile/{}/ask", urlencoding_query(&st.user_id));
    let value = retain_post(st, &path, &body, "user synthesis")?;
    Ok(value
        .get("answer")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

fn retaindb_agent_self_model(st: &RetainState) -> Result<String, String> {
    let path = format!(
        "/v1/memory/agent/{}/model?project={}",
        urlencoding_query(&st.agent_id),
        urlencoding_query(&st.project)
    );
    let value = retain_get(st, &path, "agent self-model")?;
    Ok(retaindb_agent_self_model_from_value(&value))
}

fn retaindb_agent_self_model_from_value(value: &Value) -> String {
    if value
        .get("memory_count")
        .and_then(Value::as_u64)
        .unwrap_or_default()
        == 0
    {
        return String::new();
    }
    let mut lines = Vec::new();
    if let Some(persona) = value.get("persona").and_then(Value::as_str) {
        if !persona.trim().is_empty() {
            lines.push(format!("Persona: {}", persona.trim()));
        }
    }
    if let Some(instructions) = value
        .get("persistent_instructions")
        .and_then(Value::as_array)
    {
        let rendered = instructions
            .iter()
            .filter_map(Value::as_str)
            .filter(|item| !item.trim().is_empty())
            .map(|item| format!("- {}", item.trim()))
            .collect::<Vec<_>>();
        if !rendered.is_empty() {
            lines.push(format!("Instructions:\n{}", rendered.join("\n")));
        }
    }
    if let Some(style) = value.get("working_style").and_then(Value::as_str) {
        if !style.trim().is_empty() {
            lines.push(format!("Working style: {}", style.trim()));
        }
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("[RetainDB Agent Self-Model]\n{}", lines.join("\n"))
    }
}

fn reasoning_level_for_query(query: &str) -> &'static str {
    match query.chars().count() {
        0..=119 => "low",
        120..=399 => "medium",
        _ => "high",
    }
}

fn ensure_retaindb_queue(path: &Path) {
    if let Some(parent) = path.parent() {
        if let Err(err) = std::fs::create_dir_all(parent) {
            tracing::warn!("RetainDB queue directory setup failed: {}", err);
            return;
        }
    }
    match Connection::open(path) {
        Ok(conn) => {
            if let Err(err) = conn.execute(
                "CREATE TABLE IF NOT EXISTS pending (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    payload_json TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    last_error TEXT
                )",
                [],
            ) {
                tracing::warn!("RetainDB queue schema setup failed: {}", err);
            }
        }
        Err(err) => tracing::warn!("RetainDB queue open failed: {}", err),
    }
}

fn enqueue_retaindb_turn(path: &Path, payload: &Value) -> Option<i64> {
    ensure_retaindb_queue(path);
    let conn = match Connection::open(path) {
        Ok(conn) => conn,
        Err(err) => {
            tracing::warn!("RetainDB queue open failed: {}", err);
            return None;
        }
    };
    let now = hermes_core::time::now_rfc3339();
    let payload_json = payload.to_string();
    match conn.execute(
        "INSERT INTO pending (payload_json, created_at) VALUES (?1, ?2)",
        params![payload_json, now],
    ) {
        Ok(_) => Some(conn.last_insert_rowid()),
        Err(err) => {
            tracing::warn!("RetainDB queue insert failed: {}", err);
            None
        }
    }
}

fn queued_payload_for_ingest(st: &RetainState, payload: &Value) -> Value {
    json!({
        "project": st.project,
        "session_id": payload.get("session_id").cloned().unwrap_or_else(|| json!(st.session_id)),
        "user_id": payload.get("user_id").cloned().unwrap_or_else(|| json!(st.user_id)),
        "messages": payload.get("messages").cloned().unwrap_or_else(|| json!([])),
        "write_mode": "sync",
    })
}

fn flush_retaindb_queue_row(st: &RetainState, row_id: i64, payload: Value) -> Result<(), String> {
    let body = queued_payload_for_ingest(st, &payload);
    let req = retain_request(st, Method::POST, "/v1/memory/ingest/session", true)?.json(&body);
    if let Err(err) = retain_send_checked(req, &st.token, "ingest") {
        mark_retaindb_queue_error(&st.queue_db_path, row_id, &err);
        return Err(err);
    }
    delete_retaindb_queue_row(&st.queue_db_path, row_id);
    Ok(())
}

fn drain_retaindb_queue_async(st: RetainState) {
    let _worker = std::thread::spawn(move || drain_retaindb_queue(&st));
    // Test processes can exit and remove the queue before the worker finishes.
    #[cfg(test)]
    _worker.join().expect("RetainDB queue drain panicked");
}

fn drain_retaindb_queue(st: &RetainState) {
    ensure_retaindb_queue(&st.queue_db_path);
    let rows = match pending_retaindb_rows(&st.queue_db_path) {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!("RetainDB queue read failed: {}", err);
            return;
        }
    };
    for (row_id, payload) in rows {
        if let Err(err) = flush_retaindb_queue_row(st, row_id, payload) {
            tracing::debug!("RetainDB queued ingest still pending: {}", err);
            break;
        }
    }
}

fn pending_retaindb_rows(path: &Path) -> Result<Vec<(i64, Value)>, String> {
    let conn = Connection::open(path).map_err(|e| e.to_string())?;
    let mut stmt = conn
        .prepare("SELECT id, payload_json FROM pending ORDER BY id ASC LIMIT 200")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            let id: i64 = row.get(0)?;
            let payload_json: String = row.get(1)?;
            let payload = serde_json::from_str(&payload_json).unwrap_or_else(|_| json!({}));
            Ok((id, payload))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| e.to_string())?);
    }
    Ok(out)
}

fn delete_retaindb_queue_row(path: &Path, row_id: i64) {
    if let Ok(conn) = Connection::open(path) {
        let _ = conn.execute("DELETE FROM pending WHERE id = ?1", params![row_id]);
    }
}

fn mark_retaindb_queue_error(path: &Path, row_id: i64, error: &str) {
    if let Ok(conn) = Connection::open(path) {
        let _ = conn.execute(
            "UPDATE pending SET last_error = ?1 WHERE id = ?2",
            params![error, row_id],
        );
    }
}

fn build_seed_soul_url(st: &RetainState) -> Result<reqwest::Url, String> {
    let validated = http_guard::validate_base_url(&st.base, "RetainDB")?;
    let path = format!("/v1/memory/agent/{}/seed", urlencoding_query(&st.agent_id));
    http_guard::build_request_url(&validated, &path, "RetainDB")
}

// Walk the checked destination one handle at a time. A link substituted
// after the policy check must never redirect the upload.
fn open_checked_upload(path: &Path) -> std::io::Result<std::fs::File> {
    use std::io::ErrorKind;

    use hermes_config::pinned_dir::{PinnedDir, PinnedDirOpen};

    let Some((parent, name)) = path.parent().zip(path.file_name()) else {
        return Err(ErrorKind::InvalidInput.into());
    };
    match PinnedDir::open_existing_checked(parent) {
        PinnedDirOpen::Opened(dir) => dir.open_regular_file(name),
        PinnedDirOpen::Missing => Err(ErrorKind::NotFound.into()),
        PinnedDirOpen::Link => Err(ErrorKind::PermissionDenied.into()),
        PinnedDirOpen::Other(error) => Err(error),
    }
}

fn read_retaindb_file(path: &Path) -> Result<Vec<u8>, String> {
    let guard = crate::file_safety::ReadSafetyGuard::new();
    let (denied, chain) = guard.check_read_chain(path);
    if let Some(error) = denied {
        return Err(error);
    }
    let checked = chain
        .last()
        .filter(|p| !guard.is_resolved_entry_blocked(p, false))
        .ok_or_else(|| format!("Access denied: {}", path.display()))?;
    let file = open_checked_upload(checked).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!("File not found: {}", path.display())
        } else {
            format!("Not a regular file: {} ({error})", path.display())
        }
    })?;
    // Another hard link can give a protected file an innocent name.
    if !hermes_config::file_identity_from_file(&file).is_some_and(|id| id.links == 1) {
        return Err("RetainDB upload requires a file with a single link".into());
    }
    let meta = file.metadata().map_err(|e| e.to_string())?;
    http_guard::read_bounded_reader(
        file,
        Some(meta.len()),
        http_guard::MAX_FILE_CONTENT_BYTES,
        "RetainDB upload",
        "file",
    )
}

fn read_seed_soul(hermes_home: &Path) -> Option<String> {
    let bytes = read_retaindb_file(&hermes_home.join("SOUL.md")).ok()?;
    String::from_utf8(bytes).ok()
}

fn seed_retaindb_soul(st: &RetainState, hermes_home: &Path) {
    let Some(content) = read_seed_soul(hermes_home) else {
        return;
    };
    let content = content.trim().to_string();
    if content.is_empty() {
        return;
    }
    let Ok(url) = build_seed_soul_url(st) else {
        return;
    };
    let st = st.clone();
    std::thread::spawn(move || {
        let body = json!({
            "project": st.project,
            "content": content,
            "source": "soul_md",
        });
        let req = with_retain_headers(st.client.post(url), &st.token).json(&body);
        let _ = retain_send_checked(req, &st.token, "seed soul");
    });
}

fn retain_file_mime_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "txt" | "text" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "json" => "application/json",
        "csv" => "text/csv",
        "yaml" | "yml" => "application/yaml",
        "xml" => "application/xml",
        "html" | "htm" => "text/html",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

fn retain_file_is_text(file_info: &Value) -> bool {
    let mime = file_info
        .get("mime_type")
        .or_else(|| file_info.get("mimeType"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if mime.starts_with("text/")
        || matches!(
            mime.as_str(),
            "application/json" | "application/xml" | "application/yaml" | "application/x-yaml"
        )
    {
        return true;
    }
    let name = file_info
        .get("name")
        .or_else(|| file_info.get("filename"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    [
        ".txt", ".md", ".json", ".csv", ".yaml", ".yml", ".xml", ".html",
    ]
    .iter()
    .any(|suffix| name.ends_with(suffix))
}

fn valid_retaindb_file_scope(scope: &str) -> bool {
    matches!(scope, "USER" | "PROJECT" | "ORG")
}

fn extract_retaindb_file_id(upload_result: &Value) -> Option<String> {
    upload_result
        .pointer("/file/id")
        .or_else(|| upload_result.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .map(ToString::to_string)
}

fn retaindb_ingest_file(st: &RetainState, file_id: &str) -> Result<Value, String> {
    let body = json!({"user_id": st.user_id, "agent_id": st.agent_id});
    let path = format!("/v1/files/{}/ingest", urlencoding_query(file_id));
    retain_ok(st, Method::POST, &path, Some(&body), "ingest file")
}

fn require_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    let value = args.get(key).and_then(Value::as_str).unwrap_or("");
    if value.is_empty() {
        return Err(format!("{key} is required"));
    }
    Ok(value)
}

fn dispatch_profile(st: &RetainState) -> Result<Value, String> {
    let path = format!(
        "/v1/memory/profile/{}?project={}&include_pending=true",
        urlencoding_query(&st.user_id),
        urlencoding_query(&st.project)
    );
    retain_get(st, &path, "profile")
}

fn dispatch_profile_tool(st: &RetainState, _args: &Value) -> Result<Value, String> {
    dispatch_profile(st)
}

fn dispatch_search(st: &RetainState, args: &Value) -> Result<Value, String> {
    let query = require_arg(args, "query")?;
    let top_k = args
        .get("top_k")
        .and_then(Value::as_u64)
        .unwrap_or(8)
        .min(20) as u32;
    let body = json!({
        "project": st.project, "query": query, "user_id": st.user_id,
        "session_id": st.session_id, "top_k": top_k, "include_pending": true,
    });
    retain_post(st, "/v1/memory/search", &body, "search")
}

fn dispatch_context(st: &RetainState, args: &Value) -> Result<Value, String> {
    let qbody = context_query_body(st, require_arg(args, "query")?);
    let raw = retain_post(st, "/v1/context/query", &qbody, "context")?;
    let profile = dispatch_profile(st)?;
    Ok(json!({"context": build_overlay(&profile, &raw), "raw": raw}))
}

fn dispatch_remember(st: &RetainState, args: &Value) -> Result<Value, String> {
    let content = require_arg(args, "content")?;
    let mtype = args
        .get("memory_type")
        .and_then(Value::as_str)
        .unwrap_or("factual");
    let imp = args
        .get("importance")
        .and_then(Value::as_f64)
        .unwrap_or(0.7);
    let body = json!({
        "project": st.project, "content": content, "memory_type": mtype,
        "user_id": st.user_id, "session_id": st.session_id, "importance": imp, "write_mode": "sync",
    });
    retain_post(st, "/v1/memory", &body, "remember")
}

fn dispatch_forget(st: &RetainState, args: &Value) -> Result<Value, String> {
    let path = format!(
        "/v1/memory/{}",
        urlencoding_query(require_arg(args, "memory_id")?)
    );
    retain_ok(st, Method::DELETE, &path, None, "forget")
}

fn prepare_upload_form(args: &Value) -> Result<Form, String> {
    let raw = args
        .get("local_path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if raw.is_empty() {
        return Err("local_path is required".into());
    }
    let path = Path::new(raw);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or("upload")
        .to_string();
    let remote = args
        .get("remote_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("/{name}"));
    let scope = args
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("PROJECT")
        .trim()
        .to_ascii_uppercase();
    if !valid_retaindb_file_scope(&scope) {
        return Err("scope must be USER, PROJECT, or ORG".into());
    }
    let bytes = read_retaindb_file(path)?;
    let mime = retain_file_mime_type(path);
    let part = Part::bytes(bytes).file_name(name);
    let part = part.mime_str(mime).map_err(|e| e.to_string())?;
    Ok(Form::new()
        .part("file", part)
        .text("path", remote)
        .text("scope", scope))
}

fn maybe_ingest_uploaded_file(
    st: &RetainState,
    args: &Value,
    result: &mut Value,
) -> Result<(), String> {
    if args.get("ingest").and_then(Value::as_bool).unwrap_or(false) {
        if let Some(file_id) = extract_retaindb_file_id(result) {
            result["ingest"] = retaindb_ingest_file(st, &file_id)?;
        }
    }
    Ok(())
}

fn dispatch_upload_file(st: &RetainState, args: &Value) -> Result<Value, String> {
    let req =
        retain_request(st, Method::POST, "/v1/files", false)?.multipart(prepare_upload_form(args)?);
    let resp = retain_send_checked(req, &st.token, "upload file")?;
    let mut result = retain_read_json(resp, &st.token, "upload file")?;
    maybe_ingest_uploaded_file(st, args, &mut result)?;
    Ok(result)
}

fn dispatch_list_files(st: &RetainState, args: &Value) -> Result<Value, String> {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 200)
        .to_string();
    let mut query = vec![("limit", limit.as_str())];
    if let Some(p) = args
        .get("prefix")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        query.push(("prefix", p));
    }
    let req = retain_request(st, Method::GET, "/v1/files", true)?.query(&query);
    retain_read_json(
        retain_send_checked(req, &st.token, "list files")?,
        &st.token,
        "list files",
    )
}

fn format_read_file_result(file_id: &str, file_info: &Value, bytes: &[u8]) -> Value {
    let name = file_info
        .get("name")
        .or_else(|| file_info.get("filename"))
        .cloned()
        .unwrap_or(Value::Null);
    let rdb_uri = file_info.get("rdb_uri").cloned().unwrap_or(Value::Null);
    if !retain_file_is_text(file_info) {
        return json!({
            "file_id": file_id, "rdb_uri": rdb_uri, "name": name, "content": Value::Null,
            "note": "Binary file - use retaindb_ingest_file to extract text into memory."
        });
    }
    let text = String::from_utf8_lossy(bytes);
    let truncated = text.chars().count() > 32_000;
    let content = text.chars().take(32_000).collect::<String>();
    json!({"file_id": file_id, "rdb_uri": rdb_uri, "name": name, "content": content, "truncated": truncated})
}

fn dispatch_read_file(st: &RetainState, args: &Value) -> Result<Value, String> {
    let file_id = require_arg(args, "file_id")?;
    let fid = urlencoding_query(file_id);
    let meta = retain_get(st, &format!("/v1/files/{fid}"), "read file metadata")?;
    let content_req = retain_request(st, Method::GET, &format!("/v1/files/{fid}/content"), false)?;
    let resp = retain_send_checked(content_req, &st.token, "read file content")?;
    let cap = http_guard::MAX_FILE_CONTENT_BYTES;
    let bytes = http_guard::read_bounded_response(resp, cap, "read file content")?;
    Ok(format_read_file_result(
        file_id,
        meta.get("file").unwrap_or(&meta),
        &bytes,
    ))
}

fn dispatch_ingest_file(st: &RetainState, args: &Value) -> Result<Value, String> {
    retaindb_ingest_file(st, require_arg(args, "file_id")?)
}

fn dispatch_delete_file(st: &RetainState, args: &Value) -> Result<Value, String> {
    let path = format!(
        "/v1/files/{}",
        urlencoding_query(require_arg(args, "file_id")?)
    );
    retain_ok(st, Method::DELETE, &path, None, "delete file")
}

type ToolHandler = fn(&RetainState, &Value) -> Result<Value, String>;

const TOOL_HANDLERS: &[(&str, ToolHandler)] = &[
    ("retaindb_profile", dispatch_profile_tool),
    ("retaindb_search", dispatch_search),
    ("retaindb_context", dispatch_context),
    ("retaindb_remember", dispatch_remember),
    ("retaindb_forget", dispatch_forget),
    ("retaindb_upload_file", dispatch_upload_file),
    ("retaindb_list_files", dispatch_list_files),
    ("retaindb_read_file", dispatch_read_file),
    ("retaindb_ingest_file", dispatch_ingest_file),
    ("retaindb_delete_file", dispatch_delete_file),
];

fn tool_dispatch(st: &RetainState, tool_name: &str, args: &Value) -> Result<Value, String> {
    for &(name, handler) in TOOL_HANDLERS {
        if name == tool_name {
            return handler(st, args);
        }
    }
    Err(format!("Unknown tool: {tool_name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Duration as StdDuration;

    fn read_http_request(stream: &mut std::net::TcpStream) -> String {
        stream
            .set_read_timeout(Some(StdDuration::from_secs(2)))
            .expect("timeout");
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut done = false;
        while !done {
            let n = stream.read(&mut chunk).unwrap_or(0);
            buf.extend_from_slice(&chunk[..n]);
            done = n == 0
                || buf
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .is_some_and(|pos| {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        buf.len() >= pos + 4 + len
                    });
        }
        String::from_utf8_lossy(&buf).to_string()
    }

    fn retain_server(
        responses: Vec<(u16, &'static str, &'static str)>,
    ) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (status, content_type, body) in responses {
                let (mut stream, _) = listener.accept().expect("accept");
                let request = read_http_request(&mut stream);
                tx.send(request).expect("send request");
                let response = format!(
                    "HTTP/1.1 {status} Mock\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream
                    .write_all(response.as_bytes())
                    .expect("write response");
            }
        });
        (format!("http://{addr}"), rx)
    }

    fn state_for(base: String, queue_db_path: PathBuf) -> RetainState {
        RetainState {
            client: http_guard::pooled_client(true, Duration::from_secs(2), "RetainDB")
                .expect("client"),
            base,
            token: "test-token".to_string(),
            project: "proj".to_string(),
            user_id: "user-1".to_string(),
            agent_id: "agent-1".to_string(),
            session_id: "session-1".to_string(),
            queue_db_path,
        }
    }

    #[test]
    fn name_is_retaindb() {
        let p = RetainDbMemoryPlugin::new();
        assert_eq!(p.name(), "retaindb");
    }

    #[test]
    fn seed_soul_skips_oversized_and_non_utf8_files() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("SOUL.md");
        std::fs::write(&path, "Keep it simple.").unwrap();
        assert_eq!(
            read_seed_soul(tmp.path()).as_deref(),
            Some("Keep it simple.")
        );
        std::fs::write(&path, [0xff]).unwrap();
        assert!(read_seed_soul(tmp.path()).is_none());
        std::fs::File::create(path)
            .unwrap()
            .set_len(http_guard::MAX_FILE_CONTENT_BYTES as u64 + 1)
            .unwrap();
        assert!(read_seed_soul(tmp.path()).is_none());
    }

    #[test]
    fn seed_retaindb_soul_skips_invalid_base_url() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(tmp.path().join("SOUL.md"), "Stay safe.").expect("soul");
        let st = state_for("http://remote.example".to_string(), tmp.path().join("q.db"));
        seed_retaindb_soul(&st, tmp.path());
    }

    #[test]
    fn retaindb_tool_schemas_include_memory_and_shared_file_store() {
        let p = RetainDbMemoryPlugin::new();
        let schemas = p.get_tool_schemas();
        let names = schemas
            .iter()
            .filter_map(|schema| schema.get("name").and_then(Value::as_str))
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                "retaindb_profile",
                "retaindb_search",
                "retaindb_context",
                "retaindb_remember",
                "retaindb_forget",
                "retaindb_upload_file",
                "retaindb_list_files",
                "retaindb_read_file",
                "retaindb_ingest_file",
                "retaindb_delete_file",
            ]
        );
    }

    #[test]
    fn retaindb_upload_checks_protected_paths_before_file_access() {
        let tmp = tempfile::tempdir().unwrap();
        let protected = tmp.path().join(".env.test");
        let err = prepare_upload_form(&json!({"local_path": protected})).unwrap_err();
        assert!(err.contains("secret-bearing environment file"), "{err}");
    }

    #[test]
    fn retaindb_requests_set_a_total_deadline() {
        let client = reqwest::blocking::Client::new();
        for headers in [with_retain_headers, with_retain_auth_headers] {
            let request = headers(client.get("http://127.0.0.1:9"), "test")
                .build()
                .unwrap();
            assert_eq!(request.timeout(), Some(&RETAINDB_TIMEOUT));
        }
    }

    #[test]
    #[cfg(unix)]
    fn retaindb_upload_refuses_redirects_after_the_policy_check() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let parent = base.join("docs");
        let original = base.join("before");
        let path = parent.join("upload");
        std::fs::create_dir(&parent).unwrap();
        std::fs::write(&path, "regular").unwrap();
        let (denied, chain) = crate::file_safety::ReadSafetyGuard::new().check_read_chain(&path);
        assert_eq!(denied, None);
        let checked = chain.last().unwrap();
        std::fs::rename(&parent, &original).unwrap();
        symlink(&original, &parent).unwrap();
        assert!(open_checked_upload(checked).is_err());
        std::fs::remove_file(&parent).unwrap();
        std::fs::create_dir(&parent).unwrap();
        symlink(original.join("upload"), &path).unwrap();
        assert!(open_checked_upload(checked).is_err());
    }

    #[test]
    fn retaindb_upload_distinguishes_invalid_paths_from_missing_parents() {
        use std::io::ErrorKind;

        let dir = tempfile::tempdir().unwrap();
        for (path, kind) in [
            (PathBuf::new(), ErrorKind::InvalidInput),
            (dir.path().join("missing/upload"), ErrorKind::NotFound),
            (dir.path().join("../upload"), ErrorKind::InvalidInput),
        ] {
            assert_eq!(open_checked_upload(&path).unwrap_err().kind(), kind);
        }
        assert!(!dir.path().join("missing").exists());
    }

    #[test]
    fn retaindb_upload_refuses_a_hard_link_to_another_file() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original");
        let alias = dir.path().join("upload");
        std::fs::write(&original, "local fixture").unwrap();
        std::fs::hard_link(&original, &alias).unwrap();
        assert!(read_retaindb_file(&alias).is_err());
    }

    #[test]
    fn retaindb_upload_accepts_the_limit_and_rejects_one_byte_more() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sample.txt");
        let args = json!({"local_path": path});
        let file = std::fs::File::create(&path).unwrap();
        let limit = 4 * 1024 * 1024;
        file.set_len(limit).unwrap();
        prepare_upload_form(&args).unwrap();
        file.set_len(limit + 1).unwrap();
        assert!(
            prepare_upload_form(&args).is_err_and(|error| error.contains("exceeded maximum size"))
        );
    }

    #[test]
    fn retaindb_file_tool_validation_is_local_and_precise() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let st = state_for(
            "http://127.0.0.1:9".to_string(),
            tmp.path().join("retaindb_queue.db"),
        );
        assert_eq!(
            tool_dispatch(&st, "retaindb_upload_file", &json!({})).unwrap_err(),
            "local_path is required"
        );
        assert!(tool_dispatch(
            &st,
            "retaindb_upload_file",
            &json!({"local_path": tmp.path().join("missing.md").display().to_string()})
        )
        .unwrap_err()
        .contains("File not found"));
        assert_eq!(
            tool_dispatch(&st, "retaindb_ingest_file", &json!({})).unwrap_err(),
            "file_id is required"
        );
        assert_eq!(
            tool_dispatch(&st, "retaindb_delete_file", &json!({})).unwrap_err(),
            "file_id is required"
        );
    }

    #[test]
    fn retaindb_upload_file_posts_multipart_and_optional_ingest() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join("note.md");
        std::fs::write(&file, "hello retain").expect("write file");
        let (base, rx) = retain_server(vec![
            (
                200,
                "application/json",
                r#"{"file":{"id":"file-1","rdb_uri":"rdb://file-1","name":"note.md"}}"#,
            ),
            (200, "application/json", r#"{"ingested":true}"#),
        ]);
        let st = state_for(base, tmp.path().join("retaindb_queue.db"));

        let result = tool_dispatch(
            &st,
            "retaindb_upload_file",
            &json!({
                "local_path": file.display().to_string(),
                "remote_path": "/reports/note.md",
                "scope": "project",
                "ingest": true,
            }),
        )
        .expect("upload dispatch");

        assert_eq!(result["file"]["id"], "file-1");
        assert_eq!(result["ingest"]["ingested"], true);
        let upload = rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("upload request");
        let upload_lower = upload.to_ascii_lowercase();
        assert!(upload.starts_with("POST /v1/files HTTP/1.1"));
        assert!(upload_lower.contains("authorization: bearer test-token"));
        assert!(upload.contains("name=\"path\""));
        assert!(upload.contains("/reports/note.md"));
        assert!(upload.contains("name=\"scope\""));
        assert!(upload.contains("PROJECT"));
        assert!(upload.contains("hello retain"));

        let ingest = rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("ingest request");
        assert!(ingest.starts_with("POST /v1/files/file-1/ingest HTTP/1.1"));
        assert!(ingest.contains("\"user_id\":\"user-1\""));
        assert!(ingest.contains("\"agent_id\":\"agent-1\""));
    }

    #[test]
    fn retaindb_context_query_includes_the_current_user_and_session() {
        let st = state_for("http://127.0.0.1:9".into(), PathBuf::new());
        assert_eq!(
            context_query_body(&st, "recent notes"),
            json!({
                "project": "proj",
                "query": "recent notes",
                "user_id": "user-1",
                "session_id": "session-1",
                "include_memories": true,
                "max_tokens": 1200,
            })
        );
    }

    #[test]
    fn retaindb_text_limit_counts_characters_and_reports_only_actual_truncation() {
        let info = json!({"mime_type": "text/plain"});
        let text = "é".repeat(32_000);
        let full = format_read_file_result("id", &info, text.as_bytes());
        assert_eq!(full["content"], text);
        assert_eq!(full["truncated"], false);
        let over = format_read_file_result("id", &info, format!("{text}x").as_bytes());
        assert_eq!(over["content"], text);
        assert_eq!(over["truncated"], true);
    }

    #[test]
    fn retaindb_list_read_and_delete_files_use_expected_routes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (base, rx) = retain_server(vec![
            (200, "application/json", r#"{"files":[]}"#),
            (
                200,
                "application/json",
                r#"{"file":{"id":"file-1","rdb_uri":"rdb://file-1","name":"note.md","mime_type":"text/markdown"}}"#,
            ),
            (200, "text/plain", "body text"),
            (200, "application/json", r#"{"deleted":true}"#),
        ]);
        let st = state_for(base, tmp.path().join("retaindb_queue.db"));

        let listed = tool_dispatch(
            &st,
            "retaindb_list_files",
            &json!({"prefix": "/reports", "limit": 999}),
        )
        .expect("list");
        assert_eq!(listed["files"], json!([]));
        let list_req = rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("list req");
        assert!(list_req.starts_with("GET /v1/files?limit=200&prefix=%2Freports HTTP/1.1"));

        let read =
            tool_dispatch(&st, "retaindb_read_file", &json!({"file_id": "file-1"})).expect("read");
        assert_eq!(read["content"], "body text");
        assert_eq!(read["truncated"], false);
        let meta_req = rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("meta req");
        assert!(meta_req.starts_with("GET /v1/files/file-1 HTTP/1.1"));
        let content_req = rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("content req");
        assert!(content_req.starts_with("GET /v1/files/file-1/content HTTP/1.1"));

        let deleted = tool_dispatch(&st, "retaindb_delete_file", &json!({"file_id": "file-1"}))
            .expect("delete");
        assert_eq!(deleted["deleted"], true);
        let delete_req = rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("delete req");
        assert!(delete_req.starts_with("DELETE /v1/files/file-1 HTTP/1.1"));
    }

    #[test]
    fn retaindb_startup_drain_deletes_successful_rows() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (base, rx) = retain_server(vec![(200, "application/json", r#"{"ok":true}"#)]);
        let st = state_for(base, tmp.path().join("retaindb_queue.db"));
        let payload = json!({
            "session_id": "session-2",
            "user_id": "user-1",
            "messages": [{"role":"user","content":"hi"}],
        });
        enqueue_retaindb_turn(&st.queue_db_path, &payload).expect("row");

        drain_retaindb_queue_async(st.clone());

        let req = rx.recv_timeout(StdDuration::from_secs(2)).expect("request");
        assert!(req.starts_with("POST /v1/memory/ingest/session HTTP/1.1"));
        assert!(req.contains("\"project\":\"proj\""));
        assert!(req.contains("\"session_id\":\"session-2\""));
        assert!(pending_retaindb_rows(&st.queue_db_path)
            .expect("pending rows")
            .is_empty());
    }

    #[test]
    fn retaindb_prefetch_helpers_render_synthesis_and_self_model() {
        assert_eq!(reasoning_level_for_query("short"), "low");
        assert_eq!(reasoning_level_for_query(&"x".repeat(200)), "medium");
        assert_eq!(reasoning_level_for_query(&"x".repeat(500)), "high");

        let rendered = retaindb_agent_self_model_from_value(&json!({
            "memory_count": 3,
            "persona": "direct",
            "persistent_instructions": ["verify evidence"],
            "working_style": "surgical"
        }));
        assert!(rendered.contains("[RetainDB Agent Self-Model]"));
        assert!(rendered.contains("Persona: direct"));
        assert!(rendered.contains("- verify evidence"));
    }

    #[test]
    fn retaindb_covers_queue_errors_missing_soul_prefetch_and_upload_edges() {
        let dir = tempfile::tempdir().unwrap();
        // Relative path with empty parent (line 559) -> ok; garbage DB (line 571) -> schema error;
        // DB without pending table (lines 594-596) -> enqueue insert error.
        let bad_db = dir.path().join("bad.db");
        std::fs::write(&bad_db, b"not a sqlite database").unwrap();
        ensure_retaindb_queue(Path::new("/"));
        ensure_retaindb_queue(&bad_db);

        assert!(enqueue_retaindb_turn(&bad_db, &json!({"a": 1})).is_none());

        let reserved = tokio::net::TcpSocket::new_v4().expect("socket");
        reserved
            .bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
            .expect("bind");
        let dead_addr = reserved.local_addr().unwrap();
        // macOS drops, not refuses, a connection to a port that is not listening.
        #[cfg(target_os = "macos")]
        drop(reserved);
        let (upload_base, _rx_upload) = retain_server(vec![
            (200, "application/json", r#"{"id":"f1"}"#),
            (200, "application/json", r#"{"status":"ingested"}"#),
            (200, "application/json", r#"{"id":"f2"}"#),
        ]);
        let st = RetainState {
            base: format!("http://{dead_addr}"),
            token: "tok".into(),
            project: "proj".into(),
            user_id: "u1".into(),
            agent_id: "a1".into(),
            session_id: "s1".into(),
            client: Client::new(),
            queue_db_path: bad_db.clone(),
        };
        // Missing SOUL.md (line 685).
        seed_retaindb_soul(&st, dir.path());

        let plugin = RetainDbMemoryPlugin::new();
        *plugin.state.lock().unwrap() = Some(st.clone());
        // Prefetch hitting error path (line 285).
        plugin.queue_prefetch("hi", "s1");
        // sync_turn when enqueue returns None (line 326).
        plugin.sync_turn("hello user message", "assistant reply", "s1");

        // Upload file with ingest=true and ingest=false (line 966).
        let mut upload_st = st;
        upload_st.base = upload_base;
        let sample = dir.path().join("doc.txt");
        std::fs::write(&sample, "hello").unwrap();
        let res = tool_dispatch(
            &upload_st,
            "retaindb_upload_file",
            &json!({"local_path": sample.to_str().unwrap(), "ingest": true}),
        )
        .unwrap();
        assert!(res.get("ingest").is_some());
        let res2 = tool_dispatch(
            &upload_st,
            "retaindb_upload_file",
            &json!({"local_path": sample.to_str().unwrap(), "ingest": false}),
        )
        .unwrap();
        assert!(res2.get("ingest").is_none());
        std::thread::sleep(StdDuration::from_millis(100));
    }

    #[test]
    fn resolve_retaindb_project_maps_default_homes_profiles_and_env_override() {
        let _lock = super::super::config_io::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _unset = super::super::config_io::tests::EnvGuard::remove("RETAINDB_PROJECT");

        let defaults = [
            resolve_retaindb_project("/home/u/.reformed-agent"),
            resolve_retaindb_project("/home/u/.hermes-agent-ultra"),
            resolve_retaindb_project("/home/u/.hermes"),
        ];
        assert_eq!(defaults, ["default", "default", "default"]);
        assert_eq!(
            resolve_retaindb_project("/home/u/profiles/work"),
            "hermes-work"
        );
        assert_eq!(resolve_retaindb_project(""), "hermes-default");
        assert_eq!(resolve_retaindb_project("/"), "hermes-default");

        let _set =
            super::super::config_io::tests::EnvGuard::set("RETAINDB_PROJECT", "explicit-proj");
        assert_eq!(
            resolve_retaindb_project("/home/u/.reformed-agent"),
            "explicit-proj"
        );
        assert_eq!(
            resolve_retaindb_project("/home/u/profiles/work"),
            "explicit-proj"
        );
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "retaindb_coverage_gen.rs"]
mod coverage_gen;
