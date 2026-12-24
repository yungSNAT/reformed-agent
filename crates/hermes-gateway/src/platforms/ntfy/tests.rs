use tokio::sync::mpsc;
use wiremock::matchers::{body_string, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::http_guard::test_support::{
    chunked_response, mount_redirect_trap, spawn_raw_http_once, userinfo_url,
};
use super::*;

fn test_config(server: String) -> NtfyConfig {
    NtfyConfig {
        server,
        topic: "hermes-in".to_string(),
        publish_topic: None,
        token: None,
        markdown: false,
        stream_timeout_secs: STREAM_TIMEOUT_SECONDS,
        proxy: AdapterProxyConfig::default(),
    }
}

#[test]
fn new_validates_server_url() {
    let cred = userinfo_url("https", "ntfy.sh");
    for bad in [
        "",
        cred.as_str(),
        "https://ntfy.sh#frag",
        "https://ntfy.sh?poll=1",
        "https://ntfy.sh\r\n",
        "http://127.1:8080",
    ] {
        let err = NtfyAdapter::new(test_config(bad.to_string()))
            .err()
            .expect("invalid server URL must fail");
        assert!(err.to_string().contains("Invalid ntfy server URL"), "{err}");
    }
    for ok in [
        "http://192.168.1.5",
        "http://100.100.1.2:8080",
        "http://ntfy.lan",
        "http://ntfy",
        "http://ntfy.sh",
    ] {
        assert!(
            NtfyAdapter::new(test_config(ok.to_string())).is_ok(),
            "{ok}"
        );
    }
}

#[tokio::test]
async fn consume_stream_caps_partial_line_length() {
    for (len, capped) in [
        (STREAM_LINE_MAX_BYTES, false),
        (STREAM_LINE_MAX_BYTES + 1, true),
    ] {
        let line = vec![b'x'; len];
        let (addr, srv) = spawn_raw_http_once(chunked_response("200 OK", &[line.as_slice()])).await;
        let adapter = NtfyAdapter::new(test_config(format!("http://{addr}"))).expect("adapter");
        adapter.inner.base.mark_running();
        match NtfyAdapter::consume_stream(adapter.inner.clone()).await {
            Ok(()) => assert!(!capped, "{len}-byte partial line must be refused"),
            Err(e) => assert!(
                capped
                    && e.to_string()
                        .contains("ntfy stream line exceeds 65536-byte limit"),
                "{len}: {e}"
            ),
        }
        srv.await.expect("srv");
    }
}

fn sample_event(id: &str, message: &str, tags: Vec<String>) -> NtfyEvent {
    NtfyEvent {
        event: "message".into(),
        id: Some(id.into()),
        topic: Some("hermes-in".into()),
        message: Some(message.into()),
        tags,
        time: None,
    }
}

#[tokio::test]
async fn echo_tagged_event_is_skipped() {
    let adapter = NtfyAdapter::new(test_config(DEFAULT_SERVER.to_string())).expect("adapter");
    let (tx, mut rx) = mpsc::channel(1);
    adapter.set_inbound_sender(tx).await;

    let dispatched = adapter
        .handle_event(sample_event("echo-1", "own reply", vec![ECHO_TAG.into()]))
        .await
        .expect("handle_event");
    assert!(!dispatched);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn event_with_other_tags_is_dispatched() {
    let adapter = NtfyAdapter::new(test_config(DEFAULT_SERVER.to_string())).expect("adapter");
    let (tx, mut rx) = mpsc::channel(1);
    adapter.set_inbound_sender(tx).await;

    let dispatched = adapter
        .handle_event(sample_event("user-1", "hello", vec!["warning".into()]))
        .await
        .expect("handle_event");
    assert!(dispatched);
    let incoming = rx.recv().await.expect("incoming");
    assert_eq!(incoming.platform, "ntfy");
    assert_eq!(incoming.chat_id, "hermes-in");
    assert_eq!(incoming.user_id, "hermes-in");
    assert_eq!(incoming.text, "hello");
    assert_eq!(incoming.message_id.as_deref(), Some("user-1"));
}

#[tokio::test]
async fn send_message_and_topic_overrides_emit_expected_headers() {
    let server = MockServer::start().await;
    for (route, body) in [
        ("/hermes-in", "Hello!"),
        ("/configured-topic", "done"),
        ("/alerts-channel", "done"),
        ("/alerts-channel", "[Attachment: /tmp/report.pdf]"),
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .and(header("X-Tags", ECHO_TAG))
            .and(body_string(body))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
    }
    let plain = NtfyAdapter::new(test_config(server.uri())).expect("plain");
    plain
        .send_message("hermes-in", "Hello!", None)
        .await
        .expect("send");

    let mut cfg = test_config(server.uri());
    cfg.publish_topic = Some("configured-topic".into());
    let adapter = NtfyAdapter::new(cfg).expect("adapter");
    adapter
        .send_message("hermes-in", "done", None)
        .await
        .expect("configured");
    let explicit = SendMessageOptions {
        explicit_chat_id: true,
        ..SendMessageOptions::default()
    };
    adapter
        .send_message_with_options("alerts-channel", "done", None, explicit.clone())
        .await
        .expect("explicit msg");
    adapter
        .send_file_with_options("alerts-channel", "/tmp/report.pdf", None, explicit)
        .await
        .expect("explicit file");
    server.verify().await;
}

#[tokio::test]
async fn send_message_emits_auth_and_markdown_headers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hermes-in"))
        .and(header("Authorization", "Bearer mytoken"))
        .and(header("X-Markdown", "true"))
        .and(header("X-Tags", ECHO_TAG))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let mut config = test_config(server.uri());
    config.token = Some("mytoken".into());
    config.markdown = true;
    let adapter = NtfyAdapter::new(config).expect("adapter");
    adapter
        .send_message("hermes-in", "**bold**", None)
        .await
        .expect("send");
}

#[tokio::test]
async fn ntfy_auth_and_closed_port_edge_cases() {
    let mut extra = HashMap::new();
    extra.insert("bad".into(), serde_json::json!(null));
    assert_eq!(extra_bool(&extra, "bad"), None);

    let basic = format!("{}:{}", "user", "fixture");
    let headers = build_headers(Some(&basic), false, false).expect("headers");
    assert!(headers
        .get(AUTHORIZATION)
        .expect("auth header")
        .to_str()
        .expect("utf8")
        .starts_with("Basic "));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let closed = NtfyAdapter::new(test_config(format!("http://127.0.0.1:{port}"))).expect("closed");
    assert!(closed.send_message("topic", "hi", None).await.is_err());

    closed.start().await.expect("start");
    closed.inner.base.mark_stopped();
    closed.inner.stop.notify_waiters();
    let handle = closed
        .run_task
        .write()
        .await
        .take()
        .expect("start spawns run_task");
    let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
}

#[tokio::test]
async fn ntfy_dedup_pruning_and_unset_inbox_behavior() {
    let adapter = NtfyAdapter::new(test_config(DEFAULT_SERVER.to_string())).expect("adapter");
    {
        let mut seen = adapter.inner.seen.write().await;
        let now = Instant::now();
        for i in 0..=DEDUP_MAX {
            seen.insert(format!("old-{i}"), now);
        }
    }
    assert!(!NtfyAdapter::is_duplicate(&adapter.inner, "fresh").await);
    let event = NtfyEvent {
        event: "message".into(),
        id: Some("unset-tx-id".into()),
        topic: None,
        message: Some("hello".into()),
        tags: vec![],
        time: None,
    };
    assert!(!adapter.handle_event(event).await.expect("handle_event"));
}

#[tokio::test]
async fn bounded_json_reader_caps_content_length_streams_and_eof() {
    let base = BasePlatformAdapter::new("fixture-token");
    for (raw, cap, expected_substr) in [
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\nConnection: close\r\n\r\n".to_vec(),
            16,
            "Content-Length 99 exceeds 16-byte limit",
        ),
        (
            chunked_response("200 OK", &[b"{\"k\":\"", b"0123456789\"}"]),
            10,
            "exceeds 10-byte limit",
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\nConnection: close\r\n\r\nhi".to_vec(),
            64,
            "",
        ),
    ] {
        let (addr, srv) = spawn_raw_http_once(raw).await;
        let url = format!("http://{addr}");
        let client = http_guard::build_https_or_loopback_client(&base, &url, "json").expect("cl");
        let resp = client.get(&url).send().await.expect("send");
        let err = http_guard::read_bounded_json_value(resp, cap)
            .await
            .expect_err("must fail");
        assert!(err.contains(expected_substr), "{err}");
        srv.await.expect("srv");
    }
}

