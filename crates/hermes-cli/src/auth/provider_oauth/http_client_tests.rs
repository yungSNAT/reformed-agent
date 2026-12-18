use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener as AsyncTcpListener, TcpStream as AsyncTcpStream};
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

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
    ] {
        let u = validate_oauth_endpoint_url(raw).expect("ok");
        assert!(u.host_str().is_some());
    }
    let u1 = format!("https://{}:{}@example.com/t", "alice", "demo");
    let u2 = format!("https://:{}@example.com/t", "demo");
    for raw in [
        "file:///etc/passwd",
        "http://example.com/t",
        "http://127.0.0.2:8080/t",
        "http://sub.localhost:8080/t",
        "not-a-url",
        "https:example.com/t",
        "https://example.com/t#f",
        "https://example.com/t\nX: 1",
        "https://example.com\\t",
        "https://@example.com/t",
        u1.as_str(),
        u2.as_str(),
    ] {
        let e = validate_oauth_endpoint_url(raw).expect_err("reject");
        assert!(matches!(e, AgentError::AuthFailed(_)), "{raw:?}: {e:?}");
    }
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
    err_has(
        Err::<(), _>(wrap_oauth_error("OAuth setup failed", io_err)),
        "OAuth setup failed: I/O error: build OAuth HTTP client:",
    );
    let g = build_gemini_authorize_url("not-a-url", "c", "http://127.0.0.1/cb", "s", "ch");
    assert!(matches!(g, Err(AgentError::Config(_))));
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
        let (url, c) = prepare_oauth_http_client(&origin, 5.0).expect("client");
        let resp = c.get(url).send().await.expect("send");
        err_has(read_oauth_response_text_bounded(resp, "p", lim).await, want);
        task.await.expect("raw server");
    }
}

#[tokio::test]
async fn oauth_providers_block_redirects_remote_http_and_oversized_bodies() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[ENV_A_AUTH, ENV_A_TOK, ENV_G_TOK]);
    std::env::set_var(ENV_A_AUTH, "https://claude.ai/a");
    std::env::set_var(ENV_A_TOK, "http://remote.example/t");
    err_has(login_anthropic_oauth(a_opts()).await, "loopback http");
    let nr = login_nous_device_code(n_opts("http://remote.example")).await;
    err_has(nr, "loopback http");
    let cr =
        login_codex_device_code_for_urls("http://remote.example", CODEX_OAUTH_TOKEN_URL, c_opts())
            .await;
    err_has(cr, "loopback http");
    assert!(
        fetch_gemini_user_email_from("http://remote.example/u", "t", 5.0)
            .await
            .is_none()
    );

    let (redir, sink) = redirect_pair(7).await;
    assert_providers_fail(&redir.uri(), "rejected HTTP redirect").await;
    redir.verify().await;
    sink.verify().await;

    let big = MockServer::start().await;
    let huge = "x".repeat(OAUTH_MAX_RESPONSE_BYTES + 1);
    let tpl = ResponseTemplate::new(200).set_body_string(huge);
    Mock::given(any()).respond_with(tpl).mount(&big).await;
    assert_providers_fail(&big.uri(), "exceeds").await;
}

#[tokio::test]
async fn oauth_invalid_endpoint_urls_preserve_provider_error_prefixes() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[ENV_A_AUTH, ENV_A_TOK, ENV_G_TOK]);
    let bad_exchange = "http://127.0.0.1:invalid/exchange";
    std::env::set_var(ENV_A_AUTH, "https://claude.ai/a");
    std::env::set_var(ENV_A_TOK, bad_exchange);
    err_has(
        login_anthropic_oauth(a_opts()).await,
        "Anthropic OAuth token exchange failed: invalid OAuth endpoint URL",
    );
    err_has(
        login_nous_device_code(n_opts("http://127.0.0.1:invalid")).await,
        "Nous device code request failed: invalid OAuth endpoint URL",
    );
    err_has(
        login_codex_device_code_for_urls(
            "http://127.0.0.1:invalid",
            CODEX_OAUTH_TOKEN_URL,
            c_opts(),
        )
        .await,
        "failed to request codex device code: invalid OAuth endpoint URL",
    );
    err_has(
        login_codex_device_code_for_urls(DEFAULT_CODEX_ISSUER, bad_exchange, c_opts()).await,
        "codex token exchange failed: invalid OAuth endpoint URL",
    );
    let cfg = GeminiOAuthClientConfig {
        token_url: bad_exchange.into(),
        client_id: "c".into(),
        client_secret: "s".into(),
    };
    err_has(
        exchange_gemini_login_code(&cfg, "c", "v", "http://127.0.0.1/cb", 5.0).await,
        "Google OAuth token exchange failed: invalid OAuth endpoint URL",
    );
}

