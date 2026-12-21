use super::*;
use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PROXY_CHILD_ENV: &str = "HERMES_LUMIO_PROXY_CHILD";

const REJECTED_BASE_URLS: &[&str] = &[
    "",
    "not a URL",
    "lumio.run",
    "mailto:user.example",
    "ftp://lumio.run",
    "http://lumio.run",
    "https:///missing-host",
    "https://lumio.run?x=1",
    "https://lumio.run#frag",
    "https://lumio.run\\path",
    "https://lumio.run\n",
    "https://lumio%2erun",
    "https://?query=1",
    "https://[:::1]",
    "http://[::1",
    "http://[::1]extra",
    "http://127.0.0.1:",
    "http://127.0.0.1:0",
    "http://127.0.0.1:080",
    "http://127.0.0.1:abc",
    "http://127.0.0.1:99999",
    "http://127.0.0.2:8080",
    "http://127.1:8080",
    "http://[0:0:0:0:0:0:0:1]:8080",
    "https://[0:0:0:0:0:0:0:1]:8443",
    "http://[::ffff:127.0.0.1]:8080",
    "http://localhost.:8080",
    "http://sub.localhost:8080",
    "https://localhost.:8443",
    "https://sub.localhost:8443",
];

struct FailingReader {
    message: String,
}

impl Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other(self.message.clone()))
    }
}

fn spawn_raw_http_server(response: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind raw mock listener");
    let port = listener.local_addr().expect("raw listener addr").port();
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req = [0u8; 2048];
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.read(&mut req);
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        }
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

async fn mount_once(
    server: &MockServer,
    verb: &str,
    route: &str,
    response: ResponseTemplate,
    expected: u64,
) {
    let base = Mock::given(method(verb))
        .and(path(route))
        .respond_with(response);
    let mock = if expected == 0 {
        base.expect(0)
    } else {
        base.up_to_n_times(expected).expect(expected)
    };
    mock.mount(server).await;
}

#[test]
fn validate_base_url_accepts_https_and_canonical_loopback() {
    let https = http_guard::validate_base_url("https://lumio.run/", "Lumio").expect("https");
    assert_eq!(https.as_str(), "https://lumio.run");
    assert!(!https.is_loopback());
    assert_eq!(https.port(), 443);
    assert_eq!(
        https.endpoint("/api/oauth2/token"),
        "https://lumio.run/api/oauth2/token"
    );
    assert!(http_guard::build_blocking_client(&https, Duration::from_secs(5)).is_ok());

    for (raw, expected, port) in [
        ("http://127.0.0.1:8080/", "http://127.0.0.1:8080", 8080),
        ("http://[::1]:9090", "http://[::1]:9090", 9090),
        ("http://[::1]", "http://[::1]", 80),
        ("http://LOCALHOST:7000/", "http://localhost:7000", 7000),
        (
            "https://api.lumio.run:8443/v1/",
            "https://api.lumio.run:8443/v1",
            8443,
        ),
    ] {
        let valid = http_guard::validate_base_url(raw, "Lumio").expect(raw);
        assert_eq!((valid.as_str(), valid.port()), (expected, port));
    }
}

#[test]
fn validate_base_url_rejects_unsafe_inputs() {
    let (user, pass) = ("fixture-user", "fixture-pass");
    let with_creds = format!("https://{user}:{pass}@lumio.run");
    let empty_creds = format!("https://@{user}.example");
    for raw in REJECTED_BASE_URLS
        .iter()
        .copied()
        .chain([with_creds.as_str(), empty_creds.as_str()])
    {
        assert!(
            http_guard::validate_base_url(raw, "Lumio").is_err(),
            "accepted {raw:?}"
        );
    }
}

