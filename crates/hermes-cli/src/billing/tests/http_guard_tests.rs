use super::*;
use crate::test_env_lock;
use serde_json::json;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BILLING_PROXY_CHILD_ENV: &str = "HERMES_BILLING_PROXY_CHILD";

async fn spawn_async_raw_server(response: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind raw async server");
    let port = listener.local_addr().expect("raw server addr").port();
    let handle = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await;
            let _ = stream.write_all(&response).await;
            let _ = stream.shutdown().await;
        }
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

#[tokio::test]
async fn billing_endpoints_reject_all_redirects_without_forwarding_bearer() {
    let _guard = test_env_lock::lock_async().await;
    let target = MockServer::start().await;
    Mock::given(path("/steal"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"stolen": true})))
        .expect(0)
        .mount(&target)
        .await;

    let origin = MockServer::start().await;
    let _env = set_portal_env(Some(&origin.uri()));
    let steal_url = format!("{}/steal", target.uri());
    for (verb, route, code) in [
        ("GET", "/api/billing/state", 302u16),
        ("GET", "/api/billing/charge/ch_9", 307),
        ("PATCH", "/api/billing/auto-top-up", 308),
    ] {
        Mock::given(method(verb))
            .and(path(route))
            .and(header("authorization", "Bearer secret-billing-tok"))
            .respond_with(ResponseTemplate::new(code).insert_header("Location", steal_url.as_str()))
            .expect(1)
            .mount(&origin)
            .await;
    }

    let client =
        NousBillingClient::from_state(&sample_state("secret-billing-tok".into(), origin.uri()))
            .expect("billing client");
    let state_err = client
        .get_state()
        .await
        .expect_err("state redirect rejected");
    assert_eq!(state_err.status, Some(302));
    assert_eq!(state_err.error.as_deref(), Some("redirect_rejected"));

    let status_err = client
        .get_charge_status("ch_9")
        .await
        .expect_err("charge status redirect rejected");
    assert_eq!(status_err.status, Some(307));

    let patch_err = client
        .patch_auto_reload(true, "10", "25")
        .await
        .expect_err("auto-reload redirect rejected");
    assert_eq!(patch_err.status, Some(308));
}

#[tokio::test]
async fn portal_base_url_validation_rejects_remote_http_userinfo_and_controls() {
    let _guard = test_env_lock::lock_async().await;
    let _env = set_portal_env(None);
    let user = "portal-user";
    let pass = "portal-pass";
    let with_creds = format!("https://{user}:{pass}@portal.nousresearch.com");
    let cases = [
        "http://portal.nousresearch.com",
        "http://127.0.0.2:8080",
        "http://[::ffff:127.0.0.1]:8080",
        "http://localhost.:8080",
        "https://portal.nousresearch.com\r\n",
        "https://portal.nousresearch.com\\x",
        "https://portal.nousresearch.com?a=1",
        "https://portal.nousresearch.com#frag",
        with_creds.as_str(),
    ];
    for raw in cases {
        let err = NousBillingClient::from_state(&sample_state("tok".into(), raw.into()))
            .err()
            .expect("unsafe portal base URL must fail");
        assert_eq!(err.kind, BillingErrorKind::InvalidRequest);
        assert_eq!(err.error.as_deref(), Some("invalid_portal_base_url"));
        assert!(err.message.contains("valid base URL"));
    }

    let manual = NousBillingClient {
        access_token: "tok".into(),
        portal_base_url: "http://remote.example".into(),
        client: reqwest::Client::new(),
    };
    let post_err = manual
        .post_charge("10", "key-1")
        .await
        .expect_err("direct post_charge must also validate base URL");
    assert_eq!(post_err.error.as_deref(), Some("invalid_portal_base_url"));
}

#[tokio::test]
async fn portal_env_control_chars_and_client_builder_errors_fail_closed() {
    let _guard = test_env_lock::lock_async().await;
    let _env = set_portal_env(None);
    let init_err =
        http_guard::finalize_billing_client(reqwest::Client::builder().user_agent("\r\n"))
            .expect_err("invalid client builder must fail");
    assert_eq!(init_err.kind, BillingErrorKind::Network);

    let https_client = NousBillingClient::from_state(&sample_state(
        "tok".into(),
        "https://portal.nousresearch.com".into(),
    ))
    .expect("non-loopback HTTPS client must build");
    assert_eq!(
        https_client.portal_base_url(),
        "https://portal.nousresearch.com"
    );

    std::env::set_var("HERMES_PORTAL_BASE_URL", "   ");
    assert_eq!(resolve_portal_base_url(None), DEFAULT_PORTAL_BASE_URL);
    std::env::set_var(
        "HERMES_PORTAL_BASE_URL",
        "https://portal.nousresearch.com\r\n",
    );
    let env_err = NousBillingClient::from_state(&sample_state(
        "tok".into(),
        "https://portal.nousresearch.com".into(),
    ))
    .err()
    .expect("env portal URL with CRLF must fail");
    assert_eq!(env_err.error.as_deref(), Some("invalid_portal_base_url"));
}

