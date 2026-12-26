// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[test]
fn a_body_over_the_limit_or_of_unstated_length_is_unbounded() {
    let with = |pairs: &[(header::HeaderName, &str)]| {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(name, value.parse().unwrap());
        }
        unbounded_body(&headers)
    };
    assert!(!with(&[]));
    assert!(!with(&[(header::CONTENT_LENGTH, "16384")]));
    assert!(with(&[(header::CONTENT_LENGTH, "16385")]));
    assert!(with(&[(header::CONTENT_LENGTH, "invalid")]));
    assert!(with(&[
        (header::CONTENT_LENGTH, "0"),
        (header::CONTENT_LENGTH, "1")
    ]));
    assert!(with(&[(header::TRANSFER_ENCODING, "chunked")]));
}

/// Any website can make the launch page post made-up tickets, so they must never block a real one.
#[tokio::test]
async fn failed_redemptions_never_block_a_valid_ticket() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    for attempt in 0..50 {
        let reply = served.redeem(&format!("wrong-{attempt}")).await;
        assert_eq!(reply.status, 403, "attempt {attempt}");
        reply.assert_strict();
    }
    assert_eq!(served.redeem(&served.ticket(false)).await.status, 204);
    served.stop().await;
}

#[tokio::test]
async fn a_half_sent_request_cannot_hold_up_stopping() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let mut half_sent = tokio::net::TcpStream::connect(served.addr).await.unwrap();
    half_sent.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
    // The server reads the half-sent request, which came first, before it answers this one.
    assert_eq!(served.call("GET", "/", &[]).await.status, 401);
    tokio::time::pause();
    let asked = tokio::time::Instant::now();
    tokio::time::timeout(2 * SHUTDOWN_GRACE, served.stop())
        .await
        .expect("stopping has a deadline");
    assert!(
        asked.elapsed() >= SHUTDOWN_GRACE,
        "a request in progress gets time to finish"
    );
    drop(half_sent);
}

#[tokio::test]
async fn an_oversized_or_chunked_body_is_refused_unread() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let host = served.host();
    let origin = served.origin();
    let too_long = (MAX_BODY + 1).to_string();
    for method in ["POST", "GET"] {
        let reply = served
            .call(
                method,
                "/logout",
                &[
                    ("Origin", origin.as_str()),
                    ("Content-Length", too_long.as_str()),
                ],
            )
            .await;
        assert_eq!(reply.status, 413, "{method}");
        reply.assert_strict();
    }
    let chunked = send_raw(
        served.addr,
        &format!(
            "POST /logout HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\n\
             Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(chunked.status, 413);
    served.stop().await;
}
