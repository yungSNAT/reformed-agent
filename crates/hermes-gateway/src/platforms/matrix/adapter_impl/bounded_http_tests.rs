// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
#[cfg(windows)]
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn loopback_client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .expect("build loopback HTTP client")
}

fn bounded_test_adapter(homeserver_url: String) -> MatrixAdapter {
    let mut adapter = MatrixAdapter::new_with_decrypt(
        MatrixConfig {
            homeserver_url,
            user_id: "@bot:bounded.invalid".into(),
            access_token: "matrix-bounded-fixture".into(),
            room_id: None,
            proxy: AdapterProxyConfig::default(),
        },
        None,
        None,
    )
    .expect("build Matrix test adapter");
    adapter.client = loopback_client();
    adapter
}

async fn serve_raw_http_once(raw: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener local_addr");
    let handle = tokio::spawn(async move {
        let Ok(Ok((mut stream, _))) =
            tokio::time::timeout(Duration::from_secs(5), listener.accept()).await
        else {
            return;
        };
        let mut req_buf = [0u8; 2048];
        let _ = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut req_buf)).await;
        let _ = stream.write_all(&raw).await;
        let _ = stream.shutdown().await;
    });
    (format!("http://{addr}"), handle)
}

async fn send_raw_get(raw: Vec<u8>) -> (reqwest::Response, tokio::task::JoinHandle<()>) {
    let (url, handle) = serve_raw_http_once(raw).await;
    let resp = loopback_client()
        .get(&url)
        .send()
        .await
        .expect("send loopback GET");
    (resp, handle)
}

#[tokio::test]
async fn read_bounded_bytes_enforces_content_length_and_streaming_caps() {
    let exact_raw =
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd".to_vec();
    let (resp, h1) = send_raw_get(exact_raw).await;
    let bytes = read_bounded_bytes(resp, 4)
        .await
        .expect("exact-limit response should succeed");
    assert_eq!(bytes, b"abcd");
    h1.await.expect("exact server task");

    let cl_over_raw =
        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nabcde".to_vec();
    let (resp, h2) = send_raw_get(cl_over_raw).await;
    let err = read_bounded_bytes(resp, 4)
        .await
        .expect_err("oversized Content-Length must fast-fail");
    assert!(
        err.contains("Content-Length 5 exceeds 4 byte limit"),
        "{err}"
    );
    h2.await.expect("content-length server task");

    let chunked_over_raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\nab\r\n3\r\ncde\r\n0\r\n\r\n".to_vec();
    let (resp, h3) = send_raw_get(chunked_over_raw).await;
    let err = read_bounded_bytes(resp, 4)
        .await
        .expect_err("chunked overflow must fail");
    assert!(err.contains("exceeds 4 byte limit"), "{err}");
    h3.await.expect("chunked server task");

    let truncated_raw =
        b"HTTP/1.1 200 OK\r\nContent-Length: 32\r\nConnection: close\r\n\r\nhi".to_vec();
    let (resp, h4) = send_raw_get(truncated_raw).await;
    assert!(
        read_bounded_bytes(resp, 64).await.is_err(),
        "truncated stream must return read error"
    );
    h4.await.expect("truncated server task");
}

#[tokio::test]
async fn read_bounded_text_preserves_exact_limit_and_truncates_oversized() {
    let exact_raw =
        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello"
            .to_vec();
    let (resp, h1) = send_raw_get(exact_raw).await;
    assert_eq!(read_bounded_text(resp, 5).await, "hello");
    h1.await.expect("exact text task");

    let over_raw = b"HTTP/1.1 500 Internal Server Error\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\nhel\r\n4\r\nlo!!\r\n0\r\n\r\n".to_vec();
    let (resp, h2) = send_raw_get(over_raw).await;
    assert_eq!(read_bounded_text(resp, 5).await, "hello...[truncated]");
    h2.await.expect("over text task");

    let broken_raw =
        b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 40\r\nConnection: close\r\n\r\nerr".to_vec();
    let (resp, h3) = send_raw_get(broken_raw).await;
    assert_eq!(read_bounded_text(resp, 32).await, "err");
    h3.await.expect("broken text task");
}

#[tokio::test]
async fn read_bounded_json_parses_valid_and_rejects_oversized_or_invalid() {
    let ok_raw =
        b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}".to_vec();
    let (resp, h1) = send_raw_get(ok_raw).await;
    let parsed: serde_json::Value = read_bounded_json(resp, 64)
        .await
        .expect("valid JSON within limit");
    assert_eq!(parsed["ok"], serde_json::Value::Bool(true));
    h1.await.expect("valid json task");

    let over_raw =
        b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{}".to_vec();
    let (resp, h2) = send_raw_get(over_raw).await;
    let over_err = read_bounded_json::<serde_json::Value>(resp, 16)
        .await
        .expect_err("oversized JSON must fail");
    assert!(over_err.contains("exceeds 16 byte limit"), "{over_err}");
    h2.await.expect("over json task");

    let bad_raw = b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n{".to_vec();
    let (resp, h3) = send_raw_get(bad_raw).await;
    assert!(
        read_bounded_json::<serde_json::Value>(resp, 64)
            .await
            .is_err(),
        "malformed JSON must fail"
    );
    h3.await.expect("bad json task");
}