#[tokio::test]
async fn billing_reads_cap_declared_and_chunked_oversize_and_transport_errors() {
    let _guard = test_env_lock::lock_async().await;
    let oversize_cl =
        b"HTTP/1.1 200 OK\r\nContent-Length: 2097152\r\nConnection: close\r\n\r\n".to_vec();
    let (cl_url, cl_task) = spawn_async_raw_server(oversize_cl).await;
    let _env = set_portal_env(Some(&cl_url));
    let cl_client =
        NousBillingClient::from_state(&sample_state("tok".into(), cl_url)).expect("cl client");
    let cl_err = cl_client
        .get_state()
        .await
        .expect_err("declared oversize state must fail");
    assert_eq!(cl_err.error.as_deref(), Some("invalid_response"));
    cl_task.await.expect("cl server");

    let chunk_payload = "x".repeat(http_guard::BILLING_MAX_RESPONSE_BYTES + 32);
    let chunked_reply = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{chunk_payload}\r\n0\r\n\r\n",
        chunk_payload.len()
    )
    .into_bytes();
    let (chunk_url, chunk_task) = spawn_async_raw_server(chunked_reply.clone()).await;
    std::env::set_var("HERMES_PORTAL_BASE_URL", &chunk_url);
    let chunk_client = NousBillingClient::from_state(&sample_state("tok".into(), chunk_url))
        .expect("chunk client");
    let patch_err = chunk_client
        .patch_auto_reload(true, "10", "25")
        .await
        .expect_err("chunked oversize PATCH must fail");
    assert_eq!(patch_err.error.as_deref(), Some("invalid_response"));
    chunk_task.await.expect("chunk server");

    let truncated =
        b"HTTP/1.1 200 OK\r\nContent-Length: 128\r\nConnection: close\r\n\r\nhi".to_vec();
    let (trunc_url, trunc_task) = spawn_async_raw_server(truncated).await;
    std::env::set_var("HERMES_PORTAL_BASE_URL", &trunc_url);
    let trunc_client = NousBillingClient::from_state(&sample_state("tok".into(), trunc_url))
        .expect("trunc client");
    let trunc_err = trunc_client
        .get_state()
        .await
        .expect_err("truncated stream must fail");
    assert_eq!(trunc_err.error.as_deref(), Some("invalid_response"));
    trunc_task.await.expect("trunc server");
}

#[tokio::test]
async fn billing_handles_empty_non_json_and_oversized_error_responses() {
    let _guard = test_env_lock::lock_async().await;
    assert_eq!(http_guard::parse_lenient_json(b"   \n\t"), json!({}));
    assert_eq!(http_guard::parse_lenient_json(b"not-json"), json!({}));

    let oversize_err =
        b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 9\r\nContent-Length: 2097152\r\nConnection: close\r\n\r\n"
            .to_vec();
    let (url, task) = spawn_async_raw_server(oversize_err).await;
    let _env = set_portal_env(Some(&url));
    let client = NousBillingClient::from_state(&sample_state("tok".into(), url)).expect("client");
    let err = client
        .get_state()
        .await
        .expect_err("oversized 429 must still map rate-limit status");
    assert_eq!(err.kind, BillingErrorKind::RateLimited);
    assert_eq!(err.status, Some(429));
    assert_eq!(err.retry_after, Some(9));
    task.await.expect("oversize 429 server");
}

async fn run_billing_proxy_child_probe() {
    let body = br#"{"org":{"name":"LocalOrg","role":"ADMIN"},"balanceUsd":"5"}"#;
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut full = reply.into_bytes();
    full.extend_from_slice(body);

    let (ip_url, ip_task) = spawn_async_raw_server(full.clone()).await;
    let ip_client =
        NousBillingClient::from_state(&sample_state("tok".into(), ip_url)).expect("ip client");
    assert_eq!(
        ip_client
            .get_state()
            .await
            .expect("ip state")
            .org_name
            .as_deref(),
        Some("LocalOrg")
    );
    ip_task.await.expect("ip server");

    let (raw_url, lh_task) = spawn_async_raw_server(full).await;
    let port = raw_url.rsplit_once(':').expect("port").1;
    let lh_url = format!("http://localhost:{port}");
    let lh_client =
        NousBillingClient::from_state(&sample_state("tok".into(), lh_url)).expect("lh client");
    assert_eq!(
        lh_client
            .get_state()
            .await
            .expect("lh state")
            .org_name
            .as_deref(),
        Some("LocalOrg")
    );
    lh_task.await.expect("lh server");
}

