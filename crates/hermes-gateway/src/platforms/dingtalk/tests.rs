use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::http_guard::test_support::{
    chunked_response, mount_redirect_trap, spawn_raw_http_once, userinfo_url,
};
use super::*;

mod stream_contract {
    include!("../dingtalk_stream_contract.rs");
}

fn sample_cfg() -> DingTalkConfig {
    DingTalkConfig {
        client_id: "test_client".into(),
        client_secret: "test_secret".into(),
        openapi_endpoint: "https://api.dingtalk.com".into(),
        proxy: AdapterProxyConfig::default(),
    }
}

fn adapter_at(openapi_endpoint: String) -> DingTalkAdapter {
    DingTalkAdapter::new(DingTalkConfig {
        openapi_endpoint,
        ..sample_cfg()
    })
    .expect("dingtalk adapter")
}

fn callback_frame_json(message_id: &str, msg_id: &str, text: &str) -> String {
    let data = serde_json::json!({
        "conversationId": "conv-1",
        "senderId": "user-1",
        "conversationType": "1",
        "msgtype": "text",
        "text": { "content": text },
        "msgId": msg_id,
        "sessionWebhook": "https://api.dingtalk.com/v1.0/robot/oapi/inbound/xxx",
    });
    serde_json::json!({
        "type": "CALLBACK",
        "headers": {
            "topic": CHATBOT_TOPIC,
            "messageId": message_id,
        },
        "data": data.to_string(),
    })
    .to_string()
}

#[test]
fn build_ack_shape_matches_stream_contract() {
    let v = DingTalkAdapter::build_ack(Some("abc-123"));
    assert_eq!(v.get("code"), Some(&serde_json::json!(200)));
    assert_eq!(v.get("message"), Some(&serde_json::json!("OK")));
    let headers = v.get("headers").expect("headers");
    assert_eq!(
        headers.get("messageId"),
        Some(&serde_json::json!("abc-123"))
    );
    assert_eq!(
        headers.get("contentType"),
        Some(&serde_json::json!("application/json"))
    );
    let data = v.get("data").and_then(|d| d.as_str()).expect("data str");
    let parsed: Value = serde_json::from_str(data).expect("data json");
    assert_eq!(parsed.get("response"), Some(&serde_json::json!("OK")));

    let v2 = DingTalkAdapter::build_ack(None);
    assert_eq!(
        v2.pointer("/headers/messageId").and_then(|x| x.as_str()),
        Some("")
    );
}

#[test]
fn new_validates_openapi_endpoint_url() {
    let cred = userinfo_url("https", "api.dingtalk.com");
    for bad in [
        "",
        "http://api.dingtalk.com",
        cred.as_str(),
        "https://api.dingtalk.com#frag",
        "https://api.dingtalk.com?a=1",
        "https://api.dingtalk.com\r\n",
        "http://127.1:8080",
    ] {
        let err = DingTalkAdapter::new(DingTalkConfig {
            openapi_endpoint: bad.to_string(),
            ..sample_cfg()
        })
        .err()
        .expect("invalid openapi_endpoint must fail");
        assert!(
            err.to_string().contains("Invalid DingTalk OpenAPI URL"),
            "{err}"
        );
    }
}

async fn mount_open_ws_mock(ws_addr: std::net::SocketAddr) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1.0/gateway/connections/open"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "endpoint": format!("ws://{ws_addr}"), "ticket": "t"
        })))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn handle_ws_callback_acks_text_empty_and_duplicates() {
    let adapter = DingTalkAdapter::new(sample_cfg()).expect("adapter");
    let inner = adapter.test_inner();

    let ack_line = DingTalkAdapter::handle_ws_message(
        &inner,
        &callback_frame_json("ws-mid-9", "ding-1", "hi"),
    )
    .await
    .expect("ok")
    .expect("ack");
    let ack: Value = serde_json::from_str(&ack_line).expect("ack json");
    assert_eq!(
        ack.pointer("/headers/messageId").and_then(|x| x.as_str()),
        Some("ws-mid-9")
    );

    let empty =
        DingTalkAdapter::handle_ws_message(&inner, &callback_frame_json("mid-empty", "m2", "   "))
            .await
            .expect("ok")
            .expect("ack");
    assert!(empty.contains("mid-empty"));

    let dup = callback_frame_json("mid-dup", "same-msg", "x");
    assert!(DingTalkAdapter::handle_ws_message(&inner, &dup)
        .await
        .expect("a1")
        .is_some());
    assert!(DingTalkAdapter::handle_ws_message(&inner, &dup)
        .await
        .expect("a2")
        .is_some());
}

