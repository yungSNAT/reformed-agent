use super::*;
use std::time::Duration;

mod http_guard_tests;

#[test]
fn test_parse_query_and_html_pages() {
    let params = parse_query("code=abc123&state=xyz&scope=read");
    assert_eq!(params.get("code").expect("code param"), "abc123");
    assert_eq!(params.get("state").expect("state param"), "xyz");
    assert_eq!(params.get("scope").expect("scope param"), "read");
    let encoded = parse_query("redirect_uri=http%3A%2F%2Flocalhost%3A8080%2Fcallback");
    assert_eq!(
        encoded.get("redirect_uri").expect("redirect_uri param"),
        "http://localhost:8080/callback"
    );
    assert!(parse_query("").is_empty());
    let ok_html = success_page("Arts & Crafts <team>");
    assert!(ok_html.contains("Arts &amp; Crafts &lt;team&gt;"));
    assert!(ok_html.contains("Authorization Successful"));
    assert!(!success_page("").contains("User:"));
    let err_html = error_page("Connection <paused> & retried");
    assert!(err_html.contains("Connection &lt;paused&gt; &amp; retried"));
    assert!(err_html.contains("Authorization Failed"));
}

#[test]
fn test_token_roundtrip_topup_and_rand() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("lumio.json");
    let data = LumioToken {
        token: "fixture-tok-123".into(),
        username: "testuser".into(),
        created_at: 1234567890.0,
        base_url: "https://api.lumio.run".into(),
    };
    let json = serde_json::to_string_pretty(&data).expect("serialize token");
    std::fs::write(&path, &json).expect("write token file");
    let loaded: LumioToken =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read token file"))
            .expect("parse token");
    assert_eq!(loaded.token, "fixture-tok-123");
    assert_eq!(loaded.username, "testuser");
    let hint = topup_hint();
    assert!(hint.contains("lumio.run") && hint.contains("topup"));
    let (first, second) = (rand_u128(), rand_u128());
    assert_ne!(first, 0);
    assert_ne!(first, second);
}

#[test]
fn login_listener_and_invalid_base_url_checks() {
    let _lock = crate::test_env_lock::lock();
    let _env = crate::test_env_lock::EnvGuard::capture(&["HERMES_NO_BROWSER", "LUMIO_BASE_URL"]);
    std::env::set_var("HERMES_NO_BROWSER", "1");
    std::env::set_var("LUMIO_BASE_URL", "http://remote.example");

    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    let rejected = runtime.block_on(login_with_options(false, "127.0.0.1:0", 1));
    assert!(!rejected.success);
    assert!(rejected
        .error
        .as_deref()
        .is_some_and(|msg| msg.contains("HTTP is only allowed for loopback")));

    std::env::remove_var("LUMIO_BASE_URL");
    let result = runtime.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(30),
            login_with_options(true, "127.0.0.1:0", 0),
        )
        .await
    });
    runtime.shutdown_timeout(Duration::from_secs(5));
    let timed_out = result.expect("login_with_options should time out immediately");
    assert!(!timed_out.success);
    assert_eq!(
        timed_out.error.as_deref(),
        Some("Authorization timed out (5 minutes)")
    );
}

fn callback_stream_pair(payload: Option<&[u8]>) -> (std::net::TcpStream, std::net::TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind pair");
    let addr = listener.local_addr().expect("pair addr");
    let mut client = std::net::TcpStream::connect(addr).expect("connect pair");
    let (server, _) = listener.accept().expect("accept pair");
    if let Some(bytes) = payload {
        client.write_all(bytes).expect("write pair payload");
    } else {
        server.set_nonblocking(true).expect("set nonblocking");
    }
    (client, server)
}

#[tokio::test]
async fn login_bind_error_and_callback_branches() {
    let _lock = crate::test_env_lock::lock_async().await;
    let bind_err = login_with_options(false, "256.256.256.256:0", 1).await;
    assert!(!bind_err.success);
    assert!(bind_err.error.expect("bind err").contains("Failed to bind"));

    let (_tx_hold, rx) = oneshot::channel::<LoginResult>();
    let waited =
        wait_for_login_result(rx, tokio::spawn(std::future::pending()), Duration::ZERO).await;
    assert_eq!(waited.error.as_deref(), Some("Authorization timed out"));

    let (tx, _rx) = oneshot::channel();
    let tx = Arc::new(Mutex::new(Some(tx)));
    for payload in [None, Some(b"GET /other HTTP/1.1\r\n\r\n".as_slice())] {
        let (_c, mut s) = callback_stream_pair(payload);
        assert!(!handle_callback_stream(
            &mut s,
            "st",
            1,
            "http://127.0.0.1:1",
            &tx
        ));
    }
    for (req, expected) in [
        (
            b"GET /callback?state=wrong HTTP/1.1\r\n\r\n".as_slice(),
            "State mismatch (CSRF)",
        ),
        (
            b"GET /callback?state=st&error=weird HTTP/1.1\r\n\r\n".as_slice(),
            "Authorization failed, please retry",
        ),
    ] {
        let (tx_case, rx_case) = oneshot::channel();
        let tx_case = Arc::new(Mutex::new(Some(tx_case)));
        let (_c, mut s) = callback_stream_pair(Some(req));
        assert!(handle_callback_stream(
            &mut s,
            "st",
            1,
            "http://127.0.0.1:1",
            &tx_case
        ));
        assert_eq!(
            rx_case.await.expect("case result").error.as_deref(),
            Some(expected)
        );
    }
}
