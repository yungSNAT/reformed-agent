// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::time::Duration;

use super::*;

#[test]
fn local_catalog_aliases_do_not_change_the_auth_policy() {
    for raw in [
        "http://ollama:11434/v1",
        "http://host.docker.internal:11434/v1",
    ] {
        let local = validate_local_catalog_url(raw).unwrap();
        assert!(!local.is_loopback());
        assert_eq!(local.pinned_localhost_port(), None);
        assert!(validate_http_url(raw, false).is_err());
    }
    let raw = "http://localhost.:11434/v1";
    let local = validate_local_catalog_url(raw).unwrap();
    assert!(local.is_loopback());
    assert_eq!(local.pinned_localhost_port(), Some(11434));
    assert!(validate_http_url(raw, false).is_err());
}

#[test]
fn local_override_accepts_any_host_but_an_ipv6_link_local_address() {
    for (raw, host, loopback) in [
        ("http://gpu-box:8000/v1", "gpu-box", false),
        ("http://vllm.corp.internal/v1", "vllm.corp.internal", false),
        ("https://vllm.corp.internal/v1", "vllm.corp.internal", false),
        ("http://ollama.example:11434/v1", "ollama.example", false),
        ("http://100.101.102.103:8000/v1", "100.101.102.103", false),
        ("http://0.0.0.0:8000/v1", "0.0.0.0", false),
        ("http://0xc0a80132/v1", "192.168.1.50", false),
        ("http://[fe7f::1]:8000/v1", "[fe7f::1]", false),
        ("http://[fec0::1]:8000/v1", "[fec0::1]", false),
        ("http://localhost:8000/v1", "localhost", true),
        ("http://127.1:8000/v1", "127.0.0.1", true),
        ("http://127.0.0.2:8000/v1", "127.0.0.2", true),
        ("http://[::ffff:127.0.0.1]/v1", "[::ffff:7f00:1]", true),
    ] {
        let endpoint = validate_local_override_url(raw).unwrap();
        assert_eq!(endpoint.host_str(), host, "{raw}");
        assert_eq!(endpoint.is_loopback(), loopback, "{raw}");
    }
    for raw in [
        "http://[fe80::1]:8000/v1",
        "http://[febf::1]:8000/v1",
        "http://169.254.169.254/v1",
        "http://[::ffff:169.254.169.254]/v1",
        "http://[fd00:ec2::254]/v1",
    ] {
        assert_eq!(
            validate_local_override_url(raw).unwrap_err(),
            AuthHttpError::InvalidUrl("host not allowed for a local provider"),
            "{raw}"
        );
    }
    assert!(validate_local_catalog_url("http://box.local:11434/v1").is_ok());
    for raw in ["http://.local:11434/v1", "http://.local.:11434/v1"] {
        assert!(validate_local_catalog_url(raw).is_err(), "{raw}");
    }
    let pinned: std::net::SocketAddr = "203.0.113.10:8000".parse().unwrap();
    let base = validate_local_override_url("http://gpu-box:8000/v1")
        .unwrap()
        .with_pinned_addrs(vec![pinned]);
    let joined = join_endpoint_path(&base, "/models", &[("output_modalities", "all")]).unwrap();
    assert_eq!(joined.pinned_addrs(), &[pinned]);
}

#[test]
fn error_display_transient_and_endpoint_debug_redact_queries() {
    for (err, transient) in [
        (AuthHttpError::InvalidUrl("bad"), false),
        (AuthHttpError::InvalidHost("bad"), false),
        (AuthHttpError::InvalidPath("bad"), false),
        (AuthHttpError::InvalidText("code"), false),
        (AuthHttpError::ClientBuild, false),
        (AuthHttpError::TimedOut, true),
        (AuthHttpError::RedirectBlocked(307), false),
        (AuthHttpError::HttpStatus(403), false),
        (AuthHttpError::HttpStatus(429), true),
        (AuthHttpError::HttpStatus(503), true),
        (AuthHttpError::Transport, true),
        (AuthHttpError::BodyTooLarge(64), false),
        (AuthHttpError::InvalidJson, false),
    ] {
        assert_eq!(err.is_transient(), transient);
        assert!(!err.to_string().is_empty());
    }
    let ep = validate_http_url(
        "https://api.example.com/v1?secret=query-secret-canary",
        true,
    )
    .unwrap();
    assert!(ep.is_https() && !ep.is_loopback());
    assert_eq!(
        ep.origin_key(),
        ("https", "api.example.com".to_string(), 443)
    );
    let debug = format!("{ep:?}");
    assert!(debug.contains("api.example.com") && debug.contains("/v1"));
    assert!(!debug.contains("query-secret-canary"));
}

