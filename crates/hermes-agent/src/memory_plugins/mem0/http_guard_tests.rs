// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::collections::HashMap;
use std::io;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::Url;
use serde_json::json;

use super::http_guard;

#[test]
fn validate_base_url_accepts_https_and_canonical_loopback() {
    let https = http_guard::validate_base_url(" https://api.mem0.ai/v1/ ", "Mem0")
        .expect("https base URL should be valid");
    assert_eq!(https.base, "https://api.mem0.ai/v1");
    assert!(!https.is_loopback);

    let v4 = http_guard::validate_base_url("http://127.0.0.1:8080/", "Mem0")
        .expect("canonical IPv4 loopback should be valid");
    assert_eq!(v4.base, "http://127.0.0.1:8080");
    assert!(v4.is_loopback);

    let port_zero = http_guard::validate_base_url("http://127.0.0.1:0", "Mem0")
        .expect("port zero loopback should remain valid for local dead-port fixtures");
    assert!(port_zero.is_loopback);

    let v6 = http_guard::validate_base_url("http://[::1]:8080/", "RetainDB")
        .expect("canonical IPv6 loopback should be valid");
    assert_eq!(v6.base, "http://[::1]:8080");
    assert!(v6.is_loopback);

    let v6_bare = http_guard::validate_base_url("http://[::1]", "RetainDB")
        .expect("canonical IPv6 loopback without port should be valid");
    assert!(v6_bare.is_loopback);

    let localhost = http_guard::validate_base_url("http://LOCALHOST:9000/", "Supermemory")
        .expect("localhost HTTP should be valid");
    assert_eq!(localhost.base, "http://localhost:9000");
    assert!(localhost.is_loopback);

    let https_local = http_guard::validate_base_url("https://localhost:8443", "Mem0")
        .expect("https localhost should be valid");
    assert!(https_local.is_loopback);
}

#[test]
fn validate_base_url_rejects_remote_http_and_non_canonical_loopback() {
    let rejected = [
        "http://api.mem0.ai/v1",
        "http://example.com:8080",
        "http://127.1:8080",
        "http://127.0.0.2:8080",
        "http://0x7f000001:8080",
        "http://2130706433:8080",
        "http://0177.0.0.1:8080",
        "http://[0:0:0:0:0:0:0:1]:8080",
        "http://[::ffff:127.0.0.1]:8080",
        "http://sub.localhost:8080",
        "http://localhost.:8080",
    ];
    for candidate in rejected {
        let err = http_guard::validate_base_url(candidate, "Mem0")
            .expect_err("non-canonical or remote http URL must fail closed");
        assert!(
            err.contains("plain http://"),
            "unexpected error for {candidate}: {err}"
        );
    }
}

#[test]
fn validate_base_url_rejects_userinfo_controls_backslashes_and_fragments() {
    let user_pass = format!("https://{}:{}@api.mem0.ai/v1", "alice", "tok-val");
    let user_only = format!("http://{}@127.0.0.1:8080", "alice");
    let empty_user = format!("https://{}@api.mem0.ai", "");
    let invalid = [
        "",
        "   ",
        "https://api.mem0.ai\n/v1",
        "https://api.mem0.ai\r/v1",
        "https://api.mem0.ai\t/v1",
        "https://api.mem0.ai/v1\n",
        "https://api.mem0.ai/a b",
        "https://api.mem0.ai /v1",
        "http://127.0.0.1\\@evil.test",
        "https://api.mem0.ai\\v1",
        "ftp://127.0.0.1:8080",
        "api.mem0.ai/v1",
        "https://api.mem0.ai/v1#frag",
        "http://127.0.0.1:8080#frag",
        "https://api.mem0.ai/v1?a=1",
        "https:///missing-host",
        "https://api.mem0.ai:080",
        "https://api.mem0.ai:99999",
        "https://api.mem0.ai:abc",
        "https://api.mem0.ai:",
        "https://:8080",
        "https://[]",
        "https://[[::1]]",
        "https://[::1",
        "https://[::1]extra",
        "https://[::1]:99999",
        "https://127.0.0.1]",
        "https://127.0.0.1%2e",
        "https://[not-ipv6]",
        user_pass.as_str(),
        user_only.as_str(),
        empty_user.as_str(),
    ];
    for candidate in invalid {
        let err = http_guard::validate_base_url(candidate, "Mem0")
            .expect_err("malformed or unsafe base URL must be rejected");
        assert!(
            err.contains("Invalid Mem0 base URL"),
            "unexpected error for {candidate:?}: {err}"
        );
    }
}

#[test]
fn invalid_bracketed_hosts_fail_before_url_normalisation() {
    for url in ["https://[]", "https://[[::1]"] {
        let error = http_guard::validate_base_url(url, "Mem0").unwrap_err();
        assert!(
            error.contains("invalid host or embedded userinfo"),
            "{error}"
        );
    }
}