#[test]
fn redaction_client_init_and_bounded_reader_errors() {
    let scrubbed = http_guard::redact_secrets(
        "Authorization: Bearer tok-one, bearer tok-two; raw=secret-xyz; tail Bearer ",
        &["", "secret-xyz"],
    );
    assert_eq!(
        scrubbed,
        "Authorization: Bearer [REDACTED], bearer [REDACTED]; raw=[REDACTED]; tail Bearer "
    );
    let init_err = http_guard::finalize_blocking_client(
        reqwest::blocking::Client::builder().user_agent("\r\n"),
    )
    .expect_err("invalid user-agent must fail client build");
    assert_eq!(init_err, "Failed to initialize HTTP client");

    let cl_err = http_guard::read_bounded_reader(Cursor::new(b"ok"), Some(65), 64, &[])
        .expect_err("oversized Content-Length must fail fast");
    assert!(cl_err.contains("exceeded size limit"));

    let reader_err = http_guard::read_bounded_reader(
        FailingReader {
            message: "socket broke for tok-secret".to_string(),
        },
        None,
        64,
        &["tok-secret"],
    )
    .expect_err("failing reader must return redacted error");
    assert!(!reader_err.contains("tok-secret") && reader_err.contains("[REDACTED]"));
}

#[test]
fn redact_reqwest_error_handles_timeout_and_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stall server");
    let stall_addr = listener.local_addr().expect("stall addr");
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let stall_thread = std::thread::spawn(move || {
        if let Ok((_stream, _)) = listener.accept() {
            let _ = done_rx.recv_timeout(Duration::from_secs(2));
        }
    });
    let stall_url =
        http_guard::validate_base_url(&format!("http://{stall_addr}"), "Lumio").expect("url");
    let fast_client =
        http_guard::build_blocking_client(&stall_url, Duration::from_millis(60)).expect("client");
    let timeout_err = fast_client
        .get(stall_url.endpoint("/slow"))
        .send()
        .expect_err("slow server must time out");
    drop(done_tx);
    let _ = stall_thread.join();
    assert_eq!(
        http_guard::redact_reqwest_error(timeout_err, &["tok-val"]),
        "request timed out"
    );

    let closed_listener = TcpListener::bind("127.0.0.1:0").expect("bind temp port");
    let closed_addr = closed_listener.local_addr().expect("closed addr");
    drop(closed_listener);
    let closed_base = format!("http://{closed_addr}");
    assert_eq!(
        exchange_code_blocking(&closed_base, "c", "http://localhost/callback")
            .expect_err("closed port token exchange must fail"),
        "Could not reach the token endpoint"
    );
    let refused =
        fetch_userinfo_blocking(&closed_base, "tok-secret").expect_err("closed port must fail");
    assert!(!refused.contains("tok-secret") && !refused.contains(&closed_addr.to_string()));
}

#[tokio::test]
async fn token_exchange_and_userinfo_reject_redirects_without_following() {
    let target = MockServer::start().await;
    let stolen = ResponseTemplate::new(200).set_body_json(serde_json::json!({"access_token": "s"}));
    mount_once(&target, "POST", "/steal-token", stolen.clone(), 0).await;
    mount_once(&target, "GET", "/steal-userinfo", stolen, 0).await;

    let origin = MockServer::start().await;
    let tok_redir = ResponseTemplate::new(307)
        .insert_header("Location", format!("{}/steal-token", target.uri()));
    let info_redir = ResponseTemplate::new(302)
        .insert_header("Location", format!("{}/steal-userinfo", target.uri()));
    mount_once(&origin, "POST", "/api/oauth2/token", tok_redir, 1).await;
    Mock::given(method("GET"))
        .and(path("/api/oauth2/userinfo"))
        .and(header("authorization", "Bearer secret-tok"))
        .respond_with(info_redir)
        .expect(1)
        .mount(&origin)
        .await;

    let base = origin.uri();
    let (tok_err, info_err) = tokio::task::spawn_blocking(move || {
        let tok = exchange_code_blocking(&base, "auth-code", "http://localhost/callback")
            .expect_err("token redirect must fail closed");
        let info = fetch_userinfo_blocking(&base, "secret-tok")
            .expect_err("userinfo redirect must fail closed");
        (tok, info)
    })
    .await
    .expect("blocking join");
    assert_eq!(tok_err, "Redirect rejected (HTTP 307)");
    assert_eq!(info_err, "Redirect rejected (HTTP 302)");
}