#[test]
fn raw_url_validation_rejects_malformed_authority_and_ports() {
    let mut with_at = String::from("https://user:pass");
    with_at.push('@');
    with_at.push_str("api.example.com/v1");
    let mut triple_at = String::from("https:///");
    triple_at.push('@');
    triple_at.push_str("api.example.com");
    let bad = [
        "",
        " https://api.example.com",
        "https://api.example.com\n",
        "https://api.example.com\\v1",
        "ftp://api.example.com",
        "HTTPS://api.example.com",
        "https:///path",
        &with_at,
        &triple_at,
        "https://127.0.0.1%2e/v1",
        "https://[::1/v1",
        "https://[::1]extra/v1",
        "https://:443/v1",
        "https://api.example.com:/v1",
        "https://api.example.com:080/v1",
        "https://api.example.com:abc/v1",
        "https://api.example.com:70000/v1",
        "https://api.example.com/v1#frag",
        "https://api.example.com/v1?x=1",
        "https://exa mple.com",
        "https://[gggg::1]/v1",
        "https://api.example.com/%2e%2e/secret",
        "https://api.example.com/v1/%2E%2E/admin",
        "https://api.example.com/a%2fb",
    ];
    for url in bad {
        assert!(validate_http_url(url, false).is_err(), "accepted {url:?}");
    }
    assert!(validate_http_url("https://api.example.com/v1?x=%20ok", true).is_ok());
}

#[test]
fn raw_validation_distinguishes_controls_spaces_and_repeated_separators() {
    assert_eq!(
        validate_http_url("", false).unwrap_err(),
        AuthHttpError::InvalidUrl("whitespace or control character")
    );
    for path in ["a\x1fb", "a//b"] {
        assert_eq!(
            validate_relative_path(path),
            Err(AuthHttpError::InvalidPath("disallowed path syntax"))
        );
    }
    assert_eq!(validate_relative_path("a b").unwrap(), "/a b");
}

#[test]
fn raw_url_validation_rejects_non_canonical_loopback_and_accepts_valid_origins() {
    for bad in [
        "http://127.1:8080/v1",
        "http://0177.0.0.1/v1",
        "http://2130706433/v1",
        "http://127.0.0.2:8080/v1",
        "http://0.0.0.0:8080/v1",
        "https://[::0:1]/v1",
        "https://[::ffff:127.0.0.1]/v1",
        "https://[::127.0.0.1]/v1",
        "https://[::]/v1",
        "https://localhost./v1",
        "https://a..b.example/v1",
        "http://example.com/v1",
    ] {
        assert!(validate_http_url(bad, false).is_err(), "accepted {bad:?}");
    }
    for good in [
        "https://API.Example.COM/v1",
        "https://[2001:db8::1]/v1",
        "http://127.0.0.1:8080/v1",
        "http://[::1]:8080/v1",
        "http://localhost:8080/v1",
    ] {
        assert!(validate_http_url(good, false).is_ok(), "rejected {good:?}");
    }
}

#[test]
fn host_path_and_join_validation_enforce_canonical_segments() {
    assert!(validate_https_host("q.qq.com").is_ok());
    assert!(validate_https_host("127.0.0.1:8443").is_ok());
    for bad in ["", " q.qq.com", "q.qq.com/x", "q.qq.com?a=1", "127.0.0.2"] {
        assert!(validate_https_host(bad).is_err(), "accepted {bad:?}");
    }
    assert_eq!(validate_relative_path("a/b").unwrap(), "/a/b");
    assert_eq!(validate_relative_path("/a/b").unwrap(), "/a/b");
    for bad in [
        "", " /a", "/", "/a//b", "/a/./b", "/a/../b", "/a?x=1", "/a#b", "http://x",
    ] {
        assert!(validate_relative_path(bad).is_err(), "accepted {bad:?}");
    }
    let base = validate_http_url("https://api.example.com/v1///", false).unwrap();
    let joined = join_endpoint_path(&base, "models", &[("output_modalities", "all")]).unwrap();
    assert_eq!(
        joined.as_str(),
        "https://api.example.com/v1/models?output_modalities=all"
    );
    assert_eq!(
        join_endpoint_path(&base, "/models", &[]).unwrap().as_str(),
        "https://api.example.com/v1/models"
    );
}

