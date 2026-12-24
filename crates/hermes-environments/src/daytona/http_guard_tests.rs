use std::net::SocketAddr;
use std::time::Duration;

use reqwest::{Client, Url};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::http_guard::{
    append_path_segments, build_bearer_header, build_client_from_builder, build_daytona_client,
    checked_response, classify_request_error, execute_response_limit, read_bounded_bytes,
    resolve_toolbox_target, validate_parsed_components, validate_sandbox_toolbox,
    DAYTONA_CONNECT_TIMEOUT, MAX_DAYTONA_DOWNLOAD_BYTES,
};
use super::{DaytonaBackend, DOWNLOAD_LIMIT_HINT};
use hermes_core::{AgentError, TerminalBackend};

const PROXY_CHILD_ENV: &str = "HERMES_DAYTONA_PROXY_CHILD_ADDR";

const REJECTED_TOOLBOX_URLS: &str = concat!(
    "proxy.app.daytona.io/toolbox|https:///proxy.app.daytona.io|ftp://127.0.0.1:8080/toolbox|",
    "http://proxy.app.daytona.io/toolbox|http://169.254.169.254/toolbox|http://0.0.0.0:8080/toolbox|",
    "http://127.1:8080/toolbox|http://0177.0.0.1:8080/toolbox|http://2130706433:8080/toolbox|",
    "http://127.0.0.01:8080/toolbox|http://[::ffff:127.0.0.1]:8080/toolbox|",
    "http://[0:0:0:0:0:0:0:1]:8080/toolbox|http://localhost.:8080/toolbox|",
    "http://sub.localhost:8080/toolbox|https://127.1:8443/toolbox|",
    "https://proxy.app.daytona.io/tool box|https://proxy.app.daytona.io\\toolbox|",
    "https://proxy.app.daytona.io:0/toolbox|https://proxy.app.daytona.io:0443/toolbox|",
    "https://proxy.app.daytona.io:99999/toolbox|https://:443/toolbox|https://[]/toolbox|",
    "https://[::1/toolbox|https://[not-an-ip]/toolbox|http://[::1]:0/toolbox|",
    "https://[::1]junk/toolbox|https://bad[host]/toolbox|https://proxy%20host/toolbox|",
    "https://proxy.app.daytona.io/toolbox//nested|https://proxy.app.daytona.io/toolbox/../admin|",
    "https://proxy.app.daytona.io/toolbox/%2e%2e/admin|https://proxy.app.daytona.io/toolbox?q=1|",
    "https://proxy.app.daytona.io/toolbox#frag|https://sub.localhost/toolbox|",
    "https://localhost./toolbox|https://[::ffff:127.0.0.1]/toolbox",
);

fn compose_userinfo_url(scheme: &str, creds: &str, authority_and_path: &str) -> String {
    format!("{scheme}://{creds}@{authority_and_path}")
}

async fn read_http_head(socket: &mut TcpStream) -> String {
    let mut raw = Vec::new();
    let mut buf = [0u8; 512];
    while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
        let count = socket.read(&mut buf).await.expect("read stub request");
        if count == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..count]);
    }
    String::from_utf8_lossy(&raw).into_owned()
}

async fn serve_single_reply(listener: &TcpListener, reply: Vec<u8>) -> String {
    timeout(Duration::from_secs(5), async {
        let (mut socket, _) = listener.accept().await.expect("accept stub connection");
        let head = read_http_head(&mut socket).await;
        let _ = socket.write_all(&reply).await;
        let _ = socket.shutdown().await;
        head
    })
    .await
    .expect("stub response deadline")
}