#[test]
fn build_request_url_enforces_path_safety_and_origin() {
    let valid = http_guard::validate_base_url("http://127.0.0.1:8080/v1", "Mem0")
        .expect("valid loopback base");
    let built = http_guard::build_request_url(&valid, "/memories", "Mem0")
        .expect("normal path should succeed");
    assert_eq!(built.as_str(), "http://127.0.0.1:8080/v1/memories");

    for bad_path in ["/v1#frag", "/v1\\evil", "/v1\nbad"] {
        let err = http_guard::build_request_url(&valid, bad_path, "Mem0")
            .expect_err("unsafe request path must fail closed");
        assert!(err.contains("Invalid Mem0 request path"), "{err}");
    }

    let wrong_origin = http_guard::ValidatedBaseUrl {
        base: "https://other.example".to_string(),
        origin: valid.origin.clone(),
        is_loopback: false,
    };
    let origin_err = http_guard::build_request_url(&wrong_origin, "/x", "Mem0")
        .expect_err("mismatched origin must fail closed");
    assert!(origin_err.contains("origin mismatch"), "{origin_err}");

    let unparseable = http_guard::ValidatedBaseUrl {
        base: "not a url".to_string(),
        origin: Url::parse("https://api.mem0.ai")
            .expect("static URL")
            .origin(),
        is_loopback: false,
    };
    let parse_err = http_guard::build_request_url(&unparseable, "/x", "Mem0")
        .expect_err("unparseable joined URL must fail");
    assert!(
        parse_err.contains("Invalid Mem0 request URL"),
        "{parse_err}"
    );
}

#[test]
fn sanitize_timeout_clamps_and_handles_non_finite_values() {
    assert_eq!(
        http_guard::sanitize_timeout_secs(0.1),
        Duration::from_secs(1)
    );
    assert_eq!(
        http_guard::sanitize_timeout_secs(12.5),
        Duration::from_millis(12_500)
    );
    assert_eq!(
        http_guard::sanitize_timeout_secs(999.0),
        Duration::from_secs(60)
    );
    assert_eq!(
        http_guard::sanitize_timeout_secs(f64::NAN),
        Duration::from_secs(10)
    );
    assert_eq!(
        http_guard::sanitize_timeout_secs(f64::INFINITY),
        Duration::from_secs(10)
    );
}

#[test]
fn client_builder_error_and_pool_reuse_and_eviction() {
    let err = http_guard::build_client_from_builder(Client::builder().user_agent("\r\n"), "Mem0")
        .expect_err("invalid user agent must fail client build");
    assert!(err.contains("Mem0 HTTP client build failed"), "{err}");

    let _https = http_guard::pooled_client(false, Duration::from_secs(5), "Mem0")
        .expect("https pooled client");
    let _loopback = http_guard::pooled_client(true, Duration::from_secs(5), "Mem0")
        .expect("loopback pooled client");

    let cache = Mutex::new(HashMap::new());
    let builds = AtomicUsize::new(0);
    let make = || {
        builds.fetch_add(1, Ordering::SeqCst);
        Client::builder().build().map_err(|e| e.to_string())
    };
    let _c1 = http_guard::pooled_client_in(&cache, (true, 2000), 1, make).expect("first build");
    let _c2 = http_guard::pooled_client_in(&cache, (true, 2000), 1, make).expect("cache hit");
    assert_eq!(builds.load(Ordering::SeqCst), 1, "client should be reused");

    let _c3 = http_guard::pooled_client_in(&cache, (false, 3000), 1, make).expect("evict+insert");
    assert_eq!(
        builds.load(Ordering::SeqCst),
        2,
        "distinct key should build"
    );
    assert_eq!(
        cache.lock().expect("cache lock").len(),
        1,
        "cache must stay bounded at max_entries"
    );

    let build_err =
        http_guard::pooled_client_in(&cache, (true, 9999), 2, || Err("boom".to_string()))
            .expect_err("builder error must propagate");
    assert_eq!(build_err, "boom");
}

struct FailingReader;

impl io::Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken stream"))
    }
}

#[test]
fn bounded_reader_enforces_declared_and_streamed_limits() {
    let ok = http_guard::read_bounded_reader(&b"1234"[..], Some(4), 4, "Mem0", "response")
        .expect("exact boundary should succeed");
    assert_eq!(ok, b"1234");

    let declared_err = http_guard::read_bounded_reader(&b"x"[..], Some(5), 4, "Mem0", "response")
        .expect_err("oversized Content-Length must fail closed");
    assert!(
        declared_err.contains("exceeded maximum size of 4 bytes"),
        "{declared_err}"
    );

    let streamed_err = http_guard::read_bounded_reader(&b"12345"[..], None, 4, "Mem0", "response")
        .expect_err("oversized streamed body must fail closed");
    assert!(
        streamed_err.contains("exceeded maximum size of 4 bytes"),
        "{streamed_err}"
    );

    let io_err = http_guard::read_bounded_reader(FailingReader, None, 16, "Mem0", "response")
        .expect_err("reader error must propagate");
    assert!(io_err.contains("failed to read response body"), "{io_err}");
}