#[test]
fn display_url_and_terminal_text_validation_reject_untrusted_inputs() {
    let loop_ep = validate_http_url("http://127.0.0.1:9999", false).unwrap();
    assert!(validate_display_url("https://github.com/login/device", &["github.com"], None).is_ok());
    assert!(
        validate_display_url("https://sub.weixin.qq.com/qr", &[".weixin.qq.com"], None).is_ok()
    );
    assert!(validate_display_url(
        "http://127.0.0.1:9999/verify",
        &["github.com"],
        Some(&loop_ep),
    )
    .is_ok());
    assert!(validate_display_url(
        "https://evil.example/login",
        &["github.com", ".weixin.qq.com"],
        Some(&loop_ep),
    )
    .is_err());

    assert!(validate_terminal_text("ABCD-1234", "user_code", 16).is_ok());
    assert!(validate_terminal_text("0123456789abcdef", "user_code", 16).is_ok());
    for bad in [
        "",
        "AB CD",
        "AB\x1b[31m",
        "\u{009b}31m",
        "ABCD\u{202e}1234",
        "0123456789abcdef0",
    ] {
        assert!(
            validate_terminal_text(bad, "user_code", 16).is_err(),
            "accepted {bad:?}"
        );
    }

    // Direct boundary assertions for localhost pinning, IPv6 suffix/embedded addresses,
    // control/DEL bytes, and leading-dot allowlist matching.
    assert_eq!(
        validate_http_url("https://api.example.com", false)
            .unwrap()
            .pinned_localhost_port(),
        None
    );
    assert_eq!(
        validate_http_url("http://localhost:8080", false)
            .unwrap()
            .pinned_localhost_port(),
        Some(8080)
    );
    assert_eq!(
        validate_http_url("http://127.0.0.1:8080", false)
            .unwrap()
            .pinned_localhost_port(),
        None
    );
    assert_eq!(
        validate_http_url("http://[::1]extra", false).unwrap_err(),
        AuthHttpError::InvalidUrl("unexpected suffix after IPv6")
    );
    assert_eq!(
        validate_http_url("https://example.com/\x7f", false).unwrap_err(),
        AuthHttpError::InvalidUrl("whitespace or control character")
    );
    assert_eq!(
        validate_https_host("example.com\x7f").unwrap_err(),
        AuthHttpError::InvalidHost("malformed host")
    );
    for host in ["", " example.com", "example.com "] {
        assert_eq!(
            validate_https_host(host).unwrap_err(),
            AuthHttpError::InvalidHost("malformed host")
        );
    }
    assert_eq!(
        validate_http_url("http://[::ffff:7f00:1]/", false).unwrap_err(),
        AuthHttpError::InvalidUrl("disallowed IPv6 address")
    );
    assert_eq!(
        validate_http_url("https://[::ffff:0:0]/", false).unwrap_err(),
        AuthHttpError::InvalidUrl("disallowed IPv6 address")
    );
    assert!(!host_matches_allowlist(".github.com", &[".github.com"]));
    assert!(host_matches_allowlist("a.github.com", &[".github.com"]));
}

#[tokio::test]
async fn deadline_sleep_and_checked_length_helpers_fail_closed() {
    assert_eq!(
        compute_deadline(Duration::MAX),
        Err(AuthHttpError::TimedOut)
    );
    assert_eq!(
        compute_deadline_from(Instant::now(), Duration::MAX),
        Err(AuthHttpError::TimedOut)
    );
    assert_eq!(
        remaining_budget(Instant::now()),
        Err(AuthHttpError::TimedOut)
    );

    let budget = compute_deadline(Duration::from_secs(10)).unwrap();
    sleep_bounded(Duration::ZERO, budget).await.unwrap();
    assert_eq!(
        sleep_bounded(Duration::from_secs(10), budget).await,
        Err(AuthHttpError::TimedOut)
    );
    let short = compute_deadline(Duration::from_secs(2)).unwrap();
    sleep_bounded(Duration::from_millis(20), short)
        .await
        .unwrap();

    assert_eq!(
        checked_next_len(usize::MAX, 1, 64),
        Err(AuthHttpError::BodyTooLarge(64))
    );
    assert_eq!(
        checked_next_len(64, 1, 64),
        Err(AuthHttpError::BodyTooLarge(64))
    );
    assert_eq!(checked_next_len(63, 1, 64), Ok(64));
}
