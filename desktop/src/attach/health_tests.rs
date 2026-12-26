// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The version check against a scripted health answer: another version is refused for good, and
//! an answer that is missing, slow, too long or not a version is not.

use std::io::BufRead;
use std::io::BufReader;
use std::io::Write;
use std::net::SocketAddr;
use std::net::TcpListener;
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

use serde_json::Value;
use serde_json::json;

use super::MAX_ANSWER;
use super::require_same_version;
use crate::engine::launch_tests::CHILD_WAIT;

const OURS: &str = env!("CARGO_PKG_VERSION");

pub(in crate::attach) fn ok(body: &Value) -> Vec<u8> {
    format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{body}").into_bytes()
}

/// Answers one request with `answer` and returns that request.
pub(in crate::attach) fn serve(answer: Vec<u8>) -> (SocketAddr, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let addr = listener.local_addr().expect("addr");
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for health check connection"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("accept: {err}"),
            }
        };
        stream.set_nonblocking(false).expect("blocking");
        let mut request = String::new();
        let mut reader = BufReader::new(&stream);
        while !request.ends_with("\r\n\r\n") {
            assert_ne!(
                reader.read_line(&mut request).expect("read"),
                0,
                "cut short"
            );
        }
        // A client that stops reading at its size limit may close first.
        let _ = stream.write_all(&answer);
        request
    });
    (addr, server)
}

fn refusal(answer: Vec<u8>) -> String {
    let (addr, server) = serve(answer);
    let refused = require_same_version(addr, CHILD_WAIT).expect_err("a refusal");
    server.join().expect("server");
    refused
}

#[test]
fn a_gateway_of_the_same_version_passes_and_is_sent_no_credential() {
    let (addr, server) = serve(ok(&json!({"ok": true, "version": OURS})));
    assert_eq!(require_same_version(addr, CHILD_WAIT), Ok(()));
    assert_eq!(
        server.join().expect("server"),
        format!("GET /api/health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
    );
}

#[test]
fn a_gateway_of_another_version_is_refused_for_good_with_a_command_that_fixes_it() {
    assert_eq!(
        refusal(ok(&json!({"version": "0.0.1"}))),
        format!(
            "permanent: The shared gateway is version 0.0.1, but this app is version {OURS}. Install matching versions, run `reformed gateway restart`, then reopen the app."
        )
    );
}

#[test]
fn a_long_version_string_is_cut_before_it_reaches_the_screen() {
    let shown = refusal(ok(&json!({"version": "\u{20ac}".repeat(5000)})));
    assert_eq!(shown.matches('\u{20ac}').count(), 64, "{shown}");
}

#[test]
fn an_answer_without_a_version_is_not_a_refusal_for_good() {
    let version = json!({"version": OURS}).to_string();
    let too_long = json!({"pad": "x".repeat(MAX_ANSWER as usize), "version": OURS});
    for answer in [
        Vec::new(),
        version.clone().into_bytes(),
        format!("HTTP/1.1 404 Not Found\r\n\r\n{version}").into_bytes(),
        b"HTTP/1.1 200 OK\r\n\r\nnot json".to_vec(),
        ok(&json!({"version": 1})),
        ok(&too_long),
    ] {
        let sent = String::from_utf8_lossy(&answer[..answer.len().min(80)]).into_owned();
        assert_eq!(
            refusal(answer),
            "The shared gateway did not report its version",
            "{sent}"
        );
    }
}

#[test]
fn a_gateway_that_does_not_answer_is_not_a_refusal_for_good() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let start = Instant::now();
    let silent = require_same_version(addr, Duration::from_millis(200)).expect_err("no answer");
    assert!(start.elapsed() < CHILD_WAIT, "the time limit was not kept");
    drop(listener);
    let closed = require_same_version(addr, CHILD_WAIT).expect_err("nothing listens");
    for err in [silent, closed] {
        assert!(
            err.starts_with("The app could not check the version of the shared gateway: "),
            "{err}"
        );
    }
}