async fn spawn_replies(
    replies: Vec<Vec<u8>>,
    stall_last: bool,
) -> (SocketAddr, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
    let addr = listener.local_addr().expect("stub addr");
    let task = tokio::spawn(async move {
        let mut heads = Vec::new();
        for reply in replies {
            heads.push(serve_single_reply(&listener, reply).await);
        }
        if stall_last {
            let _ = timeout(Duration::from_secs(5), async {
                let (mut socket, _) = listener.accept().await.expect("accept stalled");
                let _ = read_http_head(&mut socket).await;
                let partial =
                    b"HTTP/1.1 200 OK\r\nContent-Length: 64\r\nConnection: close\r\n\r\npart";
                let _ = socket.write_all(partial).await;
                let _ = socket.flush().await;
                let mut drain = [0u8; 8];
                let _ = timeout(Duration::from_secs(2), socket.read(&mut drain)).await;
            })
            .await;
        }
        heads
    });
    (addr, task)
}

fn chunked_reply(status: &str, chunks: &[&[u8]]) -> Vec<u8> {
    let mut out =
        format!("HTTP/1.1 {status}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
            .into_bytes();
    for chunk in chunks {
        out.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"0\r\n\r\n");
    out
}

fn fixed_reply(status: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn oversized_header_reply(status: &str, declared_len: usize) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n")
        .into_bytes()
}

fn loopback_backend(addr: SocketAddr, max_output_size: usize) -> DaytonaBackend {
    backend_for_base(format!("http://{addr}/toolbox/"), max_output_size)
}

fn backend_for_base(base: String, max_output_size: usize) -> DaytonaBackend {
    DaytonaBackend::new(
        Some(base),
        Some("daytona-fixture-token".into()),
        Some("sb_fixture-1".into()),
        15,
        max_output_size,
    )
}

fn test_client(timeout_ms: u64) -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .expect("build test client")
}

async fn fetch_get(client: &Client, url: String) -> reqwest::Response {
    client.get(url).send().await.expect("stub GET response")
}

#[test]
fn validates_https_and_canonical_loopback_toolbox_urls() {
    let valid_cases = [
        ("https://proxy.app.daytona.io/toolbox", false),
        ("HTTPS://daytona.example.test:8443/v1/toolbox/", false),
        ("http://127.0.0.1:8080/toolbox/", true),
        ("http://127.0.0.2:8080", true),
        ("http://localhost:8080/toolbox", true),
        ("http://LOCALHOST:9000/toolbox/", true),
        ("http://[::1]:8080/toolbox", true),
        ("http://[::1]/toolbox", true),
        ("https://[::1]/toolbox", true),
        ("https://[2001:db8::1]/toolbox", false),
        ("https://localhost:8443/toolbox", true),
        ("https://127.0.0.1:8443/toolbox", true),
        ("https://proxy.app.daytona.io/toolbox\r\n", false),
    ];
    for (raw, expected_loopback) in valid_cases {
        let validated = validate_sandbox_toolbox(raw, Some("sb-1_ok")).expect("valid toolbox URL");
        assert_eq!(validated.is_loopback, expected_loopback, "{raw}");
        assert!(validated.base_url.path().ends_with("/sb-1_ok"), "{raw}");
    }
    assert_eq!(DAYTONA_CONNECT_TIMEOUT, Duration::from_secs(15));
}

fn assert_config_err<T>(res: Result<T, AgentError>, label: &str) {
    assert!(matches!(res, Err(AgentError::Config(_))), "{label}");
}

#[test]
fn rejects_non_canonical_loopback_and_malformed_urls() {
    let extra = ["", "   ", "https://proxy.app.daytona.io/tool\u{7}box"];
    for candidate in extra.into_iter().chain(REJECTED_TOOLBOX_URLS.split('|')) {
        assert_config_err(validate_sandbox_toolbox(candidate, Some("sb1")), candidate);
    }
    for (scheme, creds, rest) in [
        ("https", "alice:secret", "proxy.app.daytona.io/toolbox"),
        ("https", "alice", "proxy.app.daytona.io/toolbox"),
        ("http", "", "127.0.0.1:8080/toolbox"),
    ] {
        let userinfo = compose_userinfo_url(scheme, creds, rest);
        assert_config_err(validate_sandbox_toolbox(&userinfo, Some("sb1")), &userinfo);
    }
}

