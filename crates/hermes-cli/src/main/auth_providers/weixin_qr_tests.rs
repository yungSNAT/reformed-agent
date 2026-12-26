// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::net::TcpListener;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::*;

fn assert_weixin_file_owner_only(saved_path: &std::path::Path) {
    assert!(saved_path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(saved_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "weixin account file mode {mode:o}");
        let dir_mode = std::fs::metadata(saved_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "weixin account dir mode {dir_mode:o}");
    }
}

#[test]
fn weixin_account_id_confines_to_single_filename_and_writes_owner_only() {
    if !crate::isolated_test_profile::enter(
        "weixin_qr_tests::weixin_account_id_confines_to_single_filename_and_writes_owner_only",
    ) {
        return;
    }

    for bad in [
        "",
        "../victim",
        "sub/acct",
        "sub\\acct",
        ".hidden",
        "acct.",
        "a..b",
        "acct name",
        "CON",
        "nul.json",
        "COM1",
        "lpt9",
        &"a".repeat(129),
    ] {
        assert!(weixin_account_file_path(bad).is_err(), "accepted {bad:?}");
        assert!(load_persisted_weixin_token(bad).is_none());
        assert!(save_persisted_weixin_account(bad, "tok-secret-canary", None, None).is_err());
    }

    save_persisted_weixin_account(
        "wxid_safe@bot-1.ok",
        "weixin-token-canary",
        Some("https://ilinkai.weixin.qq.com"),
        Some("u-1"),
    )
    .unwrap();
    let saved_path = weixin_account_file_path("wxid_safe@bot-1.ok").unwrap();
    assert_weixin_file_owner_only(&saved_path);
    assert_eq!(
        load_persisted_weixin_token("wxid_safe@bot-1.ok").as_deref(),
        Some("weixin-token-canary")
    );
}

#[test]
fn weixin_allowlist_validates_redirect_host_and_confirmed_baseurl() {
    let prod =
        hermes_cli::auth_http::validate_http_url("https://ilinkai.weixin.qq.com", false).unwrap();
    assert_eq!(
        validate_weixin_redirect_host("sz.ilinkai.weixin.qq.com", &prod)
            .unwrap()
            .as_str(),
        "https://sz.ilinkai.weixin.qq.com/"
    );
    assert_eq!(
        validate_weixin_redirect_host("ilinkai.weixin.qq.com", &prod)
            .unwrap()
            .as_str(),
        "https://ilinkai.weixin.qq.com/"
    );
    for bad_host in [
        "",
        " ilinkai.weixin.qq.com",
        "evil.example",
        "weixin.qq.com.evil.example",
        "127.0.0.1:8443",
        "ilinkai.weixin.qq.com/path",
    ] {
        assert!(
            validate_weixin_redirect_host(bad_host, &prod).is_err(),
            "accepted {bad_host:?}"
        );
    }
    assert_eq!(
        validate_weixin_confirmed_baseurl("https://gz.weixin.qq.com/api/", &prod).unwrap(),
        "https://gz.weixin.qq.com/api"
    );
    for bad_base in [
        "http://ilinkai.weixin.qq.com",
        "http://127.0.0.1:8080",
        "https://evil.example/api",
        "https://ilinkai.weixin.qq.com?x=1",
    ] {
        assert!(
            validate_weixin_confirmed_baseurl(bad_base, &prod).is_err(),
            "accepted {bad_base:?}"
        );
    }
}

#[test]
fn weixin_loopback_origin_requires_exact_match_without_test_override() {
    let loop_base =
        hermes_cli::auth_http::validate_http_url("http://127.0.0.1:8101", false).unwrap();
    assert!(validate_weixin_redirect_host("127.0.0.1:8101", &loop_base).is_ok());
    assert!(validate_weixin_redirect_host("127.0.0.1:8102", &loop_base).is_err());
    assert!(validate_weixin_confirmed_baseurl("http://127.0.0.1:8102/api", &loop_base).is_err());
}

