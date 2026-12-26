// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use hermes_core::sync::MutexExt;
use reqwest::Method;
use rusqlite::Connection;
use serde_json::json;
use serde_json::Value;

use super::http_guard;
use super::plugin_http_tests::init_retaindb_plugin;
use super::plugin_http_tests::init_supermemory_plugin;
use super::plugin_http_tests::json_response;
use super::plugin_http_tests::mem0_cfg;
use super::plugin_http_tests::start_http_server;
use super::plugin_http_tests::ScopedEnv;
use super::Mem0MemoryPlugin;
use crate::memory_manager::MemoryProviderPlugin;
use crate::memory_plugins::config_io;
use crate::memory_plugins::retaindb::RetainDbMemoryPlugin;

fn start_oversize_server(secret: &str) -> String {
    let huge_declared = http_guard::MAX_JSON_RESPONSE_BYTES + 128;
    let huge_stream = vec![b'a'; http_guard::MAX_JSON_RESPONSE_BYTES + 64];
    let huge_error = format!(
        "Authorization: Bearer {secret} X-API-Key: {secret} {}",
        "x".repeat(http_guard::MAX_ERROR_BODY_BYTES + 256)
    );
    let (base, _, _) = start_http_server(move |req| {
        if req.starts_with("GET /declared")
            || req.starts_with("GET /v1/memory/profile/")
            || req.starts_with("GET /v1/files/big/content")
            || req.starts_with("POST /v3/memories")
        {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {huge_declared}\r\nConnection: close\r\n\r\n"
            )
            .into_bytes()
        } else if req.starts_with("GET /streamed") || req.starts_with("DELETE /v1/memory/") {
            let mut out = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
            out.extend_from_slice(&huge_stream);
            out
        } else if req.starts_with("GET /v1/files/big ") {
            json_response(
                200,
                r#"{"file":{"name":"big.txt","mime_type":"text/plain"}}"#,
            )
        } else {
            json_response(500, &huge_error)
        }
    });
    base
}

#[test]
fn mem0_and_supermemory_oversized_and_redacted_errors_are_bounded() {
    let _lock = config_io::TEST_ENV_LOCK.lock_or_recover();
    let secret = "err-leak-guard-77";
    let base = start_oversize_server(secret);

    let err_decl = Mem0MemoryPlugin::send_json(
        &mem0_cfg(base.clone(), secret),
        Method::GET,
        "/declared",
        None,
        None,
    )
    .expect_err("declared oversize must fail");
    assert!(err_decl.contains("exceeded maximum size"), "{err_decl}");

    let err_stream = Mem0MemoryPlugin::send_json(
        &mem0_cfg(base.clone(), secret),
        Method::GET,
        "/streamed",
        None,
        None,
    )
    .expect_err("streamed oversize must fail");
    assert!(err_stream.contains("exceeded maximum size"), "{err_stream}");

    let err_500 = Mem0MemoryPlugin::send_json(
        &mem0_cfg(base.clone(), secret),
        Method::GET,
        "/fail/private-request-segment",
        None,
        None,
    )
    .expect_err("500 must fail");
    assert!(!err_500.contains("private-request-segment"));
    assert!(err_500.contains("...[truncated]"), "{err_500}");
    assert!(!err_500.contains(secret), "secret leaked: {err_500}");

    let (sm, _sm_dir) = init_supermemory_plugin(&base, secret);
    let sm_out: Value =
        serde_json::from_str(&sm.handle_tool_call("supermemory-save", &json!({"content": "x"})))
            .expect("json");
    let sm_err = sm_out["error"].as_str().expect("error");
    assert!(sm_err.contains("...[truncated]"), "{sm_err}");
    assert!(!sm_err.contains(secret), "secret leaked: {sm_err}");
}