#[test]
fn error_body_limit_never_exposes_a_partial_key() {
    let key = "synthetic-boundary-key";
    let padding = "x".repeat(http_guard::MAX_ERROR_BODY_BYTES - key.len() + 1);
    let body = format!("{padding}{key}");
    let error = http_guard::read_bounded_error_reader(
        body.as_bytes(),
        http_guard::MAX_ERROR_BODY_BYTES,
        Some(key),
    );
    assert!(!error.contains("synthetic-boundary"));
    assert!(error.contains("...[truncated]"));
    let interrupted = std::io::Read::chain(&b"synthetic-boundary"[..], FailingReader);
    assert_eq!(
        http_guard::read_bounded_error_reader(interrupted, 256, Some(key)),
        "[incomplete response]"
    );
}

#[test]
fn parse_preview_never_exposes_a_partial_key() {
    let key = "synthetic-boundary-key";
    let body = format!("{}{key}", "x".repeat(512 - key.len() + 1));
    let error = http_guard::parse_json_body(body.as_bytes(), "Mem0", false, Some(key))
        .expect_err("invalid JSON");
    assert!(!error.contains("synthetic-boundary"));
    assert!(error.contains("response parse error"));
}

#[test]
fn memory_json_rejects_invalid_utf8_before_decoding() {
    let bytes = b"{\"content\":\"caf\xff\",\"key\":\"test-key\"}";
    let error = http_guard::parse_json_body(bytes, "RetainDB", false, Some("test-key"))
        .expect_err("invalid UTF-8 must not alter stored memory");
    assert!(error.contains("parse error"), "{error}");
    assert!(!error.contains("test-key"), "{error}");
}

#[test]
fn memory_responses_allow_four_mib_for_json_and_64_kib_for_errors() {
    assert_eq!(http_guard::MAX_JSON_RESPONSE_BYTES, 4 * 1024 * 1024);
    assert_eq!(http_guard::MAX_ERROR_BODY_BYTES, 64 * 1024);
}

#[test]
fn redaction_preserves_separators_and_complete_bodies_at_the_limit() {
    let body = "é BeArEr abc,X-API-key:\t  def; Bearer ";
    assert_eq!(
        http_guard::read_bounded_error_reader(body.as_bytes(), body.len(), Some("abc")),
        "é BeArEr [REDACTED],X-API-key:\t  [REDACTED]; Bearer [REDACTED]"
    );
}

#[test]
fn error_reader_redaction_and_utf8_preview_truncation() {
    let secret = "top-secret-key-42";
    let echoed =
        format!("denied Authorization: Bearer {secret} and X-API-Key: {secret} raw={secret}");
    let redacted = http_guard::read_bounded_error_reader(echoed.as_bytes(), 256, Some(secret));
    assert!(!redacted.contains(secret), "secret leaked: {redacted}");
    assert!(redacted.contains("Bearer [REDACTED]"), "{redacted}");
    assert!(redacted.contains("X-API-Key: [REDACTED]"), "{redacted}");

    let bearer_prefixed = format!("Bearer {secret}");
    let raw_redacted =
        http_guard::redact_credentials(&format!("echo {secret}"), Some(&bearer_prefixed));
    assert_eq!(raw_redacted, "echo [REDACTED]");

    let truncated = http_guard::read_bounded_error_reader(&b"abcdef"[..], 3, None);
    assert_eq!(truncated, "abc...[truncated]");

    assert_eq!(http_guard::truncate_utf8_preview("short", 10), "short");
    let multibyte = "é".repeat(10);
    let preview = http_guard::truncate_utf8_preview(&multibyte, 5);
    assert_eq!(preview, "éé...[truncated]");

    let empty = http_guard::parse_json_body(b"  ", "Mem0", true, None)
        .expect("empty body allowed as object");
    assert_eq!(empty, json!({}));

    let bad = format!("bad json with {secret}");
    let parse_err = http_guard::parse_json_body(bad.as_bytes(), "Mem0", false, Some(secret))
        .expect_err("invalid JSON must fail");
    assert!(
        !parse_err.contains(secret),
        "secret leaked in parse error: {parse_err}"
    );
    assert!(parse_err.contains("[REDACTED]"), "{parse_err}");
}