#[tokio::test]
async fn consume_stream_handles_stopped_flag_and_closed_channel() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/hermes-in/json"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("{\"event\":\"message\",\"id\":\"s1\",\"message\":\"hi\"}\n"),
        )
        .mount(&server)
        .await;

    let adapter = NtfyAdapter::new(test_config(server.uri())).expect("adapter");
    adapter.inner.base.mark_stopped();
    NtfyAdapter::consume_stream(adapter.inner.clone())
        .await
        .expect("stopped stream");

    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    adapter.set_inbound_sender(tx).await;
    adapter.inner.base.mark_running();
    NtfyAdapter::consume_stream(adapter.inner.clone())
        .await
        .expect("closed channel warns and finishes");
}

#[tokio::test]
async fn publish_and_stream_block_redirects_without_leaking_auth() {
    let (pub_origin, pub_trap) = mount_redirect_trap("POST", "/hermes-in", 307).await;
    let mut cfg = test_config(pub_origin.uri());
    cfg.token = Some("ntfy-fixture-secret".into());
    let err = NtfyAdapter::new(cfg)
        .expect("adapter")
        .send_message("hermes-in", "secret", None)
        .await
        .expect_err("307 must fail closed");
    assert!(
        err.to_string()
            .contains("ntfy publish redirect blocked (307"),
        "{err}"
    );
    pub_origin.verify().await;
    pub_trap.verify().await;

    let (st_origin, st_trap) = mount_redirect_trap("GET", "/hermes-in/json", 302).await;
    let mut st_cfg = test_config(st_origin.uri());
    st_cfg.token = Some("ntfy-fixture-secret".into());
    let st_adapter = NtfyAdapter::new(st_cfg).expect("st adapter");
    let st_err = NtfyAdapter::consume_stream(st_adapter.inner.clone())
        .await
        .expect_err("302 stream must fail closed");
    assert!(
        st_err
            .to_string()
            .contains("ntfy stream redirect blocked (302"),
        "{st_err}"
    );
    st_origin.verify().await;
    st_trap.verify().await;
}