#[test]
fn retaindb_oversized_and_transport_errors_fail_boundedly() {
    let _lock = config_io::TEST_ENV_LOCK.lock_or_recover();
    let secret = "err-leak-guard-78";
    let base = start_oversize_server(secret);
    let (rdb, _dir) = init_retaindb_plugin(&base, secret);

    let cases = [
        ("retaindb_profile", json!({})),
        ("retaindb_forget", json!({"memory_id": "m1"})),
        ("retaindb_read_file", json!({"file_id": "big"})),
    ];
    for (tool, args) in cases {
        let out: Value = serde_json::from_str(&rdb.handle_tool_call(tool, &args)).expect("json");
        let err = out["error"].as_str().expect("error field");
        assert!(err.contains("exceeded maximum size"), "{tool}: {err}");
    }

    let (dead_rdb, _dead_dir) = init_retaindb_plugin("http://127.0.0.1:0", secret);
    let dead_out: Value =
        serde_json::from_str(&dead_rdb.handle_tool_call("retaindb_profile", &json!({})))
            .expect("json");
    let dead_err = dead_out["error"].as_str().expect("transport error");
    assert!(dead_err.starts_with("profile:"), "{dead_err}");
    assert!(!dead_err.contains(secret), "secret leaked: {dead_err}");

    let mem0_dead = Mem0MemoryPlugin::send_json(
        &mem0_cfg("http://127.0.0.1:0".to_string(), secret),
        Method::GET,
        "/private-transport-path",
        None,
        None,
    )
    .expect_err("dead loopback port must fail");
    assert!(mem0_dead.contains("Mem0 request GET"), "{mem0_dead}");
    assert!(!mem0_dead.contains("private-transport-path"));
    assert!(!mem0_dead.contains(secret), "secret leaked: {mem0_dead}");
}