#[tokio::test]
async fn handle_ws_callback_filters_topics_and_disconnects() {
    let adapter = DingTalkAdapter::new(sample_cfg()).expect("adapter");
    let inner = adapter.test_inner();

    let wrong_topic = serde_json::json!({
        "type": "CALLBACK",
        "headers": { "topic": "/other/topic", "messageId": "x" },
        "data": "{}",
    });
    assert!(
        DingTalkAdapter::handle_ws_message(&inner, &wrong_topic.to_string())
            .await
            .expect("wrong topic")
            .is_none()
    );

    let disc = serde_json::json!({"type": "SYSTEM", "headers": { "topic": "disconnect" }});
    let err = DingTalkAdapter::handle_ws_message(&inner, &disc.to_string())
        .await
        .expect_err("disconnect");
    assert!(matches!(err, GatewayError::ConnectionFailed(s) if s.contains("disconnect")));
}

#[tokio::test]
async fn dingtalk_parsing_and_dedup_edge_cases() {
    let adapter = adapter_at("http://127.0.0.1:1".into());
    assert_eq!(adapter.config().client_id, "test_client");
    assert_eq!(adapter.platform_name(), "dingtalk");
    adapter
        .edit_message("c", "m", "t")
        .await
        .expect("edit noop");

    let inner = adapter.test_inner();
    assert!(DingTalkAdapter::open_connection(&inner).await.is_err());

    let rt_empty = serde_json::json!({"conversationId": "c", "msgtype": "richText", "content": {}});
    assert_eq!(
        DingTalkAdapter::parse_callback_data(&rt_empty)
            .expect("richText")
            .text,
        ""
    );
    let unknown = serde_json::json!({"conversationId": "c", "msgtype": "image"});
    assert_eq!(
        DingTalkAdapter::parse_callback_data(&unknown)
            .expect("unknown")
            .text,
        ""
    );

    {
        let mut map = inner.seen.write().await;
        let now = Instant::now();
        for i in 0..=DEDUP_MAX {
            map.insert(format!("old-{i}"), now);
        }
    }
    assert!(!DingTalkAdapter::is_dup(&inner, "fresh-id").await);
}

#[tokio::test]
async fn dingtalk_ws_system_and_ignored_callback_cases() {
    let inner = adapter_at("http://127.0.0.1:1".into()).test_inner();
    let sys_ping = serde_json::json!({"type": "SYSTEM", "headers": {"topic": "ping"}});
    assert!(
        DingTalkAdapter::handle_ws_message(&inner, &sys_ping.to_string())
            .await
            .expect("ping")
            .is_none()
    );
    let no_conv = serde_json::json!({
        "type": "CALLBACK", "headers": {"topic": CHATBOT_TOPIC, "messageId": "m1"}, "data": {}
    });
    assert!(
        DingTalkAdapter::handle_ws_message(&inner, &no_conv.to_string())
            .await
            .expect("no_conv")
            .is_some()
    );
    let bad_wh = serde_json::json!({
        "type": "CALLBACK",
        "headers": {"topic": CHATBOT_TOPIC, "messageId": "m2"},
        "data": {
            "conversationId": "c2", "senderId": "u", "msgtype": "text",
            "text": {"content": "hi"}, "sessionWebhook": "https://evil.invalid/hook"
        }
    });
    assert!(
        DingTalkAdapter::handle_ws_message(&inner, &bad_wh.to_string())
            .await
            .expect("bad_wh")
            .is_some()
    );
}

