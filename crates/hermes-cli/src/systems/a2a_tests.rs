// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use hermes_core::AgentError;
use serde_json::{json, Value};

use super::*;

fn spawn_server(
    state: A2aServerState,
    count: usize,
) -> (SocketAddr, thread::JoinHandle<Result<(), AgentError>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let addr = listener.local_addr().expect("read local addr");
    let handle = thread::spawn(move || serve_listener(&listener, Some(count), &state));
    (addr, handle)
}

fn raw_http(addr: SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect to loopback server");
    stream.write_all(request.as_bytes()).expect("write request");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    response
}

fn split_http_json(raw: &str) -> (&str, Value) {
    let (head, body) = raw
        .split_once("\r\n\r\n")
        .expect("HTTP head/body separator");
    let parsed: Value = serde_json::from_str(body).expect("valid JSON response body");
    (head, parsed)
}

fn sample_task(id: &str, state: A2aTaskState) -> A2aTaskRecord {
    let status = A2aTaskStatus {
        state,
        timestamp: "2026-12-22T00:00:00Z".to_string(),
        message: "test".to_string(),
    };
    A2aTaskRecord {
        id: id.to_string(),
        state,
        status: status.clone(),
        history: vec![status],
        input: json!("hello"),
    }
}

fn assert_stored_only(task: &Value) {
    assert_eq!(task["state"], "submitted");
    assert_eq!(task["status"]["state"], "submitted");
    assert_eq!(
        task["status"]["message"],
        "message stored in memory; older tasks are dropped when the store is full; no agent is attached to this server"
    );
    assert_eq!(task["history"], json!([task["status"]]));
}

