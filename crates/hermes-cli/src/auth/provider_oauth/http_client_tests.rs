use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener as AsyncTcpListener, TcpStream as AsyncTcpStream};
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

#[path = "http_client_provider_tests.rs"]
mod providers;

const PROXY_ENV: &str = "HERMES_CLI_OAUTH_HTTP_PROXY_CHILD";
const ENV_A_AUTH: &str = "HERMES_ANTHROPIC_OAUTH_AUTHORIZE_URL";
const ENV_A_TOK: &str = "HERMES_ANTHROPIC_OAUTH_TOKEN_URL";
const ENV_G_TOK: &str = "HERMES_GEMINI_OAUTH_TOKEN_URL";

fn err_has<T>(res: Result<T, AgentError>, needle: &str) {
    let Err(err) = res else {
        panic!("expected OAuth error containing {needle:?}");
    };
    assert!(err.to_string().contains(needle), "want {needle:?}: {err}");
}

fn a_opts() -> AnthropicOAuthLoginOptions {
    AnthropicOAuthLoginOptions {
        open_browser: false,
        timeout_seconds: 5.0,
    }
}

fn c_opts() -> CodexDeviceCodeOptions {
    CodexDeviceCodeOptions {
        open_browser: false,
        timeout_seconds: 5.0,
    }
}

fn n_opts(url: &str) -> NousDeviceCodeOptions {
    NousDeviceCodeOptions {
        portal_base_url: Some(url.into()),
        open_browser: false,
        ..Default::default()
    }
}

fn c_app() -> CodexDeviceApproval {
    CodexDeviceApproval {
        authorization_code: "c".into(),
        code_verifier: "v".into(),
    }
}

async fn bind_loopback() -> AsyncTcpListener {
    AsyncTcpListener::bind("127.0.0.1:0").await.expect("bind")
}

async fn read_head(s: &mut AsyncTcpStream) -> String {
    let mut buf = [0u8; 1024];
    let n = s.read(&mut buf).await.expect("read head");
    let text = String::from_utf8_lossy(&buf[..n]);
    text.lines().next().unwrap_or_default().into()
}

async fn raw_once(reply: &'static [u8]) -> (String, tokio::task::JoinHandle<()>) {
    let l = bind_loopback().await;
    let addr = l.local_addr().expect("addr");
    let t = tokio::spawn(async move {
        let (mut s, _) = l.accept().await.expect("accept");
        let _ = read_head(&mut s).await;
        let _ = s.write_all(reply).await;
        let _ = s.shutdown().await;
    });
    (format!("http://{addr}"), t)
}

async fn post_mock(s: &MockServer, p: &str, code: u16, body: &str) {
    let r = ResponseTemplate::new(code).set_body_string(body);
    Mock::given(method("POST"))
        .and(path(p))
        .respond_with(r)
        .mount(s)
        .await;
}

async fn redirect_pair(hits: u64) -> (MockServer, MockServer) {
    let sink = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&sink)
        .await;
    let redir = MockServer::start().await;
    let loc = format!("{}/stolen", sink.uri());
    let r = ResponseTemplate::new(302)
        .insert_header("location", loc.as_str())
        .set_body_string(r#"{"error":"authorization_pending"}"#);
    Mock::given(any())
        .respond_with(r)
        .expect(hits)
        .mount(&redir)
        .await;
    (redir, sink)
}

