use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

use super::http_guard::test_support::{
    chunked_response, mount_redirect_trap, spawn_raw_http_once, userinfo_url,
};
use super::*;

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl AbortOnDrop {
    async fn finish(mut self) {
        tokio::time::timeout(Duration::from_secs(5), &mut self.0)
            .await
            .expect("mock server timed out")
            .expect("mock server task panicked");
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn ha_config(base_url: String) -> HomeAssistantConfig {
    HomeAssistantConfig {
        base_url,
        long_lived_token: "ha-fixture-tok".into(),
        webhook_id: None,
        watch_domains: vec![],
        watch_entities: vec![],
        ignore_entities: vec![],
        watch_all: true,
        cooldown_seconds: 0,
        proxy: AdapterProxyConfig::default(),
    }
}

fn ha_inner_at(base_url: String, handshake_timeout: Duration) -> Arc<HaInner> {
    Arc::new(HaInner {
        base: BasePlatformAdapter::new("tok"),
        config: ha_config(base_url),
        client: Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("test client"),
        watch_domains: HashSet::new(),
        watch_entities: HashSet::new(),
        ignore_entities: HashSet::new(),
        last_event: Mutex::new(HashMap::new()),
        inbound_tx: RwLock::new(None),
        msg_id: AtomicU64::new(0),
        backoff: vec![Duration::from_millis(1)],
        heartbeat: Duration::from_secs(5),
        handshake_timeout,
    })
}

async fn accept_ws_with_auth_and_sub(
    listener: &TcpListener,
    sub_id: u64,
) -> tokio_tungstenite::WebSocketStream<tokio::net::TcpStream> {
    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .expect("accept timed out")
        .expect("accept");
    let mut ws = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::accept_async(stream),
    )
    .await
    .expect("ws accept timed out")
    .expect("ws accept");
    ws.send(Message::Text(r#"{"type":"auth_required"}"#.into()))
        .await
        .expect("send auth_required");
    let _ = tokio::time::timeout(Duration::from_secs(5), ws.next()).await;
    ws.send(Message::Text(r#"{"type":"auth_ok"}"#.into()))
        .await
        .expect("send auth_ok");
    let _ = tokio::time::timeout(Duration::from_secs(5), ws.next()).await;
    let sub_ack = format!(r#"{{"id":{sub_id},"type":"result","success":true}}"#);
    ws.send(Message::Text(sub_ack.into()))
        .await
        .expect("send sub ack");
    ws
}

#[test]
fn ha_config_helpers_and_scalar_edge_cases() {
    let cfg: HomeAssistantConfig =
        serde_json::from_str(r#"{"base_url":"http://ha.local","long_lived_token":"tok"}"#)
            .expect("ha config json");
    assert_eq!(cfg.cooldown_seconds, DEFAULT_COOLDOWN_SECONDS);
    let adapter = HomeAssistantAdapter::new(cfg).expect("adapter");
    assert_eq!(adapter.config().base_url, "http://ha.local");
    assert_eq!(adapter.platform_name(), "homeassistant");

    assert!(truthy(&serde_json::json!(1)));
    assert!(!truthy(&serde_json::json!(0)));
    assert!(!truthy(&serde_json::json!(null)));
    assert_eq!(seconds(&serde_json::json!(null)), None);

    assert_eq!(py_str(&serde_json::json!(true)), "True");
    assert_eq!(py_str(&serde_json::json!(false)), "False");
    assert_eq!(py_str(&serde_json::json!(null)), "None");
    assert_eq!(py_float(f64::NAN), "nan");
    assert_eq!(py_float(f64::INFINITY), "inf");
    assert_eq!(py_float(f64::NEG_INFINITY), "-inf");
    assert_eq!(
        websocket_url("ws://ha.local:8123"),
        "ws://ha.local:8123/api/websocket"
    );
}

#[test]
fn ha_new_validates_base_url() {
    let cred = userinfo_url("http", "127.0.0.1:8123");
    for bad in [
        "",
        "ftp://homeassistant.local:8123",
        cred.as_str(),
        "http://ha.example.com:8123",
        "http://127.1:8123",
        "https://ha.example.com#frag",
        "https://ha.example.com?token=1",
        "https://ha.example.com\r\n",
    ] {
        let err = HomeAssistantAdapter::new(ha_config(bad.to_string()))
            .err()
            .expect("invalid base_url must fail");
        assert!(
            err.to_string().contains("Invalid Home Assistant URL"),
            "{err}"
        );
    }
    for ok in [
        "http://homeassistant.local:8123",
        "http://ha.lan:8123",
        "http://ha.home.arpa:8123",
        "http://homeassistant:8123",
        "http://192.168.1.50:8123",
        "http://10.0.0.2:8123",
        "http://169.254.1.2:8123",
        "http://[fd00::1]:8123",
        "http://[fe80::1]:8123",
        "http://localhost:8123",
        "https://ha.example.com",
    ] {
        assert!(
            HomeAssistantAdapter::new(ha_config(ok.into())).is_ok(),
            "{ok}"
        );
    }
    for bad_public in ["http://93.184.216.34:8123", "http://[2001:db8::1]:8123"] {
        assert!(
            HomeAssistantAdapter::new(ha_config(bad_public.into())).is_err(),
            "{bad_public}"
        );
    }
}

#[test]
fn http_guard_accepts_canonical_loopback_and_rejects_bad_proxy() {
    let base = BasePlatformAdapter::new("fixture-token");
    for ok in [
        "https://graph.facebook.com/v18.0",
        "http://127.0.0.1:8080",
        "http://[::1]:8080",
        "http://[::1]",
        "http://localhost:8080",
        "HTTP://LOCALHOST:8080/",
    ] {
        assert!(
            http_guard::build_https_or_loopback_client(&base, ok, "probe").is_ok(),
            "{ok}"
        );
    }
    let bad_proxy = BasePlatformAdapter::new("fixture-token").with_proxy(AdapterProxyConfig {
        http_proxy: Some("http://[::1".into()),
        socks_proxy: None,
    });
    assert!(
        http_guard::build_https_or_loopback_client(&bad_proxy, "https://example.com", "probe")
            .is_err()
    );
}

#[test]
fn http_guard_rejects_malformed_authority_port_and_non_canonical_loopback() {
    let base = BasePlatformAdapter::new("fixture-token");
    let cred_http = userinfo_url("http", "127.0.0.1:8080");
    for bad in [
        "",
        "   ",
        "no-scheme.example",
        "http://",
        "http:///missing-host",
        "https://example.com%20/",
        "https://@example.com",
        cred_http.as_str(),
        "http://[::1",
        "http://[::1]bad",
        "http://127.0.0.1:0",
        "http://127.0.0.1:99999",
        "http://127.0.0.1:abc",
        "https://example.com\\path",
        "https://example.com/a b",
        "https://[not-ipv6]/",
        "http://0177.0.0.1:8080",
        "http://2130706433:8080",
        "http://127.0.0.2:8080",
        "http://[::ffff:127.0.0.1]:8080",
        "http://localhost.:8080",
        "http://sub.localhost:8080",
        "http://homeassistant.local:8123",
    ] {
        assert!(
            http_guard::build_https_or_loopback_client(&base, bad, "probe").is_err(),
            "expected err for {bad:?}"
        );
    }
}

#[tokio::test]
async fn ha_edit_and_poisoned_run_task_lock_recovery() {
    let adapter = Arc::new(
        HomeAssistantAdapter::new(ha_config("http://127.0.0.1:1".into())).expect("adapter"),
    );
    adapter
        .edit_message("ha_events", "1", "hi")
        .await
        .expect("edit noop");
    let poison_ref = Arc::clone(&adapter);
    let _ = tokio::task::spawn(async move {
        let _guard = poison_ref.run_task.lock().expect("lock run_task");
        panic!("poison run_task");
    })
    .await;
    adapter.start().await.expect("start after poison");
    adapter.stop().await.expect("stop after poison");
}

#[tokio::test]
async fn ha_handshake_timeout_and_corrupt_ws_frame_fail() {
    let timeout_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let timeout_addr = timeout_listener.local_addr().expect("addr");
    let timeout_server = AbortOnDrop(tokio::spawn(async move {
        let (_stream, _) = tokio::time::timeout(Duration::from_secs(5), timeout_listener.accept())
            .await
            .expect("accept timed out")
            .expect("accept");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }));
    let timeout_inner = ha_inner_at(format!("http://{timeout_addr}"), Duration::from_millis(30));
    assert!(timeout_inner.connect().await.is_err());
    timeout_server.finish().await;

    let bad_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let bad_addr = bad_listener.local_addr().expect("addr");
    let bad_server = AbortOnDrop(tokio::spawn(async move {
        let (stream, _) = tokio::time::timeout(Duration::from_secs(5), bad_listener.accept())
            .await
            .expect("accept timed out")
            .expect("accept");
        let ws = tokio::time::timeout(
            Duration::from_secs(5),
            tokio_tungstenite::accept_async(stream),
        )
        .await
        .expect("ws accept timed out")
        .expect("ws accept");
        let mut raw = ws.into_inner();
        let _ = raw.write_all(&[0x81, 0x02, 0xff, 0xfe]).await;
        let _ = raw.shutdown().await;
    }));
    let bad_ha = ha_inner_at(format!("http://{bad_addr}"), Duration::from_secs(5));
    assert!(bad_ha.connect().await.is_err());
    bad_server.finish().await;
}

#[tokio::test]
async fn ha_run_handles_closed_inbox_corrupt_frame_and_handshake_close() {
    let run_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let run_addr = run_listener.local_addr().expect("addr");
    let run_ha = ha_inner_at(format!("http://{run_addr}"), Duration::from_secs(5));
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    *run_ha.inbound_tx.write().await = Some(tx);

    let run_ha_stop = run_ha.clone();
    let run_server = AbortOnDrop(tokio::spawn(async move {
        let mut ws1 = accept_ws_with_auth_and_sub(&run_listener, 1).await;
        ws1.send(Message::Text(
            r#"{"type":"event","event":{"data":{"entity_id":"light.k","old_state":{"state":"off"},"new_state":{"state":"on"}}}}"#.into(),
        ))
        .await
        .expect("send event");
        let _ = ws1.close(None).await;

        let ws2 = accept_ws_with_auth_and_sub(&run_listener, 2).await;
        let mut raw2 = ws2.into_inner();
        let _ = raw2.write_all(&[0x81, 0x02, 0xff, 0xfe]).await;
        let _ = raw2.shutdown().await;

        let (s3, _) = tokio::time::timeout(Duration::from_secs(5), run_listener.accept())
            .await
            .expect("accept 3 timed out")
            .expect("accept 3");
        drop(s3);
        run_ha_stop.base.mark_stopped();
    }));

    run_ha.base.mark_running();
    tokio::time::timeout(Duration::from_secs(5), run_ha.clone().run())
        .await
        .expect("run exited");
    run_server.finish().await;
}

#[tokio::test]
async fn ha_rest_blocks_redirects_without_leaking_bearer_token() {
    let (origin, trap) = mount_redirect_trap("POST", "/api/services/notify/mobile_app", 307).await;
    let adapter = HomeAssistantAdapter::new(ha_config(origin.uri())).expect("adapter");
    let err = adapter
        .send_notification("mobile_app", "secret alert")
        .await
        .expect_err("307 must fail closed");
    assert!(
        err.to_string().contains("HA notify redirect blocked (307"),
        "{err}"
    );
    origin.verify().await;
    trap.verify().await;
}

#[tokio::test]
async fn ha_rest_bounds_oversized_error_bodies_and_supports_localhost() {
    let (cl_addr, cl_srv) = spawn_raw_http_once(
        b"HTTP/1.1 500 Err\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n".to_vec(),
    )
    .await;
    let err = HomeAssistantAdapter::new(ha_config(format!("http://{cl_addr}")))
        .expect("adapter")
        .send_persistent_notification("hi")
        .await
        .expect_err("500 must fail");
    assert!(
        err.to_string().contains("exceeds 65536-byte limit"),
        "{err}"
    );
    cl_srv.await.expect("cl srv");

    let big = vec![b'x'; http_guard::ERROR_BODY_MAX_BYTES + 64];
    let (ch_addr, ch_srv) =
        spawn_raw_http_once(chunked_response("503 Busy", &[big.as_slice()])).await;
    let ch_err =
        HomeAssistantAdapter::new(ha_config(format!("http://localhost:{}", ch_addr.port())))
            .expect("localhost adapter")
            .call_service("light", "turn_on", &serde_json::json!({}))
            .await
            .expect_err("503 must fail");
    assert!(ch_err.to_string().ends_with("...[truncated]"), "{ch_err}");
    ch_srv.await.expect("ch srv");
}
