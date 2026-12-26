// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::error::Error;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use url::Url;

use super::{allows_redirect, BasePlatformAdapter, MAX_PLATFORM_REDIRECTS};

const TEST_TIMEOUT: Duration = Duration::from_secs(2);
const API_KEY_VALUE: &str = "fixture-api-key-value";

fn error_chain_contains(err: &reqwest::Error, needle: &str) -> bool {
    if err.to_string().to_ascii_lowercase().contains(needle) {
        return true;
    }
    let mut source = err.source();
    while let Some(cause) = source {
        if cause.to_string().to_ascii_lowercase().contains(needle) {
            return true;
        }
        source = cause.source();
    }
    false
}

async fn read_http_head(stream: &mut TcpStream) -> String {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 512];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 8192 {
        let n = tokio::time::timeout(TEST_TIMEOUT, stream.read(&mut chunk))
            .await
            .expect("read timeout")
            .expect("read request");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn request_path(head: &str) -> &str {
    head.lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("")
}

async fn write_response(stream: &mut TcpStream, raw: String) {
    tokio::time::timeout(TEST_TIMEOUT, stream.write_all(raw.as_bytes()))
        .await
        .expect("write timeout")
        .expect("write response");
    let _ = stream.shutdown().await;
}

fn redirect_response(status: u16, location: &str) -> String {
    format!(
        "HTTP/1.1 {status} Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn ok_response(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

async fn spawn_same_origin_redirect_server(status: u16) -> (String, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind origin");
    let addr = listener.local_addr().expect("origin addr");
    let base_url = format!("http://{addr}");
    let target = format!("{base_url}/final");
    let task = tokio::spawn(async move {
        let mut final_head = String::new();
        for _ in 0..2 {
            let (mut stream, _) = tokio::time::timeout(TEST_TIMEOUT, listener.accept())
                .await
                .expect("accept timeout")
                .expect("accept");
            let head = read_http_head(&mut stream).await;
            if request_path(&head) == "/start" {
                write_response(&mut stream, redirect_response(status, &target)).await;
            } else {
                final_head = head;
                write_response(&mut stream, ok_response("ok")).await;
            }
        }
        final_head
    });
    (base_url, task)
}

async fn spawn_redirect_chain_server(total_hops: usize) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind chain");
    let addr = listener.local_addr().expect("chain addr");
    let base_url = format!("http://{addr}");
    let task = tokio::spawn(async move {
        for _ in 0..=total_hops {
            let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(TEST_TIMEOUT, listener.accept()).await
            else {
                break;
            };
            let head = read_http_head(&mut stream).await;
            let hop: usize = request_path(&head)
                .trim_start_matches("/hop/")
                .parse()
                .expect("numeric hop path");
            if hop < total_hops {
                let next = format!("/hop/{}", hop + 1);
                write_response(&mut stream, redirect_response(302, &next)).await;
            } else {
                write_response(&mut stream, ok_response("reached")).await;
            }
        }
    });
    (base_url, task)
}

#[test]
fn redirects_require_the_original_tuple_origin_and_no_userinfo() {
    let same_cases = [
        ("http://127.0.0.1:8080/a", "http://127.0.0.1:8080/b"),
        ("https://example.invalid/a", "https://example.invalid:443/b"),
        ("http://example.invalid:80/a", "http://example.invalid/b"),
        ("https://EXAMPLE.INVALID/a", "https://example.invalid/b"),
    ];
    for (origin, target) in same_cases {
        let origin = Url::parse(origin).expect("origin url");
        let target = Url::parse(target).expect("target url");
        assert!(
            allows_redirect(std::slice::from_ref(&origin), &target),
            "expected same origin: {origin} -> {target}"
        );
    }

    let user_pass = format!("http://{}:{}@127.0.0.1:8080/b", "user", "pass");
    let user_only = format!("http://{}@127.0.0.1:8080/b", "user");
    let pass_only = format!("http://:{}@127.0.0.1:8080/b", "pass");
    let rejected_cases = [
        ("https://example.invalid/a", "http://example.invalid/b"),
        ("http://example.invalid/a", "https://example.invalid/b"),
        ("http://127.0.0.1:8080/a", "http://localhost:8080/b"),
        ("http://127.0.0.1:8080/a", "http://127.0.0.1:9090/b"),
        ("data:text/plain,a", "data:text/plain,b"),
        ("file:///a", "file:///b"),
        ("http://127.0.0.1:8080/a", user_pass.as_str()),
        ("http://127.0.0.1:8080/a", user_only.as_str()),
        ("http://127.0.0.1:8080/a", pass_only.as_str()),
    ];
    for (origin, target) in rejected_cases {
        let origin = Url::parse(origin).expect("origin url");
        let target = Url::parse(target).expect("target url");
        assert!(
            !allows_redirect(std::slice::from_ref(&origin), &target),
            "expected rejection: {origin} -> {target}"
        );
    }

    let sample_origin = Url::parse("http://127.0.0.1:8080/a").expect("sample origin");
    let sample_target = Url::parse("http://127.0.0.1:8080/b").expect("sample target");
    assert!(!allows_redirect(&[], &sample_target));
    assert!(allows_redirect(
        std::slice::from_ref(&sample_origin),
        &sample_target
    ));
    let other = Url::parse("https://example.invalid/").expect("other origin");
    assert!(!allows_redirect(&[sample_origin, other.clone()], &other));
}

#[tokio::test]
async fn build_client_follows_same_origin_redirects_and_preserves_custom_header() {
    let client = BasePlatformAdapter::new("token")
        .build_client()
        .expect("build client");
    for status in [302_u16, 307_u16] {
        let (base_url, server) = spawn_same_origin_redirect_server(status).await;
        let resp = tokio::time::timeout(
            TEST_TIMEOUT,
            client
                .get(format!("{base_url}/start"))
                .header("X-Api-Key", API_KEY_VALUE)
                .send(),
        )
        .await
        .expect("send timeout")
        .expect("same-origin redirect should succeed");
        assert_eq!(resp.status().as_u16(), 200);
        let body = resp.text().await.expect("body");
        assert_eq!(body, "ok");

        let final_head = server.await.expect("server task").to_ascii_lowercase();
        assert!(
            final_head.contains(&format!("x-api-key: {API_KEY_VALUE}")),
            "missing X-Api-Key on redirected request: {final_head}"
        );
    }
}

#[tokio::test]
async fn build_client_refuses_cross_origin_redirect_without_connecting() {
    let trap = TcpListener::bind("127.0.0.1:0").await.expect("bind trap");
    let trap_addr = trap.local_addr().expect("trap addr");
    let trap_url = format!("http://{trap_addr}/steal");

    let origin = TcpListener::bind("127.0.0.1:0").await.expect("bind origin");
    let origin_addr = origin.local_addr().expect("origin addr");
    let origin_task = tokio::spawn(async move {
        let (mut stream, _) = tokio::time::timeout(TEST_TIMEOUT, origin.accept())
            .await
            .expect("accept timeout")
            .expect("accept");
        let _ = read_http_head(&mut stream).await;
        write_response(&mut stream, redirect_response(302, &trap_url)).await;
    });

    let client = BasePlatformAdapter::new("token")
        .build_client()
        .expect("build client");
    let err = tokio::time::timeout(
        TEST_TIMEOUT,
        client
            .get(format!("http://{origin_addr}/start"))
            .header("X-Api-Key", API_KEY_VALUE)
            .send(),
    )
    .await
    .expect("send timeout")
    .expect_err("cross-origin redirect must fail");

    assert!(err.is_redirect(), "expected redirect error, got {err}");
    assert!(
        error_chain_contains(&err, "cross-origin"),
        "expected cross-origin error detail, got {err}"
    );
    origin_task.await.expect("origin task");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), trap.accept())
            .await
            .is_err(),
        "cross-origin target must receive zero connections"
    );
}