#[test]
fn retaindb_initialize_handles_empty_key_project_fallback_and_builder_err() {
    let _lock = config_io::TEST_ENV_LOCK.lock_or_recover();
    let (base, _, _) = start_http_server(|_| json_response(200, r#"{"memories":[]}"#));
    let dir = tempfile::tempdir().expect("tempdir");
    let hermes_home = dir.path().join(".hermes");
    std::fs::create_dir_all(&hermes_home).expect("mkdir .hermes");
    let hermes_str = hermes_home.to_str().expect("utf8");

    let empty_plugin = RetainDbMemoryPlugin::new();
    {
        let _env = ScopedEnv::set(&[("RETAINDB_API_KEY", Some(""))]);
        empty_plugin.initialize("s0", hermes_str);
    }
    assert!(empty_plugin
        .handle_tool_call("retaindb_profile", &json!({}))
        .contains("not initialized"));

    let fail_plugin = RetainDbMemoryPlugin::new();
    {
        let _env = ScopedEnv::set(&[
            ("RETAINDB_API_KEY", Some("k-fail")),
            ("RETAINDB_BASE_URL", Some(&base)),
            ("RETAINDB_PROJECT", None),
        ]);
        fail_plugin.initialize_with_client(
            "s1",
            hermes_str,
            || Err("simulated build error".into()),
        );
    }
    assert!(fail_plugin
        .handle_tool_call("retaindb_profile", &json!({}))
        .contains("not initialized"));

    let default_proj = RetainDbMemoryPlugin::new();
    {
        let _env = ScopedEnv::set(&[
            ("RETAINDB_API_KEY", Some("k-live")),
            ("RETAINDB_BASE_URL", None),
            ("RETAINDB_PROJECT", None),
        ]);
        default_proj.initialize("s2", hermes_str);
    }
    assert!(default_proj
        .system_prompt_block()
        .contains("Project: default."));
}

fn start_retaindb_route_server() -> (String, Arc<Mutex<Vec<String>>>) {
    let (base, _, seen) = start_http_server(|req| {
        if req.starts_with("POST /v1/memory/ingest/session") {
            json_response(500, "{}")
        } else if req.starts_with("DELETE /v1/memory/") {
            json_response(200, "")
        } else if req.starts_with("GET /v1/files/bin ") {
            json_response(
                200,
                r#"{"file":{"filename":"a.png","mime_type":"image/png"}}"#,
            )
        } else if req.starts_with("GET /v1/files/bin/content") {
            json_response(200, "BIN")
        } else if req.starts_with("POST /v1/memory/profile/") && req.contains("/ask") {
            json_response(200, r#"{"answer":"synth"}"#)
        } else if req.starts_with("GET /v1/memory/agent/") {
            json_response(200, r#"{"memory_count":1,"persona":"calm"}"#)
        } else {
            json_response(200, r#"{"memories":[],"results":[{"content":"r1"}]}"#)
        }
    });
    (base, seen)
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while !pred() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(25));
    }
    true
}

fn queue_has_recorded_error(db_path: &Path) -> bool {
    let Ok(conn) = Connection::open(db_path) else {
        return false;
    };
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pending WHERE last_error IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    count > 0
}

fn await_retaindb_background_work(
    plugin: &RetainDbMemoryPlugin,
    seen: &Arc<Mutex<Vec<String>>>,
    queue_db: &Path,
) -> String {
    let mut prefetched = String::new();
    let done = wait_until(Duration::from_secs(5), || {
        if prefetched.is_empty() {
            prefetched = plugin.prefetch("test query", "s2");
        }
        let reqs = seen.lock().expect("seen lock");
        let seed_seen = reqs.iter().any(|r| r.starts_with("POST /v1/memory/agent/"));
        let ingest_hits = reqs
            .iter()
            .filter(|r| r.starts_with("POST /v1/memory/ingest/session"))
            .count();
        !prefetched.is_empty()
            && seed_seen
            && ingest_hits >= 2
            && queue_has_recorded_error(queue_db)
    });
    assert!(done, "background RetainDB tasks did not finish within 5s");
    thread::sleep(Duration::from_millis(25));
    prefetched
}

fn setup_retaindb_work_plugin(base: &str, root: &Path) -> (RetainDbMemoryPlugin, String, String) {
    let work_home = root.join("work");
    std::fs::create_dir_all(&work_home).expect("mkdir");
    std::fs::write(work_home.join("SOUL.md"), "Stay sharp.").expect("soul");
    let sample = work_home.join("f.txt");
    std::fs::write(&sample, "hi").expect("sample");
    let work_str = work_home.to_str().expect("utf8").to_string();
    let sample_str = sample.to_str().expect("utf8").to_string();
    let plugin = RetainDbMemoryPlugin::new();
    let _env = ScopedEnv::set(&[
        ("RETAINDB_API_KEY", Some("k-live")),
        ("RETAINDB_BASE_URL", Some(base)),
        ("RETAINDB_PROJECT", None),
    ]);
    plugin.initialize("s2", &work_str);
    (plugin, work_str, sample_str)
}

#[test]
fn retaindb_dispatch_and_prefetch_cover_hardened_routes() {
    let _lock = config_io::TEST_ENV_LOCK.lock_or_recover();
    let (base, seen) = start_retaindb_route_server();
    let dir = tempfile::tempdir().expect("tempdir");
    let (plugin, work_str, sample_str) = setup_retaindb_work_plugin(&base, dir.path());
    assert!(plugin.system_prompt_block().contains("hermes-work"));

    let cases = [
        ("retaindb_search", json!({"query": "q"}), "results"),
        ("retaindb_context", json!({"query": "q"}), "context"),
        ("retaindb_remember", json!({"content": "c"}), "results"),
        ("retaindb_forget", json!({"memory_id": "m1"}), "ok"),
        ("retaindb_list_files", json!({}), "results"),
        (
            "retaindb_read_file",
            json!({"file_id": "bin"}),
            "Binary file",
        ),
        ("retaindb_unknown", json!({}), "Unknown tool"),
        ("retaindb_search", json!({}), "query is required"),
        (
            "retaindb_upload_file",
            json!({"local_path": work_str}),
            "Not a regular file",
        ),
        (
            "retaindb_upload_file",
            json!({"local_path": sample_str, "scope": "bad"}),
            "USER, PROJECT, or ORG",
        ),
    ];
    for (tool, args, expected) in cases {
        let out = plugin.handle_tool_call(tool, &args);
        assert!(out.contains(expected), "{tool}: {out}");
    }

    plugin.queue_prefetch("test query", "s2");
    plugin.sync_turn("hello", "world", "s2");
    let queue_db = dir.path().join("work").join("retaindb_queue.db");
    let prefetched = await_retaindb_background_work(&plugin, &seen, &queue_db);
    assert!(prefetched.contains("[RetainDB Context]"), "{prefetched}");
}
