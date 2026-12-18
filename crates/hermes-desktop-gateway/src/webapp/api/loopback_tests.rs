use std::net::SocketAddr;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use axum::http::header;
use axum::http::StatusCode;
use axum::routing::get;
use axum::Router;

use super::build_loopback_http_client;
use super::loopback_http_client;
use super::LOOPBACK_HTTP_CONNECT_TIMEOUT;
use super::LOOPBACK_HTTP_REQUEST_TIMEOUT;

const PROXY_CHILD_ENV: &str = "HERMES_WEBAPP_API_LOOPBACK_PROXY_CHILD";

#[test]
fn loopback_http_client_reuses_one_pooled_instance_and_safe_defaults() {
    assert_eq!(LOOPBACK_HTTP_CONNECT_TIMEOUT, Duration::from_secs(5));
    assert_eq!(LOOPBACK_HTTP_REQUEST_TIMEOUT, Duration::from_secs(30));

    let first = loopback_http_client().expect("first pooled client");
    let second = loopback_http_client().expect("second pooled client");
    assert!(
        std::ptr::eq(first, second),
        "loopback_http_client must reuse the same pooled instance"
    );
}

#[tokio::test]
async fn loopback_http_client_disables_redirects_and_resolves_localhost() {
    let app = Router::new()
        .route(
            "/redirect",
            get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/target")]) }),
        )
        .route("/target", get(|| async { "reached-target" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let port = listener.local_addr().expect("listener address").port();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = loopback_http_client().expect("pooled loopback HTTP client");
    let redirect_resp = client
        .get(format!("http://localhost:{port}/redirect"))
        .send()
        .await
        .expect("send redirect request");
    assert_eq!(redirect_resp.status(), StatusCode::FOUND);
    assert_eq!(
        redirect_resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/target")
    );

    let target_resp = client
        .get(format!("http://localhost:{port}/target"))
        .send()
        .await
        .expect("send target request");
    assert_eq!(target_resp.status(), StatusCode::OK);
    assert_eq!(
        target_resp.text().await.expect("read target body"),
        "reached-target"
    );
    server.abort();
}

#[tokio::test]
async fn build_loopback_http_client_enforces_request_timeout() {
    let app = Router::new().route(
        "/slow",
        get(|| async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            "too-late"
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind slow listener");
    let addr = listener.local_addr().expect("slow listener address");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = build_loopback_http_client(Duration::from_secs(5), Duration::from_millis(80))
        .expect("build short-timeout client");
    let err = client
        .get(format!("http://{addr}/slow"))
        .send()
        .await
        .expect_err("slow route must time out");
    assert!(err.is_timeout(), "expected timeout error, got: {err}");
    server.abort();
}

fn build_proxy_trap_child_command(proxy_addr: SocketAddr) -> tokio::process::Command {
    let proxy_url = format!("http://{proxy_addr}");
    let exe = std::env::current_exe().expect("test executable"); // nosemgrep: rust.lang.security.current-exe.current-exe
    let mut cmd = tokio::process::Command::new(exe);
    cmd.env_clear()
        .env(PROXY_CHILD_ENV, "1")
        .env("HTTP_PROXY", &proxy_url)
        .env("http_proxy", &proxy_url)
        .env("HTTPS_PROXY", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .env("NO_PROXY", "")
        .kill_on_drop(true);
    for key in ["PATH", "SystemRoot", "TEMP", "TMP", "LLVM_PROFILE_FILE"] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    let (_, test_module) = module_path!().split_once("::").expect("nested test module");
    let test_name = format!("{test_module}::loopback_http_client_bypasses_ambient_http_proxy");
    cmd.args(["--exact", &test_name, "--color", "never"]);
    cmd
}

async fn run_proxy_bypass_child_assertion() {
    let app = Router::new().route("/ok", get(|| async { "direct-loopback" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback target");
    let addr = listener.local_addr().expect("target address");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let resp = loopback_http_client()
        .expect("pooled loopback HTTP client")
        .get(format!("http://{addr}/ok"))
        .send()
        .await
        .expect("direct loopback GET must bypass ambient proxy");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.text().await.expect("body"), "direct-loopback");
    server.abort();
}

#[tokio::test]
async fn loopback_http_client_bypasses_ambient_http_proxy() {
    if std::env::var_os(PROXY_CHILD_ENV).is_some() {
        run_proxy_bypass_child_assertion().await;
        return;
    }
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind proxy trap");
    let proxy_addr = proxy.local_addr().expect("proxy trap address");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    let trap = tokio::spawn(async move {
        while let Ok((stream, _)) = proxy.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });

    let mut cmd = build_proxy_trap_child_command(proxy_addr);
    let output = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .expect("proxy bypass child completed in time")
        .expect("spawn proxy bypass child");
    trap.abort();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed; 0 failed"),
        "proxy bypass child exited {}:\n{stdout}\n{stderr}",
        output.status
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "loopback client must never connect to ambient HTTP_PROXY"
    );
}
