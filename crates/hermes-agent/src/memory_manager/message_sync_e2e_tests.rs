// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_core::{CacheControl, CacheType, FunctionCall, Message, MessageRole, ToolCall};
use hermes_intelligence::redact_sensitive_text;
use serde_json::{json, Value};

use super::message_sync_tests::{
    assert_redacted, build_session_messages, ConfigurableProvider, ConsumptionMode, FAKE_SECRET,
};
use super::redaction::{redact_memory_text, redact_memory_value, serialize_and_redact_messages};
use super::MemoryManager;
use crate::memory_plugins::openviking::OpenVikingMemoryPlugin;

fn reference_redact_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(redact_sensitive_text(text)),
        Value::Array(items) => Value::Array(items.iter().map(reference_redact_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), reference_redact_value(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn build_rich_test_messages() -> Vec<Message> {
    let secret_call_id = format!("call:{FAKE_SECRET}");
    let secret_tool_name = format!("tool:{FAKE_SECRET}");
    vec![
        Message {
            role: MessageRole::System,
            content: Some(String::new()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            anthropic_content_blocks: None,
            cache_control: Some(CacheControl {
                cache_type: CacheType::Ephemeral,
            }),
        },
        Message {
            role: MessageRole::User,
            content: Some(format!("use token={FAKE_SECRET}")),
            tool_calls: None,
            tool_call_id: None,
            name: Some("alice".to_string()),
            reasoning_content: None,
            anthropic_content_blocks: Some(vec![
                json!({"type": "text", "text": format!("block api_key={FAKE_SECRET}")}),
                json!({"role": "assistant", "cache_type": "persistent"}),
            ]),
            cache_control: Some(CacheControl {
                cache_type: CacheType::Persistent,
            }),
        },
        Message {
            role: MessageRole::Assistant,
            content: None,
            tool_calls: Some(vec![
                ToolCall {
                    id: String::new(),
                    function: FunctionCall {
                        name: "read_file".to_string(),
                        arguments: String::new(),
                    },
                    extra_content: None,
                },
                ToolCall {
                    id: secret_call_id.clone(),
                    function: FunctionCall {
                        name: secret_tool_name.clone(),
                        arguments: json!({"cmd": format!("echo {FAKE_SECRET}")}).to_string(),
                    },
                    extra_content: Some(json!({
                        "role": "tool",
                        "cache_type": "ephemeral",
                        "nested": format!("bearer {FAKE_SECRET}"),
                    })),
                },
            ]),
            tool_call_id: None,
            name: None,
            reasoning_content: Some(format!("thinking about {FAKE_SECRET}")),
            anthropic_content_blocks: None,
            cache_control: None,
        },
        Message::tool_result_with_name(
            secret_call_id,
            secret_tool_name,
            format!("output {FAKE_SECRET}"),
        ),
        Message::tool_result_with_name("call_repeat", "read_file", "clean result"),
        Message::tool_result_with_name("call_repeat", "read_file", "second clean result"),
    ]
}

fn read_http_request(stream: &mut TcpStream) -> String {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf);
                if let Some(header_end) = text.find("\r\n\r\n") {
                    let content_len = text[..header_end]
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if buf.len() >= header_end + 4 + content_len {
                        break;
                    }
                }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn spawn_mock_openviking_server() -> (String, Arc<Mutex<Vec<String>>>, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let endpoint = format!("http://{}", listener.local_addr().expect("local addr"));
    listener
        .set_nonblocking(true)
        .expect("set listener nonblocking");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let reqs_bg = Arc::clone(&requests);
    let stop_bg = Arc::clone(&stop);

    std::thread::spawn(move || {
        while !stop_bg.load(AtomicOrdering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let raw = read_http_request(&mut stream);
                    reqs_bg.lock().expect("reqs lock").push(raw);
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    );
                    let _ = stream.flush();
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (endpoint, requests, stop)
}

struct EnvVarGuard {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn remove(key: &'static str) -> Self {
        let prev = std::env::var_os(key);
        std::env::remove_var(key);
        Self { key, prev }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(prev) = &self.prev {
            std::env::set_var(self.key, prev);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

#[test]
fn serialize_and_redact_messages_matches_full_value_redaction_for_every_field() {
    assert!(serialize_and_redact_messages(&[]).is_empty());
    assert_eq!(redact_memory_text(""), "");

    let rich_messages = build_rich_test_messages();
    let actual = serialize_and_redact_messages(&rich_messages);
    let expected: Vec<Value> = rich_messages
        .iter()
        .map(|msg| reference_redact_value(&serde_json::to_value(msg).expect("serialize")))
        .collect();
    assert_eq!(actual, expected);
    assert_redacted(&serde_json::to_string(&actual).expect("serialize actual"));

    // Adversarial JSON values placed under metadata keys must still be redacted.
    let adversarial = json!({
        "role": format!("api_key={FAKE_SECRET}"),
        "cache_type": format!("token={FAKE_SECRET}"),
        "valid_role": "user",
        "nested": {"role": "user", "cache_type": "ephemeral", "empty": ""},
    });
    assert_eq!(
        redact_memory_value(&adversarial),
        reference_redact_value(&adversarial)
    );
    assert_redacted(&redact_memory_value(&adversarial).to_string());
}

#[test]
fn openviking_receives_redacted_messages_through_memory_manager() {
    let _env_guard = crate::memory_plugins::TEST_ENV_LOCK
        .lock()
        .expect("env lock");
    let _endpoint_guard = EnvVarGuard::remove("OPENVIKING_ENDPOINT");
    let _drain_guard = EnvVarGuard::remove("OPENVIKING_SESSION_DRAIN_TIMEOUT_MS");

    let (endpoint, requests, stop) = spawn_mock_openviking_server();
    let home = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        home.path().join("openviking.json"),
        json!({"endpoint": endpoint}).to_string(),
    )
    .expect("write openviking.json");

    let mut mm = MemoryManager::new();
    mm.add_provider(Arc::new(OpenVikingMemoryPlugin::new()));
    mm.initialize_all("ov-sess", home.path().to_str().expect("utf8 path"));

    let msgs = vec![
        Message::user(format!("run with api_key={FAKE_SECRET}")),
        Message::assistant_with_tool_calls(
            Some("running tool".to_string()),
            vec![ToolCall {
                id: "call_ov_1".to_string(),
                function: FunctionCall {
                    name: "terminal".to_string(),
                    arguments: json!({"cmd": format!("echo {FAKE_SECRET}")}).to_string(),
                },
                extra_content: None,
            }],
        ),
        Message::tool_result_with_name("call_ov_1", "terminal", format!("out={FAKE_SECRET}")),
        Message::assistant("done running tool"),
    ];
    mm.sync_all_with_messages(
        &format!("run with api_key={FAKE_SECRET}"),
        "done running tool",
        "ov-sess",
        &msgs,
    );

    let shared = Arc::new(Mutex::new(mm));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
        for task in MemoryManager::session_end_tasks(&shared, &msgs) {
            task.await;
        }
    });
    drop(rt);
    shared.lock().expect("mm lock").shutdown_all();
    stop.store(true, AtomicOrdering::Relaxed);

    let seen = requests.lock().expect("reqs lock");
    let batch_req = seen
        .iter()
        .find(|req| req.contains("/api/v1/sessions/ov-sess/messages/batch"))
        .expect("OpenViking should upload structured messages batch");
    assert!(
        batch_req.contains("call_ov_1"),
        "expected tool call id in batch request, got: {batch_req}"
    );
    assert_redacted(batch_req);
    assert!(
        seen.iter()
            .any(|req| req.contains("/api/v1/sessions/ov-sess/commit")),
        "OpenViking session commit should run via session_end_tasks"
    );
}

#[test]
fn huge_sessions_periodic_flushes_non_consuming_and_consuming() {
    for &size in &[10usize, 100, 500, 2000] {
        let msgs = build_session_messages(size, true);

        let (noop, noop_log) = ConfigurableProvider::new("noop", ConsumptionMode::None);
        let mut mm_noop = MemoryManager::new();
        mm_noop.add_provider(noop);

        for turn in (5..=15).step_by(5) {
            mm_noop.sync_all_with_messages(
                &format!("turn {turn} user"),
                &format!("turn {turn} assistant"),
                "huge-noop",
                &msgs,
            );
        }
        let noop_turns = noop_log.turns.lock().expect("noop turns");
        assert_eq!(noop_turns.len(), 3);
        assert!(noop_turns.iter().all(|entry| entry.3.is_empty()));

        let (consumer, consumer_log) =
            ConfigurableProvider::new("consumer", ConsumptionMode::AllViaDefault);
        let mut mm_consumer = MemoryManager::new();
        mm_consumer.add_provider(consumer);
        mm_consumer.sync_all_with_messages(
            "huge turn user",
            "huge turn assistant",
            "huge-consumer",
            &msgs,
        );
        let consumer_turns = consumer_log.turns.lock().expect("consumer turns");
        assert_eq!(consumer_turns.len(), 1);
        assert_eq!(consumer_turns[0].3.len(), size);
        assert_redacted(&consumer_turns[0].3[1].to_string());
    }
}

#[tokio::test]
async fn huge_session_end_abort_and_stale_generation_teardown() {
    let huge_msgs = build_session_messages(2000, true);
    let (legacy, legacy_log) =
        ConfigurableProvider::new("legacy-end", ConsumptionMode::SessionEndOnly);
    let (prepared, prepared_log) =
        ConfigurableProvider::with_prepare("prepared-end", ConsumptionMode::SessionEndOnly);
    let mut mm = MemoryManager::new();
    mm.add_provider(legacy);
    mm.add_provider(prepared);
    let shared = Arc::new(Mutex::new(mm));

    // Dropping pending session-end futures (abort) leaves manager unpoisoned.
    let aborted = MemoryManager::session_end_tasks(&shared, &huge_msgs);
    assert_eq!(aborted.len(), 2);
    drop(aborted);
    assert!(!shared.is_poisoned());

    // Switching sessions before awaiting: prepared hook retains its redacted
    // snapshot, while legacy hook skips the stale generation cleanly.
    let tasks = MemoryManager::session_end_tasks(&shared, &huge_msgs);
    shared
        .lock()
        .expect("mm lock")
        .on_session_switch("next-session", "old-session", true);
    for task in tasks {
        task.await;
    }
    assert!(legacy_log.session_ends.lock().expect("legacy").is_empty());
    let prepared_ends = prepared_log.session_ends.lock().expect("prepared");
    assert_eq!(prepared_ends.len(), 1);
    assert_eq!(prepared_ends[0].len(), 2000);
    assert_redacted(&prepared_ends[0][1].to_string());
}