#[test]
fn validates_sandbox_ids_control_plane_and_defense_in_depth_helpers() {
    for bad_id in [None, Some(""), Some("  "), Some("../up"), Some("a/b")] {
        let res = validate_sandbox_toolbox("https://proxy.app.daytona.io/toolbox", bad_id);
        assert_config_err(res, "invalid sandbox ID");
    }
    let custom = resolve_toolbox_target(None, Some("sb1"), Some("https://self.hosted/api"));
    assert_config_err(custom, "custom control plane without toolbox URL");
    for (tb, api) in [
        (
            Some("https://self.hosted/toolbox"),
            Some("https://self.hosted/api"),
        ),
        (None, Some("https://app.daytona.io/api/")),
        (None, Some("   ")),
    ] {
        assert!(resolve_toolbox_target(tb, Some("sb1"), api).is_ok());
    }

    let mut opaque = Url::parse("data:text/plain,hello").expect("parse opaque URL");
    assert_config_err(append_path_segments(&mut opaque, &["seg"]), "opaque path");
    assert_config_err(
        validate_parsed_components(&opaque, true, false),
        "opaque url",
    );
    for creds in ["user:pw", ":pw"] {
        let url = Url::parse(&compose_userinfo_url("https", creds, "example.test/x"))
            .expect("parse userinfo URL");
        assert_config_err(validate_parsed_components(&url, true, false), creds);
    }
}

#[test]
fn validates_bearer_headers_redaction_limits_and_client_builder_errors() {
    for bad_key in [
        None,
        Some("   "),
        Some("tok\r\nX-Evil: 1"),
        Some("tok\tx"),
        Some("tok-\u{00e9}"),
    ] {
        assert_config_err(build_bearer_header(bad_key), "bad api key");
    }
    let header =
        build_bearer_header(Some(" daytona-fixture-token\r\n")).expect("valid bearer header");
    assert!(header.is_sensitive());
    assert_eq!(
        header.to_str().expect("ascii"),
        "Bearer daytona-fixture-token"
    );

    assert_eq!(execute_response_limit(64), (16 * 1024 + 64) * 1024);
    assert_eq!(execute_response_limit(4 << 20), (24 * 1024 + 64) * 1024);

    let err = build_client_from_builder(Client::builder().user_agent("bad\r\nagent"))
        .expect_err("invalid user agent must fail client build");
    assert!(matches!(err, AgentError::Io(_)));
    assert!(build_daytona_client(false).is_ok() && build_daytona_client(true).is_ok());
}

