// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

async fn run_weixin_proxy_child() {
    let ctl = reqwest::Client::builder()
        .build()
        .unwrap()
        .get("http://127.0.0.1:9/ctl")
        .send()
        .await
        .unwrap();
    assert_eq!(ctl.status(), reqwest::StatusCode::OK);

    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/s"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"qrcode": "qr-proxy"})))
        .expect(1)
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/p"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "confirmed",
            "ilink_bot_id": "wx_proxy_ok",
            "bot_token": "tok-ok"
        })))
        .expect(1)
        .mount(&srv)
        .await;
    let res = weixin_qr_login_flow_with_timing(
        &srv.uri(),
        "s",
        "p",
        None,
        Duration::from_millis(5),
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(res.0, "wx_proxy_ok");
    srv.verify().await;
}

async fn spawn_weixin_proxy_trap(
    hits: Arc<AtomicUsize>,
) -> (String, tokio::task::JoinHandle<TcpListener>) {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let srv = tokio::spawn(async move {
        let (mut sock, _) = proxy.accept().await.unwrap();
        hits.fetch_add(1, Ordering::SeqCst);
        let mut buf = [0u8; 512];
        let _ = sock.read(&mut buf).await;
        let _ = sock
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
            .await;
        let _ = sock.shutdown().await;
        proxy
    });
    (proxy_url, srv)
}

#[tokio::test]
async fn weixin_qr_bypasses_proxy_for_loopback_in_subprocess() {
    const MARKER: &str = "WEIXIN_QR_PROXY_CHILD_OK";
    if std::env::var_os("HERMES_CLI_WEIXIN_PROXY_CHILD").is_some() {
        run_weixin_proxy_child().await;
        println!("{MARKER}");
        return;
    }
    let hits = Arc::new(AtomicUsize::new(0));
    let (proxy_url, proxy_srv) = spawn_weixin_proxy_trap(Arc::clone(&hits)).await;
    let exe = std::env::current_exe().unwrap(); // nosemgrep: rust.lang.security.current-exe.current-exe
    let (_, module) = module_path!().split_once("::").unwrap();
    let test_name = format!("{module}::weixin_qr_bypasses_proxy_for_loopback_in_subprocess");
    let out = tokio::process::Command::new(&exe)
        .args(["--exact", &test_name, "--nocapture", "--color=never"])
        .env_remove("REQUEST_METHOD")
        .env("HERMES_CLI_WEIXIN_PROXY_CHILD", "1")
        .env("HTTP_PROXY", &proxy_url)
        .env("HTTPS_PROXY", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .env("NO_PROXY", "")
        .env("no_proxy", "")
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains(MARKER));
    let trap = tokio::time::timeout(Duration::from_secs(2), proxy_srv)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err()
    );
}