#[tokio::test]
async fn dingtalk_ws_stream_item_handles_close_error_and_binary() {
    let inner = adapter_at("http://127.0.0.1:1".into()).test_inner();
    let mut sink = futures::sink::drain::<WsMessage>();
    assert!(
        !DingTalkAdapter::handle_ws_stream_item(
            &inner,
            &mut sink,
            Some(Ok(WsMessage::Close(None))),
        )
        .await
    );
    assert!(
        !DingTalkAdapter::handle_ws_stream_item(
            &inner,
            &mut sink,
            Some(Err(tokio_tungstenite::tungstenite::Error::ConnectionClosed)),
        )
        .await
    );
    assert!(
        DingTalkAdapter::handle_ws_stream_item(
            &inner,
            &mut sink,
            Some(Ok(WsMessage::Binary(Default::default()))),
        )
        .await
    );
}

#[tokio::test]
async fn stream_once_error_branches_return_not_connected() {
    for (status, body) in [
        (500, serde_json::json!({})),
        (200, serde_json::json!({"endpoint": "", "ticket": ""})),
        (
            200,
            serde_json::json!({"endpoint": "not a url", "ticket": "t"}),
        ),
        (
            200,
            serde_json::json!({"endpoint": "ws://127.0.0.1:1", "ticket": "t"}),
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1.0/gateway/connections/open"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
        let a = adapter_at(server.uri());
        assert_eq!(
            DingTalkAdapter::stream_once(&a.test_inner()).await,
            (false, false)
        );
    }
}

#[tokio::test]
async fn stream_loop_and_start_exit_cleanly_on_stop() {
    let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let ws_addr = ws_listener.local_addr().expect("addr");
    let (conn_tx, conn_rx) = tokio::sync::oneshot::channel();
    let ws_peer = tokio::spawn(async move {
        let (stream, _) = ws_listener.accept().await.expect("accept");
        let mut ws = tokio_tungstenite::accept_async(stream).await.expect("ws");
        let _ = conn_tx.send(());
        let _ = ws.next().await;
    });
    let server = mount_open_ws_mock(ws_addr).await;
    let inner_stop = adapter_at(server.uri()).test_inner();
    inner_stop.base.mark_running();
    let stopper = inner_stop.clone();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_clone = done.clone();
    let notify_task = tokio::spawn(async move {
        let _ = conn_rx.await;
        while !done_clone.load(std::sync::atomic::Ordering::Relaxed) {
            stopper.stop.notify_waiters();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    tokio::time::timeout(
        Duration::from_secs(5),
        DingTalkAdapter::stream_loop(inner_stop.clone()),
    )
    .await
    .expect("stream_loop timed out");
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    notify_task.await.expect("notify task");
    ws_peer.abort();

    inner_stop.base.mark_stopped();
    DingTalkAdapter::stream_loop(inner_stop).await;

    let adapter_start = adapter_at(server.uri());
    adapter_start.start().await.expect("start");
    adapter_start.inner.base.mark_stopped();
    adapter_start.inner.stop.notify_waiters();
    let handle = adapter_start.run_task.write().await.take().expect("task");
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("start task timed out")
        .expect("start task");
}

#[tokio::test]
async fn stream_once_returns_connected_on_clean_ws_close() {
    let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let ws_addr = ws_listener.local_addr().expect("addr");
    let ws_peer = tokio::spawn(async move {
        let (stream, _) = ws_listener.accept().await.expect("accept");
        let mut ws = tokio_tungstenite::accept_async(stream).await.expect("ws");
        ws.close(None).await.expect("close");
    });
    let server = mount_open_ws_mock(ws_addr).await;
    let inner = adapter_at(server.uri()).test_inner();
    inner.base.mark_running();
    let outcome =
        tokio::time::timeout(Duration::from_secs(5), DingTalkAdapter::stream_once(&inner))
            .await
            .expect("stream_once timed out");
    assert_eq!(outcome, (true, false));
    tokio::time::timeout(Duration::from_secs(5), ws_peer)
        .await
        .expect("ws_peer timed out")
        .expect("ws_peer");
}

#[tokio::test]
async fn open_connection_and_session_webhook_block_redirects() {
    let (open_origin, open_trap) =
        mount_redirect_trap("POST", "/v1.0/gateway/connections/open", 307).await;
    let open_inner = adapter_at(open_origin.uri()).test_inner();
    let open_err = DingTalkAdapter::open_connection(&open_inner)
        .await
        .expect_err("307 must fail closed");
    assert!(
        open_err.to_string().contains("redirect blocked (307"),
        "{open_err}"
    );
    open_origin.verify().await;
    open_trap.verify().await;

    let (wh_origin, wh_trap) = mount_redirect_trap("POST", "/session", 302).await;
    let adapter = adapter_at(wh_origin.uri());
    adapter
        .inner
        .session_webhooks
        .write()
        .await
        .insert("conv-1".into(), format!("{}/session", wh_origin.uri()));
    let wh_err = adapter
        .send_markdown_session("conv-1", "Hermes", "secret")
        .await
        .expect_err("302 must fail closed");
    assert!(
        wh_err.to_string().contains("redirect blocked (302"),
        "{wh_err}"
    );
    wh_origin.verify().await;
    wh_trap.verify().await;
}

#[tokio::test]
async fn open_connection_and_session_webhook_bound_oversized_responses() {
    let (cl_addr, cl_srv) = spawn_raw_http_once(
        b"HTTP/1.1 500 Err\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n".to_vec(),
    )
    .await;
    let inner = adapter_at(format!("http://localhost:{}", cl_addr.port())).test_inner();
    let err = DingTalkAdapter::open_connection(&inner)
        .await
        .expect_err("500 must fail");
    assert!(
        err.to_string().contains("exceeds 65536-byte limit"),
        "{err}"
    );
    cl_srv.await.expect("cl srv");

    let (json_addr, json_srv) = spawn_raw_http_once(
        b"HTTP/1.1 200 OK\r\nContent-Length: 3000000\r\nConnection: close\r\n\r\n".to_vec(),
    )
    .await;
    let json_err =
        DingTalkAdapter::open_connection(&adapter_at(format!("http://{json_addr}")).test_inner())
            .await
            .expect_err("oversized json must fail");
    assert!(
        json_err
            .to_string()
            .contains("DingTalk open_connection json:"),
        "{json_err}"
    );
    json_srv.await.expect("json srv");

    let big = vec![b'd'; http_guard::ERROR_BODY_MAX_BYTES + 32];
    let (wh_addr, wh_srv) =
        spawn_raw_http_once(chunked_response("502 Bad", &[big.as_slice()])).await;
    let wh_adapter = adapter_at(format!("http://{wh_addr}"));
    wh_adapter
        .inner
        .session_webhooks
        .write()
        .await
        .insert("conv-1".into(), format!("http://{wh_addr}/session"));
    let wh_err = wh_adapter
        .send_markdown_session("conv-1", "Hermes", "hi")
        .await
        .expect_err("502 must fail");
    assert!(wh_err.to_string().ends_with("...[truncated]"), "{wh_err}");
    wh_srv.await.expect("wh srv");
}

#[tokio::test]
async fn open_connection_reads_a_json_reply_well_under_the_size_limit() {
    let pad = "p".repeat(1_500_000);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1.0/gateway/connections/open"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "endpoint": "wss://example.com", "ticket": "t", "pad": pad
        })))
        .mount(&server)
        .await;
    let value = DingTalkAdapter::open_connection(&adapter_at(server.uri()).test_inner())
        .await
        .expect("reply under the 2 MiB limit must be read");
    assert_eq!(value["pad"].as_str().map(str::len), Some(1_500_000));
}