#[test]
fn agent_card_and_healthz_routes_remain_intact() {
    let (addr, server) = spawn_server(A2aServerState::default(), 2);
    let card_raw = raw_http(
        addr,
        "GET /.well-known/agent.json HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    );
    let (card_head, card) = split_http_json(&card_raw);
    assert!(card_head.starts_with("HTTP/1.1 200 OK"), "{card_head}");
    assert_eq!(card["name"], "Reformed Agent");
    assert_eq!(card["wellKnown"]["agentCard"], "/.well-known/agent.json");
    assert_eq!(card["wellKnown"]["a2a"], A2A_PATH);
    assert_eq!(card["interfaces"]["a2a"]["endpoint"], A2A_PATH);
    assert_eq!(card["url"], format!("http://{addr}{A2A_PATH}"));

    let health_raw = raw_http(addr, "GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    let (health_head, health) = split_http_json(&health_raw);
    assert!(health_head.starts_with("HTTP/1.1 200 OK"), "{health_head}");
    assert_eq!(health["status"], "ok");
    assert_eq!(health["service"], "hermes-agent-card");

    server.join().expect("join server").expect("server ok");
}

#[tokio::test]
async fn a2a_lifecycle_send_get_cancel_and_localhost_roundtrip() {
    let (addr, server) = spawn_server(A2aServerState::default(), 5);
    let url = format!("http://localhost:{}{A2A_PATH}", addr.port());
    let opts = A2aClientOptions {
        bearer_token: None,
        allow_loopback_http: true,
    };

    let sent = send_a2a_jsonrpc(
        &url,
        "message/send",
        json!({"message": {"role": "user", "text": "draft"}, "configuration": {"blocking": false}}),
        &opts,
    )
    .await
    .expect("non-blocking send");
    let task_id = sent["result"]["id"].as_str().expect("task id").to_string();
    assert_stored_only(&sent["result"]);

    let fetched = send_a2a_jsonrpc(&url, "tasks/get", json!({"id": task_id}), &opts)
        .await
        .expect("tasks/get");
    assert_eq!(fetched["result"], sent["result"]);

    let canceled = send_a2a_jsonrpc(&url, "tasks/cancel", json!({"id": task_id}), &opts)
        .await
        .expect("tasks/cancel");
    assert_eq!(canceled["result"]["state"], "canceled");
    assert_eq!(canceled["result"]["history"][1]["state"], "canceled");

    let repeat = send_a2a_jsonrpc(&url, "tasks/cancel", json!({"id": task_id}), &opts)
        .await
        .expect("repeat cancel returns JSON-RPC error");
    assert_eq!(repeat["error"]["code"], -32002);

    let blocking = send_a2a_jsonrpc(&url, "message/send", json!({"message": "finish"}), &opts)
        .await
        .expect("blocking send");
    assert_stored_only(&blocking["result"]);

    server.join().expect("join server").expect("server ok");
}

#[test]
fn task_state_terminal_flags_and_minimum_store_capacity() {
    assert_eq!(MAX_A2A_REQUEST_BYTES, 1_048_576);
    assert_eq!(MAX_A2A_RESPONSE_BYTES, 1_048_576);
    assert!(!A2aTaskState::Submitted.is_terminal());
    assert!(!A2aTaskState::Working.is_terminal());
    assert!(A2aTaskState::Completed.is_terminal());
    assert!(A2aTaskState::Canceled.is_terminal());
    assert!(A2aTaskState::Failed.is_terminal());

    let mut min_store = A2aTaskStore::new(0);
    min_store
        .insert(sample_task("first", A2aTaskState::Completed))
        .expect("insert into min capacity");
    assert_eq!(
        min_store.insert(sample_task("first", A2aTaskState::Working)),
        Err("task id already exists")
    );
    min_store
        .insert(sample_task("second", A2aTaskState::Completed))
        .expect("evict first");
    assert_eq!(min_store.len(), 1);
    assert!(min_store.get("first").is_none());
}

#[test]
fn task_store_evicts_oldest_terminal_then_oldest_at_256() {
    let mut store = A2aTaskStore::default();
    assert!(store.is_empty());
    store
        .insert(sample_task("active-0", A2aTaskState::Working))
        .expect("insert active");
    assert!(!store.is_empty());
    for index in 1..MAX_A2A_TASKS {
        store
            .insert(sample_task(
                &format!("done-{index}"),
                A2aTaskState::Completed,
            ))
            .expect("insert terminal");
    }
    store
        .insert(sample_task("extra-256", A2aTaskState::Completed))
        .expect("evict oldest terminal");
    assert_eq!(store.len(), MAX_A2A_TASKS);
    assert!(store.get("done-1").is_none(), "oldest terminal evicted");
    assert!(store.get("active-0").is_some(), "active task preserved");

    let mut active_only = A2aTaskStore::default();
    for index in 0..MAX_A2A_TASKS {
        active_only
            .insert(sample_task(&format!("work-{index}"), A2aTaskState::Working))
            .expect("insert working");
    }
    active_only
        .insert(sample_task("work-256", A2aTaskState::Working))
        .expect("evict oldest active");
    assert_eq!(active_only.len(), MAX_A2A_TASKS);
    assert!(active_only.get("work-0").is_none());
    assert!(active_only.get("work-256").is_some());
}

#[test]
fn task_store_limits_the_total_size_of_stored_inputs() {
    let mut store = A2aTaskStore::default();
    // With its 2 quotation marks each input is 1 MiB of JSON.
    let input = json!("x".repeat(1_048_574));
    let insert = |index: usize| {
        store
            .insert(A2aTaskRecord {
                input: input.clone(),
                ..sample_task(&format!("big-{index}"), A2aTaskState::Completed)
            })
            .expect("insert large task");
        store.len()
    };
    let lengths: Vec<usize> = (1..=10).map(insert).collect();
    assert_eq!(lengths, [1, 2, 3, 4, 5, 6, 7, 8, 8, 8]);
    assert!(store.get("big-2").is_none(), "oldest inputs evicted");
    assert!(store.get("big-3").is_some(), "newer inputs kept");
}

#[test]
fn dispatch_jsonrpc_validates_envelope_and_method_errors() {
    let state = A2aServerState::default();
    let cases: &[(&[u8], i64)] = &[
        (b"{bad", -32700),
        (b"[1,2]", -32600),
        (br#"{"jsonrpc":"2.0","id":{},"method":"tasks/get"}"#, -32600),
        (br#"{"jsonrpc":"2.0","id":1,"method":""}"#, -32600),
        (br#"{"jsonrpc":"1.0","id":1,"method":"tasks/get"}"#, -32600),
        (br#"{"jsonrpc":"2.0","id":1,"method":"tasks/nope"}"#, -32601),
        (
            br#"{"jsonrpc":"2.0","id":2,"method":"tasks/get","params":{}}"#,
            -32602,
        ),
        (
            br#"{"jsonrpc":"2.0","id":3,"method":"tasks/get","params":{"id":"missing"}}"#,
            -32001,
        ),
        (
            br#"{"jsonrpc":"2.0","id":4,"method":"tasks/cancel","params":{"id":"missing"}}"#,
            -32001,
        ),
    ];
    for (raw, expected_code) in cases {
        let resp = dispatch_a2a_jsonrpc(raw, &state);
        assert_eq!(resp["error"]["code"], *expected_code);
    }
    let null_id = br#"{"jsonrpc":"2.0","id":null,"method":"tasks/get","params":{"id":"missing"}}"#;
    let resp = dispatch_a2a_jsonrpc(null_id, &state);
    assert!(resp["id"].is_null());
    assert_eq!(resp["error"]["code"], -32001);

    let no_id = br#"{"jsonrpc":"2.0","method":"message/send","params":{"message":"hi"}}"#;
    let resp = dispatch_a2a_jsonrpc(no_id, &state);
    assert!(resp["id"].is_null());
    assert_eq!(resp["error"]["code"], -32600);
    let store = state.tasks.lock().expect("lock task store");
    assert!(store.is_empty(), "a refused message must not be stored");
}

#[test]
fn dispatch_jsonrpc_returns_32603_when_task_store_is_poisoned() {
    let state = Arc::new(A2aServerState::default());
    let poisoned = Arc::clone(&state);
    let _ = thread::spawn(move || {
        let _guard = poisoned.tasks.lock().expect("lock local test store");
        panic!("intentional local poison");
    })
    .join();
    let raw = br#"{"jsonrpc":"2.0","id":7,"method":"tasks/get","params":{"id":"x"}}"#;
    let resp = dispatch_a2a_jsonrpc(raw, &state);
    assert_eq!(resp["id"], 7);
    assert_eq!(resp["error"]["code"], -32603);
}

#[test]
fn dispatch_message_send_validates_params_and_refuses_a_duplicate_id() {
    let state = A2aServerState::default();
    let long_id = "x".repeat(129);
    let invalid_params = [
        json!(123),
        json!({}),
        json!({"message": "   "}),
        json!({"message": {}}),
        json!({"message": 42}),
        json!({"message": "ok", "id": ""}),
        json!({"message": "ok", "id": "bad\nid"}),
        json!({"message": "ok", "id": long_id}),
        json!({"message": "ok", "id": 99}),
    ];
    for params in invalid_params {
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": "message/send", "params": params});
        let raw = serde_json::to_vec(&req).expect("encode request");
        let resp = dispatch_a2a_jsonrpc(&raw, &state);
        assert_eq!(resp["error"]["code"], -32602, "params={params}");
    }

    let request = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "message/send",
        "params": {"id": "work-1", "message": "queued"}
    });
    let raw = serde_json::to_vec(&request).expect("encode request");
    let first = dispatch_a2a_jsonrpc(&raw, &state);
    assert_stored_only(&first["result"]);

    let duplicate = dispatch_a2a_jsonrpc(&raw, &state);
    assert_eq!(duplicate["error"]["code"], -32602);
}

#[test]
fn a_message_whose_reply_the_client_cannot_read_is_not_stored() {
    let id = json!(7);
    let task = |length: usize| A2aTaskRecord {
        input: json!("x".repeat(length)),
        ..sample_task("large", A2aTaskState::Submitted)
    };
    let around = serde_json::to_string(&task(0)).expect("encode task").len();
    let longest = MAX_A2A_RESPONSE_BYTES - 1024 - 1 - around;
    assert!(reply_fits(&id, &task(longest)));
    assert!(!reply_fits(&id, &task(longest + 1)));

    // The longest reply is the one to a cancellation, which adds to the history.
    let state = A2aServerState::default();
    let mut store = state.tasks.lock().expect("lock store");
    store.insert(task(longest)).expect("insert longest task");
    drop(store);
    let cancel = br#"{"jsonrpc":"2.0","id":7,"method":"tasks/cancel","params":{"id":"large"}}"#;
    let reply = dispatch_a2a_jsonrpc(cancel, &state);
    assert_eq!(reply["result"]["state"], "canceled");
    assert!(reply.to_string().len() <= MAX_A2A_RESPONSE_BYTES);

    let state = A2aServerState::default();
    let send = json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "message/send",
        "params": {"message": "x".repeat(longest + 1)}
    });
    let refused = dispatch_a2a_jsonrpc(send.to_string().as_bytes(), &state);
    assert_eq!(refused["error"]["code"], -32602);
    assert_eq!(
        refused["error"]["message"],
        "message is too large for its reply"
    );
    assert!(state.tasks.lock().expect("lock store").is_empty());
}

#[test]
fn a_server_open_to_the_network_says_that_nothing_is_encrypted() {
    let text = |addr: &str| super::super::listening_text(addr.parse().expect("socket address"));
    for local in ["127.0.0.1:9127", "[::1]:9127", "[::ffff:127.0.0.1]:9127"] {
        assert_eq!(
            text(local),
            format!("Agent card server listening on http://{local}/.well-known/agent.json")
        );
    }
    for open in ["0.0.0.0:9127", "[::]:9127"] {
        let text = text(open);
        assert!(text.starts_with(&format!(
            "Agent card server listening on http://{open}/.well-known/agent.json\n"
        )));
        assert!(text.contains("not encrypted"), "{text}");
    }
}

#[test]
fn debug_formatting_redacts_tokens_on_server_and_client_options() {
    let authed = A2aServerState::new(Some("server-secret-token".to_string()));
    let authed_debug = format!("{authed:?}");
    assert!(authed_debug.contains("[REDACTED]"), "{authed_debug}");
    assert!(
        !authed_debug.contains("server-secret-token"),
        "{authed_debug}"
    );

    let open = A2aServerState::default();
    let open_debug = format!("{open:?}");
    assert!(open_debug.contains("None"), "{open_debug}");
    assert!(!open_debug.contains("[REDACTED]"), "{open_debug}");

    let client_authed = A2aClientOptions {
        bearer_token: Some("client-secret-token".to_string()),
        allow_loopback_http: false,
    };
    let client_debug = format!("{client_authed:?}");
    assert!(client_debug.contains("[REDACTED]"), "{client_debug}");
    assert!(
        !client_debug.contains("client-secret-token"),
        "{client_debug}"
    );

    let client_open = A2aClientOptions::default();
    let client_open_debug = format!("{client_open:?}");
    assert!(client_open_debug.contains("None"), "{client_open_debug}");
    assert!(
        !client_open_debug.contains("[REDACTED]"),
        "{client_open_debug}"
    );
}

fn reserve_loopback_port() -> u16 {
    let probe = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral probe");
    probe.local_addr().expect("read ephemeral addr").port()
}

fn retry_raw_http(port: u16, request: &str) -> String {
    let mut stream = None;
    for _ in 0..80 {
        if let Ok(conn) = TcpStream::connect(("127.0.0.1", port)) {
            stream = Some(conn);
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let mut conn = stream.expect("connect to serve_agent_card");
    let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
    conn.write_all(request.as_bytes()).expect("write request");
    let mut response = String::new();
    conn.read_to_string(&mut response).expect("read response");
    response
}

#[test]
fn systems_agent_card_listener_and_stream_helpers_serve_health() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind helper listener");
    let addr = listener.local_addr().expect("helper addr");
    let client =
        thread::spawn(move || raw_http(addr, "GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"));
    super::super::serve_agent_card_listener(&listener, Some(1)).expect("serve listener");
    drop(listener);
    let resp = client.join().expect("join listener client");
    assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");

    let direct = TcpListener::bind("127.0.0.1:0").expect("bind direct helper");
    let direct_addr = direct.local_addr().expect("direct helper addr");
    let direct_client = thread::spawn(move || {
        raw_http(
            direct_addr,
            "GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
    });
    let (mut srv, _) = direct.accept().expect("accept direct helper");
    super::super::handle_agent_card_stream(&mut srv).expect("handle stream");
    drop(srv);
    let direct_resp = direct_client.join().expect("join direct client");
    assert!(direct_resp.starts_with("HTTP/1.1 200 OK"), "{direct_resp}");
}

#[test]
fn systems_serve_agent_card_env_token_and_once_paths() {
    let _lock = crate::test_env_lock::lock();
    let _env = crate::test_env_lock::EnvGuard::capture(&["HERMES_A2A_TOKEN"]);

    std::env::remove_var("HERMES_A2A_TOKEN");
    assert!(super::super::serve_agent_card("0.0.0.0", 0, true).is_err());

    std::env::set_var("HERMES_A2A_TOKEN", "   ");
    assert!(super::super::serve_agent_card("0.0.0.0", 0, true).is_err());

    std::env::remove_var("HERMES_A2A_TOKEN");
    let open_port = reserve_loopback_port();
    let open_srv =
        thread::spawn(move || super::super::serve_agent_card("127.0.0.1", open_port, true));
    let health = retry_raw_http(
        open_port,
        "GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    );
    assert!(health.starts_with("HTTP/1.1 200 OK"), "{health}");
    open_srv.join().expect("join open server").expect("open ok");

    std::env::set_var("HERMES_A2A_TOKEN", "  env-secret  ");
    let authed_port = reserve_loopback_port();
    let authed_srv =
        thread::spawn(move || super::super::serve_agent_card("127.0.0.1", authed_port, true));
    let unauthed = retry_raw_http(
        authed_port,
        "POST /a2a HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\n\r\n{}",
    );
    assert!(
        unauthed.starts_with("HTTP/1.1 401 Unauthorized"),
        "{unauthed}"
    );
    authed_srv
        .join()
        .expect("join authed server")
        .expect("authed ok");
}