#[tokio::test]
async fn execute_truncates_large_output_and_enforces_size_caps() {
    let large = format!(r#"{{"exitCode":0,"result":"{}"}}"#, "a".repeat(140 * 1024));
    let (first_half, second_half) = large.as_bytes().split_at(large.len() / 2);
    let (addr, server) = spawn_replies(
        vec![
            chunked_reply("200 OK", &[first_half, second_half]),
            oversized_header_reply("200 OK", execute_response_limit(64) + 1),
            fixed_reply("200 OK", "{not-json"),
        ],
        false,
    )
    .await;
    let backend = loopback_backend(addr, 64);
    let truncated = backend
        .execute_command("echo hi", None, None, false, false)
        .await
        .expect("output above max_output_size is truncated, not refused");
    assert_eq!(truncated.stdout, "a".repeat(64));
    for needle in ["exceeded", "invalid JSON"] {
        let err = backend
            .execute_command("echo hi", None, None, false, false)
            .await
            .expect_err("invalid or oversized execute response must fail");
        assert!(err.to_string().contains(needle), "{err}");
    }
    let heads = server.await.expect("stub server join");
    assert!(heads
        .iter()
        .all(|head| !head.to_ascii_lowercase().contains("referer:")));
}

#[tokio::test]
async fn file_operations_enforce_download_cap_and_handle_statuses() {
    let (addr, server) = spawn_replies(
        vec![
            oversized_header_reply("200 OK", MAX_DAYTONA_DOWNLOAD_BYTES + 1),
            fixed_reply("200 OK", "alpha\nbeta\ngamma"),
            fixed_reply("200 OK", "alpha\nbeta\ngamma"),
            fixed_reply("200 OK", "{}"),
            fixed_reply("200 OK", "{}"),
            fixed_reply("404 Not Found", "{}"),
            fixed_reply("408 Request Timeout", "{}"),
        ],
        false,
    )
    .await;
    let backend = loopback_backend(addr, 64);
    let err_dl = backend
        .read_file("/huge.log", Some(0), Some(100))
        .await
        .expect_err("oversized download must fail");
    assert!(err_dl.to_string().contains("exceeded"));
    assert!(err_dl.to_string().ends_with(DOWNLOAD_LIMIT_HINT));
    assert_eq!(
        backend
            .read_file("/ok.txt", None, None)
            .await
            .expect("full"),
        "alpha\nbeta\ngamma"
    );
    assert_eq!(
        backend
            .read_file("/ok.txt", Some(1), Some(1))
            .await
            .expect("sliced"),
        "beta"
    );
    backend.write_file("/ok.txt", "data").await.expect("upload");
    assert!(backend.file_exists("/ok.txt").await.expect("exists"));
    assert!(!backend.file_exists("/missing").await.expect("missing"));
    let timed = backend.file_exists("/slow").await.expect_err("408 timeout");
    assert!(matches!(timed, AgentError::Timeout(_)));
    server.await.expect("file server join");
}

#[tokio::test]
async fn error_statuses_drop_response_bodies_and_timeouts_stay_url_free() {
    let (addr, server) = spawn_replies(
        vec![
            fixed_reply(
                "500 Internal Server Error",
                "Set-Cookie: session=top_secret",
            ),
            fixed_reply("200 OK", "ok"),
        ],
        true,
    )
    .await;
    let err = loopback_backend(addr, 64)
        .write_file("/a.txt", "body")
        .await
        .expect_err("500 upload must fail");
    assert!(err.to_string().contains("500") && !err.to_string().contains("top_secret"));
    let client = test_client(150);
    let ok_resp = fetch_get(&client, format!("http://{addr}/ok")).await;
    let checked = checked_response(ok_resp, "ok").expect("200 is ok");
    let body = read_bounded_bytes(checked, 16, "ok", "").await.expect("ok");
    assert_eq!(body, b"ok");
    let stalled_url = format!("http://{addr}/stalled?token=secret-query");
    let stalled = fetch_get(&client, stalled_url).await;
    let timeout_err = read_bounded_bytes(stalled, 1024, "download", "")
        .await
        .expect_err("stalled body must time out");
    assert!(matches!(timeout_err, AgentError::Timeout(_)));
    assert!(!timeout_err.to_string().contains("secret-query"));
    server.await.expect("error server join");
}

#[tokio::test]
async fn bodies_exactly_at_the_cap_are_read_whole() {
    let body = "0123456789abcdef";
    let (first_half, second_half) = body.as_bytes().split_at(8);
    let (addr, server) = spawn_replies(
        vec![
            fixed_reply("200 OK", body),
            chunked_reply("200 OK", &[first_half, second_half]),
            chunked_reply("200 OK", &[first_half, second_half, b"!"]),
        ],
        false,
    )
    .await;
    let client = test_client(2000);
    for path in ["declared", "chunked"] {
        let response = fetch_get(&client, format!("http://{addr}/{path}")).await;
        let read = read_bounded_bytes(response, body.len(), path, "").await;
        assert_eq!(read.expect("body at the cap"), body.as_bytes(), "{path}");
    }
    let over = fetch_get(&client, format!("http://{addr}/chunked-over")).await;
    let err = read_bounded_bytes(over, body.len(), "chunked-over", "")
        .await
        .expect_err("chunked body 1 byte over cap must fail");
    assert!(err.to_string().contains("exceeded"), "{err}");
    server.await.expect("cap server join");
}

#[tokio::test]
async fn client_init_and_transport_errors_stay_url_free() {
    let closed = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let closed_addr = closed.local_addr().expect("closed addr");
    drop(closed);

    let injected = loopback_backend(closed_addr, 64)
        .with_client_result(Err(AgentError::Io("simulated client failure".into())));
    let init_err = injected
        .file_exists("/x")
        .await
        .expect_err("injected client error");
    assert!(init_err.to_string().contains("simulated client failure"));

    let closed_backend = loopback_backend(closed_addr, 64);
    assert!(closed_backend
        .execute_command("x", None, None, false, false)
        .await
        .is_err());
    assert!(closed_backend.read_file("/x", None, None).await.is_err());
    assert!(closed_backend.write_file("/x", "v").await.is_err());
    assert!(closed_backend.file_exists("/x").await.is_err());

    let client = test_client(2000);
    let io_err = client
        .get(format!("http://{closed_addr}/probe?secret=do-not-leak"))
        .send()
        .await
        .expect_err("closed port must fail");
    let mapped = classify_request_error("probe", io_err);
    assert!(matches!(mapped, AgentError::Io(_)) && !mapped.to_string().contains("do-not-leak"));
}

async fn run_proxy_child_probe() {
    let proxy_addr = std::env::var(PROXY_CHILD_ENV).expect("child proxy env");
    let ok = fixed_reply("200 OK", r#"{"exitCode":0,"result":"direct-ok"}"#);
    let (target_addr, server) = spawn_replies(vec![ok.clone(), ok], false).await;

    for base in [
        format!("http://{target_addr}/toolbox/"),
        format!("http://localhost:{}/toolbox/", target_addr.port()),
    ] {
        let out = backend_for_base(base, 1024)
            .execute_command("echo direct", Some(2), None, false, false)
            .await
            .expect("loopback request must bypass HTTP_PROXY");
        assert_eq!(out.stdout, "direct-ok");
    }
    server.await.expect("child loopback server");

    let err = backend_for_base("https://daytona-proxy-check.invalid/toolbox".into(), 1024)
        .file_exists("/remote")
        .await
        .expect_err("non-loopback HTTPS through rejecting proxy must fail");
    assert!(matches!(err, AgentError::Io(_)));
    assert!(!err.to_string().contains(&proxy_addr));
    assert!(!err.to_string().contains("daytona-proxy-check.invalid"));
}

fn build_proxy_child_command(proxy_addr: SocketAddr, test_name: &str) -> tokio::process::Command {
    let proxy_url = format!("http://{proxy_addr}");
    let exe = std::env::current_exe() // nosemgrep: rust.lang.security.current-exe.current-exe
        .expect("current test executable");
    let mut cmd = tokio::process::Command::new(exe);
    cmd.env_clear()
        .env(PROXY_CHILD_ENV, proxy_addr.to_string())
        .envs([("NO_PROXY", ""), ("no_proxy", "")])
        .args(["--exact", test_name, "--color", "never"])
        .kill_on_drop(true);
    for key in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        cmd.env(key, &proxy_url);
    }
    for key in ["SystemRoot", "SYSTEMROOT", "WINDIR", "LLVM_PROFILE_FILE"] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd
}

#[tokio::test]
async fn isolated_subprocess_verifies_loopback_bypasses_http_proxy() {
    if std::env::var_os(PROXY_CHILD_ENV).is_some() {
        run_proxy_child_probe().await;
        return;
    }
    let (proxy_addr, proxy_task) =
        spawn_replies(vec![fixed_reply("502 Bad Gateway", "")], false).await;
    let (_, module) = module_path!().split_once("::").expect("module path");
    let test_name = format!("{module}::isolated_subprocess_verifies_loopback_bypasses_http_proxy");
    let out = build_proxy_child_command(proxy_addr, &test_name)
        .output()
        .await
        .expect("spawn proxy child test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed; 0 failed"),
        "{stdout}\n{stderr}"
    );
    let heads = timeout(Duration::from_secs(5), proxy_task)
        .await
        .expect("trap proxy did not see non-loopback CONNECT")
        .expect("proxy task join");
    assert_eq!(heads.len(), 1);
    assert_eq!(
        heads[0].lines().next().unwrap_or_default(),
        "CONNECT daytona-proxy-check.invalid:443 HTTP/1.1"
    );
}