#[tokio::test]
async fn publish_bounds_oversized_error_bodies_and_supports_localhost() {
    let (cl_addr, cl_srv) = spawn_raw_http_once(
        b"HTTP/1.1 500 Err\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n".to_vec(),
    )
    .await;
    let err = NtfyAdapter::new(test_config(format!("http://localhost:{}", cl_addr.port())))
        .expect("localhost adapter")
        .send_message("hermes-in", "hi", None)
        .await
        .expect_err("500 must fail");
    assert!(
        err.to_string().contains("exceeds 65536-byte limit"),
        "{err}"
    );
    cl_srv.await.expect("cl srv");

    let big = vec![b'n'; http_guard::ERROR_BODY_MAX_BYTES + 32];
    let (ch_addr, ch_srv) =
        spawn_raw_http_once(chunked_response("502 Bad", &[big.as_slice()])).await;
    let ch_err = NtfyAdapter::new(test_config(format!("http://{ch_addr}")))
        .expect("adapter")
        .send_message("hermes-in", "hi", None)
        .await
        .expect_err("502 must fail");
    assert!(ch_err.to_string().contains("ntfy HTTP 502"), "{ch_err}");
    assert!(ch_err.to_string().len() < 300, "{ch_err}");
    ch_srv.await.expect("ch srv");
}

include!("../ntfy_stream_tests.rs");