#[tokio::test]
async fn oauth_anthropic_exchange_and_nous_poll_redirect() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[ENV_A_AUTH, ENV_A_TOK]);
    let mock = MockServer::start().await;
    let ok = r#"{"access_token":"tok","refresh_token":"r","expires_in":60}"#;
    post_mock(&mock, "/ok", 200, ok).await;
    post_mock(&mock, "/err", 400, r#"{"error":"invalid_grant"}"#).await;
    std::env::set_var(ENV_A_AUTH, "https://claude.ai/a");
    std::env::set_var(ENV_A_TOK, format!("{}/ok", mock.uri()));
    let st = login_anthropic_oauth_with_prompt(a_opts(), |_| Ok("c#s".into()))
        .await
        .expect("ok");
    assert_eq!(st.access_token, "tok");
    let (eu, c) = prepare_oauth_http_client(&format!("{}/err", mock.uri()), 5.0).expect("c");
    let r = exchange_anthropic_oauth_token(&c, eu, &serde_json::json!({})).await;
    err_has(r, "invalid_grant");

    let (pr, ps) = redirect_pair(1).await;
    let dev =
        r#"{"device_code":"d","user_code":"u","verification_uri":"https://a.test","interval":1}"#;
    let tpl = ResponseTemplate::new(200).set_body_string(dev);
    Mock::given(method("POST"))
        .and(path("/api/oauth/device/code"))
        .respond_with(tpl)
        .with_priority(1)
        .mount(&pr)
        .await;
    let r = login_nous_device_code(n_opts(&pr.uri())).await;
    err_has(r, "rejected HTTP redirect");
    pr.verify().await;
    ps.verify().await;
}

#[tokio::test]
async fn oauth_transport_timeout_and_malformed_payload_errors() {
    let l = bind_loopback().await;
    let closed = format!("http://{}", l.local_addr().expect("addr"));
    drop(l);
    let tok = format!("{closed}/t");
    let (cu, c) = prepare_oauth_http_client(&tok, 5.0).expect("c");
    let ng = NousDeviceGrant {
        device_code: "d".into(),
        user_code: "u".into(),
        verification_uri: "https://a.test".into(),
        expires_in: 60,
        poll_interval: 1,
    };
    let cg = CodexDeviceGrant {
        user_code: "U".into(),
        device_auth_id: "D".into(),
        poll_interval: 1,
    };
    let r = exchange_anthropic_oauth_token(&c, cu.clone(), &serde_json::json!({})).await;
    assert!(r.is_err());
    assert!(request_nous_device_grant(&c, cu.clone(), "c", "s")
        .await
        .is_err());
    assert!(poll_nous_device_token(&c, &cu, "c", &ng).await.is_err());
    assert!(request_codex_device_usercode(&c, &closed).await.is_err());
    let r = poll_codex_device_authorization(&c, &closed, &cg, Instant::now()).await;
    err_has(r, "timed out");
    let dl = Instant::now() + Duration::from_secs(5);
    let r = poll_codex_device_authorization(&c, &closed, &cg, dl).await;
    err_has(r, "poll failed");
    assert!(exchange_codex_oauth_token(&c, &tok, &c_app())
        .await
        .is_err());
}

#[tokio::test]
async fn oauth_nous_and_codex_reject_malformed_json() {
    let mock = MockServer::start().await;
    let (_, c) = prepare_oauth_http_client(&mock.uri(), 5.0).expect("c");
    for (p, body, want) in [
        ("/nd-b", "{", "invalid device code"),
        ("/nd-d", r#"{"user_code":"u"}"#, "missing device_code"),
        ("/nd-u", r#"{"device_code":"d"}"#, "missing user_code"),
    ] {
        post_mock(&mock, p, 200, body).await;
        let u = validate_oauth_endpoint_url(&format!("{}{p}", mock.uri())).expect("u");
        err_has(request_nous_device_grant(&c, u, "cid", "s").await, want);
    }
    for (p, body, want) in [
        ("/ct-b", "{", "invalid codex"),
        ("/ct-a", r#"{"refresh_token":"r"}"#, "missing access_token"),
    ] {
        post_mock(&mock, p, 200, body).await;
        let tok = format!("{}{p}", mock.uri());
        err_has(exchange_codex_oauth_token(&c, &tok, &c_app()).await, want);
    }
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
    let out = proxy_child_cmd(addr, &test)
        .output()
        .await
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