#[tokio::test]
async fn matrix_messaging_endpoints_reject_invalid_json() {
    let server = MockServer::start().await;
    let adapter = bounded_test_adapter(server.uri());
    Mock::given(path_regex(r"^/_matrix/client/v3/rooms/"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{"))
        .expect(3)
        .mount(&server)
        .await;

    let room = "!bounded:invalid";
    let send_err = adapter
        .send_text(room, "hello", None)
        .await
        .expect_err("bad send_text JSON must fail");
    assert!(matches!(
        send_err,
        GatewayError::SendFailed(ref msg) if msg.contains("Matrix parse failed:")
    ));
    let react_err = adapter
        .send_reaction(room, "$e1", "+1")
        .await
        .expect_err("bad reaction JSON must fail");
    assert!(matches!(
        react_err,
        GatewayError::SendFailed(ref msg) if msg.contains("Matrix reaction parse:")
    ));
    let redact_err = adapter
        .redact_event(room, "$e1", None)
        .await
        .expect_err("bad redact JSON must fail");
    assert!(matches!(
        redact_err,
        GatewayError::SendFailed(ref msg) if msg.contains("Matrix redact parse:")
    ));
    server.verify().await;
}

#[tokio::test]
async fn matrix_room_endpoints_reject_invalid_json() {
    let server = MockServer::start().await;
    let adapter = bounded_test_adapter(server.uri());
    Mock::given(path_regex(r"^/_matrix/client/v3/rooms/"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/_matrix/client/v3/user/%40bot%3Abounded.invalid/account_data/m.direct",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string("{"))
        .expect(1)
        .mount(&server)
        .await;

    let room = "!bounded:invalid";
    let name_err = adapter
        .get_room_name(room)
        .await
        .expect_err("bad room name JSON must fail");
    assert!(matches!(
        name_err,
        GatewayError::ConnectionFailed(ref msg) if msg.contains("Matrix room name parse:")
    ));
    let dm_err = MatrixAdapter::record_dm_room_with_client(
        &adapter.client,
        &adapter.config,
        room,
        "@alice:bounded.invalid",
    )
    .await
    .expect_err("bad m.direct JSON must fail");
    assert!(matches!(
        dm_err,
        GatewayError::ConnectionFailed(ref msg) if msg.contains("Matrix m.direct parse failed:")
    ));
    server.verify().await;
}

#[tokio::test]
async fn matrix_rpc_and_sync_fast_fail_oversized_content_length() {
    let over_rpc = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        MATRIX_RPC_BODY_MAX_BYTES + 1
    );
    let (rpc_url, rpc_handle) = serve_raw_http_once(over_rpc.into_bytes()).await;
    let rpc_adapter = bounded_test_adapter(rpc_url.clone());
    let req = http::Request::get(format!("{rpc_url}/_matrix/client/v3/keys/query"))
        .body(Vec::new())
        .expect("build HTTP request");
    let rpc_err = rpc_adapter
        .execute_ruma_request(req, "keys/query")
        .await
        .expect_err("oversized RPC body must fail");
    assert!(
        matches!(
            rpc_err,
            GatewayError::ConnectionFailed(ref msg)
                if msg.contains("read response failed") && msg.contains("exceeds")
        ),
        "unexpected RPC error: {rpc_err:?}"
    );
    rpc_handle.await.expect("rpc server task");

    let over_sync = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        MATRIX_SYNC_BODY_MAX_BYTES + 1
    );
    let (sync_url, sync_handle) = serve_raw_http_once(over_sync.into_bytes()).await;
    let sync_adapter = bounded_test_adapter(sync_url);
    let sync_err = sync_adapter
        .sync_once(None)
        .await
        .expect_err("oversized sync body must fail");
    assert!(
        matches!(
            sync_err,
            GatewayError::ConnectionFailed(ref msg)
                if msg.contains("Matrix sync parse failed:") && msg.contains("exceeds")
        ),
        "unexpected sync error: {sync_err:?}"
    );
    sync_handle.await.expect("sync server task");
}

#[tokio::test]
async fn a_first_sync_can_be_larger_than_other_replies() {
    let padding = "x".repeat(MATRIX_JSON_BODY_MAX_BYTES);
    let body = format!(r#"{{"next_batch":"s1","padding":"{padding}"}}"#);
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let (url, handle) = serve_raw_http_once(reply.into_bytes()).await;
    bounded_test_adapter(url)
        .sync_once(None)
        .await
        .expect("a large first sync");
    handle.await.expect("sync server task");
}

#[cfg(windows)]
#[test]
fn taskkill_uses_the_windows_system_directory() {
    let system = PathBuf::from(winsafe::GetSystemDirectory().unwrap());
    let command = windows_taskkill_command().unwrap();
    assert_eq!(
        Path::new(command.get_program()),
        system.join("taskkill.exe")
    );
    assert_eq!(
        command.get_envs().collect::<Vec<_>>(),
        vec![(
            std::ffi::OsStr::new("SystemRoot"),
            Some(system.parent().unwrap().as_os_str())
        )]
    );
}

#[cfg(unix)]
#[test]
fn bridge_cleanup_kills_the_whole_process_group() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    for leader_exited in [false, true] {
        let mut bridge = Command::new("cat")
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let group = i32::try_from(bridge.id()).unwrap();
        let peer = Command::new("sleep")
            .arg("5")
            .stdout(Stdio::piped())
            .process_group(group)
            .spawn()
            .unwrap();
        if leader_exited {
            // Let the bridge exit whilst its peer still holds a pipe open.
            drop(bridge.stdin.take());
            assert!(bridge.wait().unwrap().success());
        }
        let killed = MatrixAdapter::kill_process_tree(&mut bridge);
        let output = peer.wait_with_output().unwrap();
        assert!(killed);
        assert_eq!(
            output.status.signal(),
            Some(nix::sys::signal::Signal::SIGKILL as i32)
        );
    }
}