#[tokio::test]
async fn token_exchange_error_and_success_paths() {
    let server = MockServer::start().await;
    let tok_route = "/api/oauth2/token";
    let cases = [
        ResponseTemplate::new(400),
        ResponseTemplate::new(200).set_body_string("bad"),
        ResponseTemplate::new(200).set_body_json(serde_json::json!({})),
        ResponseTemplate::new(200).set_body_json(serde_json::json!({"access_token": "tok-ok"})),
    ];
    for response in cases {
        mount_once(&server, "POST", tok_route, response, 1).await;
    }
    let ok_info =
        ResponseTemplate::new(200).set_body_json(serde_json::json!({"email": "a@b.test"}));
    mount_once(&server, "GET", "/api/oauth2/userinfo", ok_info, 1).await;

    let base = server.uri();
    tokio::task::spawn_blocking(move || {
        let cb = "http://localhost/callback";
        for expected in [
            "HTTP 400 Bad Request",
            "Invalid token endpoint response",
            "No access_token in response",
        ] {
            assert_eq!(
                exchange_code_blocking(&base, "c", cb).expect_err(expected),
                expected
            );
        }
        let (tok, user) = exchange_code_blocking(&base, "c", cb).expect("ok exchange");
        assert_eq!((tok.as_str(), user.as_str()), ("tok-ok", "a@b.test"));
    })
    .await
    .expect("blocking join");
}

#[tokio::test]
async fn userinfo_error_paths_fail_closed() {
    let server = MockServer::start().await;
    mount_once(
        &server,
        "GET",
        "/api/oauth2/userinfo",
        ResponseTemplate::new(401),
        1,
    )
    .await;
    let bad = ResponseTemplate::new(200).set_body_string("{bad");
    mount_once(&server, "GET", "/api/oauth2/userinfo", bad, 1).await;

    let base = server.uri();
    tokio::task::spawn_blocking(move || {
        assert_eq!(
            fetch_userinfo_blocking(&base, "tok").expect_err("401"),
            "HTTP 401 Unauthorized"
        );
        assert_eq!(
            fetch_userinfo_blocking(&base, "tok").expect_err("bad"),
            "Invalid userinfo endpoint response"
        );
    })
    .await
    .expect("blocking join");
}

#[test]
fn oversized_token_and_userinfo_responses_fail_closed() {
    let oversize_cl =
        b"HTTP/1.1 200 OK\r\nContent-Length: 300000\r\nConnection: close\r\n\r\n".to_vec();
    let (cl_base, cl_handle) = spawn_raw_http_server(oversize_cl);
    let cl_err = exchange_code_blocking(&cl_base, "c", "http://localhost/callback")
        .expect_err("oversized Content-Length must fail");
    assert!(cl_err.contains("exceeded size limit"));
    let _ = cl_handle.join();

    let payload = "a".repeat(http_guard::LUMIO_MAX_RESPONSE_BYTES + 16);
    let chunked = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{payload}\r\n0\r\n\r\n",
        payload.len()
    )
    .into_bytes();
    let (chunk_base, chunk_handle) = spawn_raw_http_server(chunked);
    let chunk_err =
        fetch_userinfo_blocking(&chunk_base, "tok").expect_err("oversized chunked body must fail");
    assert!(chunk_err.contains("exceeded size limit"));
    let _ = chunk_handle.join();
}

#[test]
fn a_userinfo_reply_well_under_the_size_limit_is_read() {
    let name = "a".repeat(2048);
    let body = format!("{{\"username\":\"{name}\"}}");
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes();
    let (base, handle) = spawn_raw_http_server(reply);
    let user = fetch_userinfo_blocking(&base, "tok").expect("2 KiB is under the size limit");
    assert_eq!(user, name);
    let _ = handle.join();
}