async fn assert_providers_fail(base: &str, needle: &str) {
    let tok = format!("{base}/token");
    std::env::set_var(ENV_A_AUTH, "https://claude.ai/a");
    std::env::set_var(ENV_A_TOK, &tok);
    std::env::set_var(ENV_G_TOK, &tok);
    let r = login_anthropic_oauth_with_prompt(a_opts(), |_| Ok("c#s".into())).await;
    err_has(r, needle);
    err_has(login_nous_device_code(n_opts(base)).await, needle);
    let r = login_codex_device_code_for_urls(base, &tok, c_opts()).await;
    err_has(r, needle);
    let (_, c) = prepare_oauth_http_client(base, 5.0).expect("client");
    err_has(exchange_codex_oauth_token(&c, &tok, &c_app()).await, needle);
    assert!(fetch_gemini_user_email_from(&format!("{base}/u"), "t", 5.0)
        .await
        .is_none());
    let gs: GeminiOAuthFileState =
        serde_json::from_str(r#"{"refresh":"r","email":"e@a.test"}"#).expect("gs");
    let r = refresh_gemini_cli_state_with_userinfo(&gs, 5.0, "https://a.test/u").await;
    err_has(r, needle);
    let cfg = GeminiOAuthClientConfig {
        token_url: tok,
        client_id: "c".into(),
        client_secret: "s".into(),
    };
    let r = exchange_gemini_login_code(&cfg, "c", "v", "http://127.0.0.1/cb", 5.0).await;
    err_has(r, needle);
}

#[test]
fn oauth_url_validation_allows_safe_and_rejects_unsafe() {
    for raw in [
        "https://console.anthropic.com/v1/oauth/token",
        "  https://oauth2.googleapis.com/token  ",
        "http://127.0.0.1:8080/t",
        "http://[::1]:8080/t",
        "http://localhost:8080/t",
        "https://example.com/a@b/t",
        "https://example.com?email=a@b",
    ] {
        let u = validate_oauth_endpoint_url(raw).expect("ok");
        assert!(u.host_str().is_some());
    }
    let u1 = format!("https://{}:{}@example.com/t", "alice", "demo");
    let u2 = format!("https://:{}@example.com/t", "demo");
    let u3 = format!("https:///{}:{}@example.com/t", "alice", "demo");
    let u4 = format!("https:{}:{}@example.com/t?x=://", "alice", "demo");
    for raw in [
        "file:///etc/passwd",
        "http://example.com/t",
        "http://127.0.0.2:8080/t",
        "http://sub.localhost:8080/t",
        "not-a-url",
        "https:example.com/t",
        "https:example.com/t?next=https://other.test",
        "https:///@example.com/t",
        "https://example.com/t#f",
        "https://example.com/t\nX: 1",
        "https://example.com\\t",
        "https://@example.com/t",
        u1.as_str(),
        u2.as_str(),
        u3.as_str(),
        u4.as_str(),
    ] {
        let e = validate_oauth_endpoint_url(raw).expect_err("reject");
        assert!(matches!(e, AgentError::AuthFailed(_)), "{raw:?}: {e:?}");
    }
    err_has(
        validate_oauth_endpoint_url("https:example.com/t"),
        "missing '://' separator",
    );
}

#[test]
fn oauth_timeout_clamping_and_config_errors() {
    for (raw, c, tot) in [(f64::NAN, 10, 15), (0.2, 1, 1), (300.0, 10, 120)] {
        let want = (Duration::from_secs(c), Duration::from_secs(tot));
        assert_eq!(oauth_request_timeouts(raw), want);
    }
    let b = reqwest::Client::builder()
        .user_agent("\r\n")
        .build()
        .expect_err("ua");
    let io_err = oauth_client_build_error(b);
    assert!(matches!(io_err, AgentError::Io(_)));
    assert!(matches!(
        wrap_oauth_error("OAuth setup failed", io_err),
        AgentError::Io(detail) if detail.starts_with("OAuth setup failed: build OAuth HTTP client:")
    ));
    assert!(matches!(
        wrap_oauth_error("OAuth setup failed", AgentError::Config("bad setting".into())),
        AgentError::Config(detail) if detail == "bad setting"
    ));
    assert!(build_anthropic_authorize_url("not-a-url", "c", "ch", "v").is_err());
    assert!(parse_anthropic_auth_code(" ").is_err() && parse_anthropic_auth_code("#s").is_err());
    for bad in ["{", "[]", "{}"] {
        assert!(parse_anthropic_token_state(bad).is_err());
    }
    assert!(parse_codex_poll_approval(r#"{"authorization_code":"c"}"#).is_err());
}

#[test]
fn oauth_nous_default_options_and_poll_backoff() {
    let resolved = resolve_nous_device_options(NousDeviceCodeOptions::default());
    assert!(!resolved.portal_base_url.is_empty());
    assert_eq!(resolved.client_id, DEFAULT_NOUS_CLIENT_ID);

    let mut interval = 5;
    let status = reqwest::StatusCode::BAD_REQUEST;
    handle_nous_poll_error(
        status,
        r#"{"error":"authorization_pending"}"#,
        &mut interval,
    )
    .expect("authorization_pending keeps polling");
    assert_eq!(interval, 5);
    handle_nous_poll_error(status, r#"{"error":"slow_down"}"#, &mut interval)
        .expect("slow_down backs off");
    assert_eq!(interval, 6);
    interval = 30;
    handle_nous_poll_error(status, r#"{"error":"slow_down"}"#, &mut interval)
        .expect("slow_down caps at 30s");
    assert_eq!(interval, 30);
}

#[tokio::test]
async fn oauth_response_reader_enforces_redirect_size_and_utf8() {
    let cases: [(&'static [u8], usize, &str); 5] = [
        (
            b"HTTP/1.1 302 Found\r\nLocation: /\r\nContent-Length: 0\r\n\r\n",
            64,
            "rejected HTTP redirect",
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\n0123456789abcdef",
            8,
            "exceeds 8",
        ),
        (
            b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n0123456789abcdef",
            8,
            "exceeds 8",
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n\xff\xfe",
            64,
            "not valid UTF-8",
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 32\r\n\r\nhi",
            64,
            "response read failed",
        ),
    ];
    for (reply, lim, want) in cases {
        let (origin, task) = raw_once(reply).await;
        let query_url = format!("{origin}/token?secret=topsecret");
        let (url, c) = prepare_oauth_http_client(&query_url, 5.0).expect("client");
        let resp = c.get(url).send().await.expect("send");
        let err = read_oauth_response_text_bounded(resp, "p", lim)
            .await
            .expect_err("must reject");
        assert!(err.to_string().contains(want), "{err}");
        assert!(!err.to_string().contains("topsecret"), "URL leaked: {err}");
        task.await.expect("raw server");
    }
}

#[tokio::test]
async fn oauth_response_reader_accepts_exact_limit_and_omits_empty_gemini_secret() {
    for reply in [
        b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\n01234567".as_slice(),
        b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n01234567".as_slice(),
    ] {
        let (origin, task) = raw_once(reply).await;
        let (url, c) = prepare_oauth_http_client(&origin, 5.0).expect("client");
        let resp = c.get(url).send().await.expect("send");
        let text = read_oauth_response_text_bounded(resp, "p", 8)
            .await
            .expect("exact limit ok");
        assert_eq!(text, "01234567");
        task.await.expect("raw server");
    }
    let server = MockServer::start().await;
    post_mock(
        &server,
        "/token",
        200,
        r#"{"access_token":"at","refresh_token":"rt","expires_in":3600}"#,
    )
    .await;
    let cfg = GeminiOAuthClientConfig {
        token_url: format!("{}/token", server.uri()),
        client_id: "cid".into(),
        client_secret: String::new(),
    };
    let tok = exchange_gemini_login_code(&cfg, "c", "v", "http://127.0.0.1/cb", 5.0)
        .await
        .expect("exchange ok");
    assert_eq!(tok.access_token, "at");
    let reqs = server.received_requests().await.expect("reqs");
    let body = String::from_utf8_lossy(&reqs[0].body);
    assert!(
        !body.contains("client_secret="),
        "empty secret sent: {body}"
    );
}

async fn run_proxy_child_probe() {
    let l = bind_loopback().await;
    let port = l.local_addr().expect("addr").port();
    let t = tokio::spawn(async move {
        let r = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        for _ in 0..2 {
            let (mut s, _) = l.accept().await.expect("accept");
            let _ = read_head(&mut s).await;
            s.write_all(r).await.expect("write");
        }
    });
    for raw in [
        format!("http://127.0.0.1:{port}/ok"),
        format!("http://localhost:{port}/ok"),
    ] {
        let (u, c) = prepare_oauth_http_client(&raw, 5.0).expect("client");
        let resp = c.get(u).send().await.expect("loopback bypasses proxy");
        let text = read_oauth_response_text(resp, "probe").await.expect("ok");
        assert_eq!(text, "ok");
    }
    t.await.expect("target");
    let r = login_openai_codex_device_code(c_opts()).await;
    err_has(r, "failed to request codex device code");
}

fn proxy_child_cmd(addr: std::net::SocketAddr, test: &str) -> tokio::process::Command {
    let p = format!("http://{addr}");
    let mut cmd = tokio::process::Command::new(std::env::current_exe().expect("exe"));
    cmd.env_clear()
        .env(PROXY_ENV, addr.to_string())
        .args(["--exact", test, "--color", "never"])
        .kill_on_drop(true);
    for k in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        cmd.env(k, &p);
    }
    for k in ["NO_PROXY", "no_proxy"] {
        cmd.env(k, "");
    }
    for k in [
        "SystemRoot",
        "SystemDrive",
        "ProgramData",
        "ALLUSERSPROFILE",
        "LLVM_PROFILE_FILE",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
    ] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    cmd
}

#[tokio::test]
async fn oauth_loopback_bypasses_http_proxy_and_https_uses_proxy() {
    if std::env::var_os(PROXY_ENV).is_some() {
        run_proxy_child_probe().await;
        return;
    }
    let proxy = bind_loopback().await;
    let addr = proxy.local_addr().expect("proxy addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hc = Arc::clone(&hits);
    let task = tokio::spawn(async move {
        let (mut s, _) = proxy.accept().await.expect("accept");
        hc.fetch_add(1, Ordering::SeqCst);
        let line = read_head(&mut s).await;
        let r = b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        s.write_all(r).await.expect("write");
        line
    });
    let (_, m) = module_path!().split_once("::").expect("module");
    let test = format!("{m}::oauth_loopback_bypasses_http_proxy_and_https_uses_proxy");
    let out = tokio::time::timeout(
        Duration::from_secs(15),
        proxy_child_cmd(addr, &test).output(),
    )
    .await
    .expect("proxy probe timeout")
    .expect("run probe");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed; 0 failed"),
        "{stdout}"
    );
    let line = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("t")
        .expect("j");
    assert_eq!(line, "CONNECT auth.openai.com:443 HTTP/1.1");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}
