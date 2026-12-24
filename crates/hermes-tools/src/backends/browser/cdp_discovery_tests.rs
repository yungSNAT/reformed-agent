use super::http_guard_tests::{
    chunked_http_reply, raw_http_reply, spawn_counting_sink, spawn_raw_http_server,
};
use super::*;

#[tokio::test]
async fn cdp_discovery_rejects_control_chars_and_remote_http_credentials() {
    let client = reqwest::Client::new();
    let ctrl_err = resolve_cdp_ws_url(&client, "http://127.0.0.1:9222\r\n")
        .await
        .expect_err("control chars rejected")
        .message();
    assert!(ctrl_err.contains("control characters"), "{ctrl_err}");

    let user = "cdp_user";
    let secret = "cdp_pass_secret";
    let remote = format!("http://{user}:{secret}@remote.example:9222");
    let cred_err = resolve_cdp_ws_url(&client, &remote)
        .await
        .expect_err("non-loopback http userinfo rejected")
        .message();
    assert!(
        cred_err.contains("http://remote.example:9222"),
        "{cred_err}"
    );
    assert!(!cred_err.contains(secret), "{cred_err}");
}

#[tokio::test]
async fn cdp_discovery_blocks_redirects_and_bounds_response_bodies() {
    let (sink_addr, sink) = spawn_counting_sink().await;
    let redirect = raw_http_reply(
        "302 Found",
        &format!("Location: http://{sink_addr}/json/version\r\n"),
        b"moved",
    );
    let (addr, server) = spawn_raw_http_server(vec![
        redirect,
        raw_http_reply("200 OK", "Content-Type: application/json\r\n", &[b' '; 64]),
        chunked_http_reply(
            "200 OK",
            &[b"{\"webSocketDebuggerUrl\":", b"\"ws://127.0.0.1:9/a\"}"],
        ),
    ])
    .await;
    let endpoint = format!("http://{addr}");

    let redir_err = cdp_discovery::resolve_cdp_ws_url_with_limits(&endpoint, 32, 32)
        .await
        .expect_err("redirect blocked");
    assert!(redir_err.contains("HTTP 302"), "{redir_err}");

    let cl_err = cdp_discovery::resolve_cdp_ws_url_with_limits(&endpoint, 32, 32)
        .await
        .expect_err("oversize content-length blocked");
    assert!(cl_err.contains("exceeded 32-byte limit"), "{cl_err}");

    let chunk_err = cdp_discovery::resolve_cdp_ws_url_with_limits(&endpoint, 32, 32)
        .await
        .expect_err("oversize chunked body blocked");
    assert!(chunk_err.contains("exceeded 32-byte limit"), "{chunk_err}");

    assert_eq!(server.await.expect("server join"), 3);
    assert_eq!(
        sink.await.expect("sink join"),
        0,
        "redirect target must not be contacted"
    );
}

#[tokio::test]
async fn cdp_discovery_handles_malformed_json_errors_and_ws_schemes() {
    let (addr, server) = spawn_raw_http_server(vec![
        raw_http_reply("200 OK", "Content-Type: application/json\r\n", b"not-json"),
        raw_http_reply("200 OK", "Content-Type: application/json\r\n", b"{}"),
        raw_http_reply("502 Bad Gateway", "", b""),
        raw_http_reply(
            "500 Internal Server Error",
            "",
            b"token=SecretValue1234567890",
        ),
    ])
    .await;
    let endpoint = format!("http://{addr}");

    let json_err = cdp_discovery::resolve_cdp_ws_url_with_limits(&endpoint, 64, 32)
        .await
        .expect_err("malformed json rejected");
    assert!(json_err.contains(&endpoint), "{json_err}");

    let missing_err = cdp_discovery::resolve_cdp_ws_url_with_limits(&endpoint, 64, 32)
        .await
        .expect_err("missing ws field rejected");
    assert!(
        missing_err.contains("no webSocketDebuggerUrl"),
        "{missing_err}"
    );

    let empty_err = cdp_discovery::resolve_cdp_ws_url_with_limits(&endpoint, 64, 32)
        .await
        .expect_err("empty 502 error");
    assert!(empty_err.contains("HTTP 502"), "{empty_err}");

    let redact_err = cdp_discovery::resolve_cdp_ws_url_with_limits(&endpoint, 64, 64)
        .await
        .expect_err("500 error redacted");
    assert!(
        !redact_err.contains("SecretValue1234567890"),
        "{redact_err}"
    );
    assert!(redact_err.contains("[REDACTED]"), "{redact_err}");
    assert_eq!(server.await.expect("server join"), 4);
}

#[tokio::test]
async fn cdp_discovery_pins_localhost_and_handles_ws_passthrough_and_schemes() {
    assert!(cdp_discovery::resolve_cdp_ws_url("not-a-url")
        .await
        .is_err());
    assert!(cdp_discovery::resolve_cdp_ws_url("ftp://127.0.0.1:9")
        .await
        .is_err());
    let direct = cdp_discovery::resolve_cdp_ws_url("ws://127.0.0.1:9222/devtools/browser/1")
        .await
        .expect("direct ws passthrough");
    assert_eq!(direct, "ws://127.0.0.1:9222/devtools/browser/1");

    let body = br#"{"webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/browser/local"}"#;
    let reply = raw_http_reply("200 OK", "Content-Type: application/json\r\n", body);
    let (addr, server) = spawn_raw_http_server(vec![reply.clone(), reply]).await;
    let _cdp = CloudCdpConnection::default();
    let client = reqwest::Client::new();
    let endpoint = format!("http://localhost:{}", addr.port());
    let resolved = resolve_cdp_ws_url(&client, &endpoint)
        .await
        .map_err(CdpFailure::message)
        .expect("localhost discovery resolves");
    assert_eq!(resolved, "ws://127.0.0.1:9222/devtools/browser/local");
    let explicit = format!("{endpoint}/json/version");
    let resolved_explicit = resolve_cdp_ws_url(&client, &explicit)
        .await
        .map_err(CdpFailure::message)
        .expect("explicit /json/version path resolves");
    assert_eq!(resolved_explicit, resolved);
    assert_eq!(server.await.expect("server join"), 2);
}