async fn mount_weixin_start_mock(origin_srv: &MockServer) {
    let starts = Arc::new(AtomicUsize::new(0));
    let origin_uri = origin_srv.uri();
    Mock::given(method("GET"))
        .and(path("/start"))
        .and(query_param("bot_type", "3"))
        .respond_with(move |_: &Request| {
            let qr = if starts.fetch_add(1, Ordering::SeqCst) == 0 {
                "qr-1"
            } else {
                "qr-2"
            };
            ResponseTemplate::new(200).set_body_json(json!({
                "qrcode": qr,
                "qrcode_img_content": format!("{origin_uri}/img/{qr}")
            }))
        })
        .expect(2)
        .mount(origin_srv)
        .await;
}

async fn mount_weixin_transition_mocks(origin_srv: &MockServer, redir_srv: &MockServer) {
    mount_weixin_start_mock(origin_srv).await;
    let origin_polls = Arc::new(AtomicUsize::new(0));
    let redir_host = redir_srv.address().to_string();
    let confirm_base = origin_srv.uri();
    Mock::given(method("GET"))
        .and(path("/poll"))
        .respond_with(move |req: &Request| {
            let qr = req
                .url
                .query_pairs()
                .find(|(k, _)| k == "qrcode")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            if qr == "qr-1" {
                match origin_polls.fetch_add(1, Ordering::SeqCst) {
                    0 => ResponseTemplate::new(503).set_body_string("transient-canary"),
                    1 => ResponseTemplate::new(200).set_body_json(json!({"status": "wait"})),
                    2 => ResponseTemplate::new(200).set_body_json(json!({"status": "scaned"})),
                    _ => ResponseTemplate::new(200).set_body_json(json!({
                        "status": "scaned_but_redirect",
                        "redirect_host": redir_host
                    })),
                }
            } else {
                assert_eq!(qr, "qr-2");
                ResponseTemplate::new(200).set_body_json(json!({
                    "status": "confirmed",
                    "ilink_bot_id": "wxid_confirmed-1",
                    "bot_token": "wx-token-ok",
                    "baseurl": confirm_base,
                    "ilink_user_id": "u-42"
                }))
            }
        })
        .expect(5)
        .mount(origin_srv)
        .await;
}