#[tokio::test]
async fn build_client_allows_max_same_origin_hops_and_rejects_excess() {
    let client = BasePlatformAdapter::new("token")
        .build_client()
        .expect("build client");

    let (ok_base, ok_server) = spawn_redirect_chain_server(MAX_PLATFORM_REDIRECTS).await;
    let resp = tokio::time::timeout(TEST_TIMEOUT, client.get(format!("{ok_base}/hop/0")).send())
        .await
        .expect("send timeout")
        .expect("exact max hops should succeed");
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.text().await.expect("body"), "reached");
    ok_server.await.expect("ok chain task");

    let (over_base, over_server) = spawn_redirect_chain_server(MAX_PLATFORM_REDIRECTS + 1).await;
    let err = tokio::time::timeout(
        TEST_TIMEOUT,
        client.get(format!("{over_base}/hop/0")).send(),
    )
    .await
    .expect("send timeout")
    .expect_err("exceeding max hops must fail");
    assert!(err.is_redirect(), "expected redirect error, got {err}");
    assert!(
        error_chain_contains(&err, "too many redirects"),
        "expected too many redirects error, got {err}"
    );
    over_server.abort();
}

#[tokio::test]
async fn proxied_client_builder_refuses_cross_origin_redirect() {
    let trap = TcpListener::bind("127.0.0.1:0").await.expect("bind trap");
    let trap_url = format!("http://{}/steal", trap.local_addr().expect("trap addr"));
    let origin = TcpListener::bind("127.0.0.1:0").await.expect("bind origin");
    let origin_addr = origin.local_addr().expect("origin addr");
    let origin_task = tokio::spawn(async move {
        let (mut stream, _) = tokio::time::timeout(TEST_TIMEOUT, origin.accept())
            .await
            .expect("accept timeout")
            .expect("accept");
        let _ = read_http_head(&mut stream).await;
        write_response(&mut stream, redirect_response(302, &trap_url)).await;
    });
    let client = BasePlatformAdapter::new("token")
        .proxied_client_builder()
        .expect("builder")
        .build()
        .expect("client");
    let err = tokio::time::timeout(
        TEST_TIMEOUT,
        client.get(format!("http://{origin_addr}/start")).send(),
    )
    .await
    .expect("send timeout")
    .expect_err("cross-origin redirect must fail");
    assert!(error_chain_contains(&err, "cross-origin"), "got {err}");
    origin_task.await.expect("origin task");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), trap.accept())
            .await
            .is_err()
    );
}