fn run_loopback_proxy_child() {
    let body = b"{\"username\":\"local-ok\"}";
    let mut full = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    full.extend_from_slice(body);
    let (base_ip, handle_ip) = spawn_raw_http_server(full.clone());
    assert_eq!(
        fetch_userinfo_blocking(&base_ip, "tok").expect("127.0.0.1"),
        "local-ok"
    );
    let _ = handle_ip.join();

    let (raw_lh, handle_lh) = spawn_raw_http_server(full);
    let port = raw_lh.rsplit_once(':').expect("port").1;
    assert_eq!(
        fetch_userinfo_blocking(&format!("http://localhost:{port}"), "tok").expect("localhost"),
        "local-ok"
    );
    let _ = handle_lh.join();
}

fn spawn_proxy_child(proxy_addr: SocketAddr, test_name: &str) -> std::process::Output {
    let proxy = format!("http://{proxy_addr}");
    let exe = std::env::current_exe().expect("test binary"); // nosemgrep: rust.lang.security.current-exe.current-exe
    let mut cmd = std::process::Command::new(exe);
    cmd.env_clear()
        .envs([
            (PROXY_CHILD_ENV, "1"),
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
    for key in [
        "SystemRoot",
        "WINDIR",
        "PATH",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "DYLD_FALLBACK_LIBRARY_PATH",
        "LLVM_PROFILE_FILE",
    ] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd.output().expect("spawn proxy bypass child")
}

#[test]
fn isolated_child_proves_loopback_bypasses_proxy_and_pins_localhost() {
    if std::env::var_os(PROXY_CHILD_ENV).is_some() {
        run_loopback_proxy_child();
        return;
    }
    let proxy = TcpListener::bind("127.0.0.1:0").expect("bind trap proxy");
    let proxy_addr = proxy.local_addr().expect("trap proxy addr");
    proxy.set_nonblocking(true).expect("nonblocking proxy");
    let hits = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let (hits_bg, done_bg) = (Arc::clone(&hits), Arc::clone(&done));
    let proxy_thread = std::thread::spawn(move || {
        while !done_bg.load(Ordering::SeqCst) {
            if proxy.accept().is_ok() {
                hits_bg.fetch_add(1, Ordering::SeqCst);
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    });
    let (_, module) = module_path!().split_once("::").expect("module path");
    let name =
        format!("{module}::isolated_child_proves_loopback_bypasses_proxy_and_pins_localhost");
    let out = spawn_proxy_child(proxy_addr, &name);
    done.store(true, Ordering::SeqCst);
    let _ = proxy_thread.join();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{stderr}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "loopback traffic must never hit proxy"
    );
}

#[test]
fn bounded_reader_accepts_exactly_the_cap_and_rejects_one_more() {
    let exact = vec![b'x'; 64];
    let declared = http_guard::read_bounded_reader(Cursor::new(exact.clone()), Some(64), 64, &[])
        .expect("declared body of exactly the cap");
    assert_eq!(declared, exact);
    let undeclared = http_guard::read_bounded_reader(Cursor::new(exact.clone()), None, 64, &[])
        .expect("undeclared body of exactly the cap");
    assert_eq!(undeclared, exact);

    let over = http_guard::read_bounded_reader(Cursor::new(vec![b'x'; 65]), None, 64, &[])
        .expect_err("undeclared body one byte over the cap");
    assert!(over.contains("exceeded size limit"));
}

#[test]
fn empty_localhost_labels_are_not_loopback_hosts() {
    for raw in ["http://.localhost", "http://a..localhost"] {
        let err = http_guard::validate_base_url(raw, "Lumio").expect_err(raw);
        assert!(err.contains("HTTP is only allowed"), "{raw}: {err}");
    }
    for raw in ["https://.localhost", "https://a..localhost"] {
        let valid = http_guard::validate_base_url(raw, "Lumio").expect(raw);
        assert!(!valid.is_loopback(), "{raw}");
    }
}