#[tokio::test]
async fn weixin_qr_redirects_resets_origin_on_expired_refresh_and_confirms() {
    let origin_srv = MockServer::start().await;
    let redir_srv = MockServer::start().await;
    mount_weixin_transition_mocks(&origin_srv, &redir_srv).await;
    Mock::given(method("GET"))
        .and(path("/poll"))
        .and(query_param("qrcode", "qr-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "expired"})))
        .expect(1)
        .mount(&redir_srv)
        .await;

    let redir_ep = hermes_cli::auth_http::validate_http_url(&redir_srv.uri(), false).unwrap();
    let out = TEST_WEIXIN_REDIRECT_ORIGIN
        .scope(
            Some(redir_ep),
            weixin_qr_login_flow_with_policy(
                &origin_srv.uri(),
                "start",
                "poll",
                Duration::from_millis(10),
                Duration::from_secs(10),
                &weixin_default_http_policy(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        out,
        (
            "wxid_confirmed-1".to_string(),
            "wx-token-ok".to_string(),
            origin_srv.uri(),
            "u-42".to_string()
        )
    );
    origin_srv.verify().await;
    redir_srv.verify().await;
}

#[tokio::test]
async fn weixin_qr_keeps_polling_when_a_redirect_names_no_host() {
    for unnamed in [
        json!({"status": "scaned_but_redirect"}),
        json!({"status": "scaned_but_redirect", "redirect_host": null}),
        json!({"status": "scaned_but_redirect", "redirect_host": ""}),
        json!({"status": "scaned_but_redirect", "redirect_host": "  "}),
    ] {
        let srv = MockServer::start().await;
        let confirmed = json!({"status": "confirmed", "ilink_bot_id": "ok", "bot_token": "t"});
        for (route, body, times) in [
            ("/s", json!({"qrcode": "qr-1"}), 1),
            ("/p", unnamed, 1),
            ("/p", confirmed, 1),
        ] {
            Mock::given(method("GET"))
                .and(path(route))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .up_to_n_times(times)
                .expect(times)
                .mount(&srv)
                .await;
        }
        let interval = Duration::from_millis(5);
        let limit = Duration::from_secs(5);
        let (account, _, base, _) =
            weixin_qr_login_flow_with_timing(&srv.uri(), "s", "p", None, interval, limit)
                .await
                .unwrap();
        assert_eq!((account, base), ("ok".to_string(), srv.uri()));
        srv.verify().await;
    }
}

async fn assert_weixin_poll_stops_immediately(resp: ResponseTemplate) {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/s"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"qrcode": "qr-1"})))
        .expect(1)
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/p"))
        .respond_with(resp)
        .expect(1)
        .mount(&srv)
        .await;
    let err = weixin_qr_login_flow_with_timing(
        &srv.uri(),
        "s",
        "p",
        None,
        Duration::from_millis(5),
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert!(!err.to_string().contains("canary"), "leaked in {err}");
    srv.verify().await;
}

#[tokio::test]
async fn weixin_qr_stops_immediately_on_permanent_poll_errors_and_redirects() {
    let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_url = format!("http://{}", trap.local_addr().unwrap());

    for (base, poll, ttl) in [
        ("http://example.com", "p", Duration::from_secs(5)),
        ("http://127.0.0.1:9", "../p", Duration::from_secs(5)),
        ("http://127.0.0.1:9", "p", Duration::MAX),
    ] {
        assert!(
            weixin_qr_login_flow_with_timing(base, "s", poll, None, Duration::ZERO, ttl)
                .await
                .is_err()
        );
    }
    let cases = [
        ResponseTemplate::new(307).insert_header("location", format!("{trap_url}/steal")),
        ResponseTemplate::new(403).set_body_string("wx-403-secret-canary"),
        ResponseTemplate::new(200).set_body_string("{bad-json-canary"),
        ResponseTemplate::new(200)
            .set_body_json(json!({"status": "scaned_but_redirect", "redirect_host": "evil.example"})),
        ResponseTemplate::new(200).set_body_json(json!({
            "status": "scaned_but_redirect",
            "redirect_host": trap.local_addr().unwrap().to_string()
        })),
        ResponseTemplate::new(200).set_body_json(json!({})),
        ResponseTemplate::new(200).set_body_json(json!({"status": ""})),
        ResponseTemplate::new(200).set_body_json(json!({"status": 99})),
        ResponseTemplate::new(200).set_body_json(json!({"status": "bogus_canary"})),
        ResponseTemplate::new(200)
            .set_body_json(json!({"status": "confirmed", "ilink_bot_id": "../pwn", "bot_token": "t"})),
        ResponseTemplate::new(200).set_body_json(json!({
            "status": "confirmed", "ilink_bot_id": "ok", "bot_token": "t", "baseurl": "https://evil.example"
        })),
        ResponseTemplate::new(200)
            .set_body_json(json!({"status": "confirmed", "ilink_bot_id": "", "bot_token": "t"})),
        ResponseTemplate::new(200)
            .set_body_json(json!({"status": "confirmed", "ilink_bot_id": "ok", "bot_token": "bad\ntok"})),
    ];
    for resp in cases {
        assert_weixin_poll_stops_immediately(resp).await;
    }
    assert!(tokio::time::timeout(Duration::from_millis(50), trap.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn weixin_qr_rejects_untrusted_display_url_and_url_like_fallback_qrcodes() {
    let srv = MockServer::start().await;
    for (route, body, expected) in [
        (
            "bad-img",
            json!({"qrcode": "qr-1", "qrcode_img_content": "https://evil.example/phish"}),
            "untrusted display URL",
        ),
        (
            "url-qr-initial",
            json!({"qrcode": "https://evil.example/phish"}),
            "untrusted fallback qrcode",
        ),
        (
            "url-qr-empty-img",
            json!({"qrcode": "https://evil.example/phish", "qrcode_img_content": ""}),
            "untrusted fallback qrcode",
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/{route}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&srv)
            .await;
        let err = weixin_qr_login_flow_with_timing(
            &srv.uri(),
            route,
            "p",
            None,
            Duration::ZERO,
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains(expected), "got {err}");
    }
    srv.verify().await;
}

#[tokio::test]
async fn weixin_qr_rejects_refreshed_url_like_fallback_qrcode() {
    let srv = MockServer::start().await;
    let starts = Arc::new(AtomicUsize::new(0));
    Mock::given(method("GET"))
        .and(path("/refresh-start"))
        .respond_with(move |_: &Request| {
            let body = if starts.fetch_add(1, Ordering::SeqCst) == 0 {
                json!({"qrcode": "qr-initial-ok"})
            } else {
                json!({"qrcode": "https://evil.example/refreshed-phish"})
            };
            ResponseTemplate::new(200).set_body_json(body)
        })
        .expect(2)
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/refresh-poll"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "expired"})))
        .expect(1)
        .mount(&srv)
        .await;
    let err = weixin_qr_login_flow_with_timing(
        &srv.uri(),
        "refresh-start",
        "refresh-poll",
        None,
        Duration::from_millis(5),
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("untrusted fallback qrcode"));
    srv.verify().await;
}

#[tokio::test]
async fn weixin_config_readers_preserve_malformed_whitespace_so_validation_fails() {
    let mut gw = hermes_config::GatewayConfig::default();
    let mut pc = hermes_config::PlatformConfig::default();
    pc.extra.insert(
        "base_url".to_string(),
        serde_json::json!(" https://ilinkai.weixin.qq.com\n"),
    );
    pc.extra
        .insert("qr_start_endpoint".to_string(), serde_json::json!(" start/ep "));
    gw.platforms.insert("weixin".to_string(), pc);
    let raw_base = weixin_login_base_url_from_disk(&gw);
    let (raw_start, _) = weixin_login_endpoints_from_disk(&gw);
    assert!(weixin_qr_login_flow_with_timing(
        &raw_base,
        &raw_start,
        "poll",
        None,
        Duration::ZERO,
        Duration::from_secs(5),
    )
    .await
    .is_err());
    assert!(hermes_cli::auth_http::validate_relative_path(&raw_start).is_err());
}

#[tokio::test]
async fn weixin_qr_fails_after_excess_expiry_refreshes() {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/exp-s"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"qrcode": "qr-1"})))
        .expect(4)
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/exp-p"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "expired"})))
        .expect(4)
        .mount(&srv)
        .await;
    let err = weixin_qr_login_flow_with_timing(
        &srv.uri(),
        "exp-s",
        "exp-p",
        None,
        Duration::from_millis(5),
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("expired too many times"));
    srv.verify().await;
}

#[tokio::test]
async fn weixin_fetch_transport_error_and_poll_expired_deadline_map_cleanly() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let drop_srv = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept client");
        drop(stream);
    });
    let drop_ep =
        hermes_cli::auth_http::validate_http_url(&format!("http://{addr}"), false).unwrap();
    let policy = weixin_default_http_policy();
    let deadline = hermes_cli::auth_http::compute_deadline(Duration::from_secs(5)).unwrap();
    let fetch_err = fetch_weixin_qr(&drop_ep, "start", &policy, deadline)
        .await
        .unwrap_err();
    assert!(matches!(fetch_err, AgentError::Io(_)), "got {fetch_err}");
    tokio::time::timeout(Duration::from_secs(5), drop_srv)
        .await
        .expect("accept task should finish")
        .expect("accept task should not panic");

    let state = WeixinPollState {
        initial_base: &drop_ep,
        current_base: drop_ep.clone(),
        start_ep: "start",
        qrcode_value: "qr-1".to_string(),
        refresh_count: 0,
        policy: &policy,
        deadline: tokio::time::Instant::now(),
    };
    let poll_err = send_weixin_poll(&state, "poll").await.unwrap_err();
    assert!(
        poll_err.to_string().contains("weixin qr login timed out"),
        "got {poll_err}"
    );
}