fn spawn_billing_proxy_child(proxy_addr: SocketAddr, test_name: &str) -> std::process::Output {
    let proxy = format!("http://{proxy_addr}");
    let exe = std::env::current_exe().expect("test binary"); // nosemgrep: rust.lang.security.current-exe.current-exe
    let mut command = std::process::Command::new(exe);
    command
        .env_clear()
        .envs([
            (BILLING_PROXY_CHILD_ENV, "1"),
            ("HTTP_PROXY", proxy.as_str()),
            ("HTTPS_PROXY", proxy.as_str()),
            ("ALL_PROXY", proxy.as_str()),
            ("http_proxy", proxy.as_str()),
            ("https_proxy", proxy.as_str()),
            ("all_proxy", proxy.as_str()),
            ("NO_PROXY", ""),
            ("no_proxy", ""),
        ])
        .args(["--exact", test_name, "--color", "never"]);
    for var in [
        "SystemRoot",
        "WINDIR",
        "PATH",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "DYLD_FALLBACK_LIBRARY_PATH",
        "LLVM_PROFILE_FILE",
    ] {
        if let Some(value) = std::env::var_os(var) {
            command.env(var, value);
        }
    }
    command.output().expect("run billing proxy child")
}

#[tokio::test]
async fn isolated_child_proves_billing_loopback_bypasses_proxy() {
    if std::env::var_os(BILLING_PROXY_CHILD_ENV).is_some() {
        run_billing_proxy_child_probe().await;
        return;
    }
    let trap = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind trap proxy");
    let trap_addr = trap.local_addr().expect("trap addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let hits_bg = Arc::clone(&hits);
    let done_bg = Arc::clone(&done);
    let trap_task = tokio::spawn(async move {
        while !done_bg.load(Ordering::SeqCst) {
            let accepted =
                tokio::time::timeout(std::time::Duration::from_millis(20), trap.accept()).await;
            if matches!(accepted, Ok(Ok(_))) {
                hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        }
    });

    let (_, module) = module_path!().split_once("::").expect("module path");
    let name = format!("{module}::isolated_child_proves_billing_loopback_bypasses_proxy");
    let out = tokio::task::spawn_blocking(move || spawn_billing_proxy_child(trap_addr, &name))
        .await
        .expect("join child");
    done.store(true, Ordering::SeqCst);
    trap_task.await.expect("trap task");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{stderr}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "loopback billing traffic must bypass proxy"
    );
}

async fn read_raw_reply(
    reply: String,
    max_bytes: usize,
) -> Result<Vec<u8>, http_guard::BoundedReadError> {
    let (url, task) = spawn_async_raw_server(reply.into_bytes()).await;
    let resp = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client")
        .get(&url)
        .send()
        .await
        .expect("raw reply");
    let read = http_guard::read_bounded_response_bytes(resp, max_bytes).await;
    task.await.expect("raw server");
    read
}

#[tokio::test]
async fn bounded_billing_reads_accept_exactly_the_cap_and_reject_one_more() {
    let declared = |len: usize| {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{}",
            "x".repeat(len)
        )
    };
    let chunked = |len: usize| {
        format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{len:x}\r\n{}\r\n0\r\n\r\n",
            "x".repeat(len)
        )
    };
    for build in [&declared as &dyn Fn(usize) -> String, &chunked] {
        let exact = read_raw_reply(build(64), 64).await;
        assert_eq!(exact.expect("body of exactly the cap").len(), 64);
        let over = read_raw_reply(build(65), 64).await;
        assert_eq!(over, Err(http_guard::BoundedReadError::TooLarge));
    }
}

#[tokio::test]
async fn billing_state_reply_well_under_the_size_limit_is_read() {
    let _guard = test_env_lock::lock_async().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/billing/state"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"org": {"name": "n".repeat(512 * 1024)}})),
        )
        .mount(&server)
        .await;
    let _env = set_portal_env(Some(&server.uri()));
    let client =
        NousBillingClient::from_state(&sample_state("tok".into(), server.uri())).expect("client");
    let state = client
        .get_state()
        .await
        .expect("512 KiB is under the 1 MiB limit");
    assert_eq!(state.org_name.map(|name| name.len()), Some(512 * 1024));
}
