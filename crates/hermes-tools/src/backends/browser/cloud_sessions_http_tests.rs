use super::http_guard_tests::{raw_http_reply, spawn_counting_sink, spawn_raw_http_server};
use super::*;

fn bb_backend(base_url: &str) -> BrowserbaseBrowserBackend {
    let mut cfg = BrowserbaseConfig::new("bb-key".into(), "proj".into());
    cfg.base_url = base_url.to_string();
    BrowserbaseBrowserBackend::new(cfg)
}

fn bu_backend(base_url: &str) -> BrowserUseBrowserBackend {
    BrowserUseBrowserBackend::new(BrowserUseConfig {
        api_key: "bu-key".into(),
        base_url: base_url.to_string(),
        managed_mode: false,
        task_id: "t".into(),
    })
}

fn fc_backend(base_url: &str) -> FirecrawlBrowserBackend {
    FirecrawlBrowserBackend::new(FirecrawlBrowserConfig {
        api_key: "fc-key".into(),
        base_url: base_url.to_string(),
        ttl_secs: 60,
        task_id: "t".into(),
    })
}

fn assert_blocked<T: std::fmt::Debug>(res: Result<T, ToolError>, label: &str) {
    let err = res.expect_err(label).to_string();
    assert!(err.contains("blocked"), "{label}: {err}");
}

#[tokio::test]
async fn cloud_session_backends_reject_untrusted_base_urls_before_network() {
    let user = "bb_user";
    let pass = "bb_pass";
    let userinfo_url = format!("https://{user}:{pass}@api.browserbase.com");
    let valid = bb_backend("http://127.0.0.1:9");
    let client = valid.client.as_ref().unwrap();
    for bad in [
        "http://api.browserbase.com",
        "ftp://127.0.0.1:9",
        &userinfo_url,
    ] {
        let bb = bb_backend(bad);
        assert_blocked(bb.create_session().await, "bb create");
        assert_blocked(
            BrowserbaseBrowserBackend::request_close(client, &bb.config, "s1").await,
            "bb close",
        );

        let bu = bu_backend(bad);
        assert_blocked(bu.create_session().await, "bu create");
        assert_blocked(
            BrowserUseBrowserBackend::request_close(client, &bu.config, "s1").await,
            "bu close",
        );

        let fc = fc_backend(bad);
        assert_blocked(fc.create_session().await, "fc create");
        assert_blocked(
            FirecrawlBrowserBackend::request_close(client, &fc.config, "s1").await,
            "fc close",
        );
    }
}

#[tokio::test]
async fn cloud_session_backends_block_redirects_without_leaking_credentials() {
    let (sink_addr, sink) = spawn_counting_sink().await;
    let redirect = raw_http_reply(
        "302 Found",
        &format!("Location: http://{sink_addr}/steal\r\n"),
        b"redirected",
    );
    let (addr, server) = spawn_raw_http_server(vec![
        redirect.clone(),
        redirect.clone(),
        redirect.clone(),
        redirect,
    ])
    .await;
    let base = format!("http://{addr}");

    let bb = bb_backend(&base);
    let bb_err = bb.create_session().await.expect_err("bb 302 rejected");
    assert!(bb_err.to_string().contains("302"), "{bb_err}");

    let bu = bu_backend(&base);
    let bu_err = bu.create_session().await.expect_err("bu 302 rejected");
    assert!(bu_err.to_string().contains("302"), "{bu_err}");

    let fc = fc_backend(&base);
    let fc_err = fc.create_session().await.expect_err("fc 302 rejected");
    assert!(fc_err.to_string().contains("302"), "{fc_err}");

    let closed =
        BrowserbaseBrowserBackend::request_close(bb.client.as_ref().unwrap(), &bb.config, "s1")
            .await
            .expect("302 close returns false");
    assert!(!closed);

    assert_eq!(server.await.expect("server join"), 4);
    assert_eq!(
        sink.await.expect("sink join"),
        0,
        "redirect target must never be hit"
    );
}

#[tokio::test]
async fn cloud_sessions_cap_oversized_json_and_error_bodies_and_pin_localhost() {
    let big_err = vec![b'e'; http_guard::MAX_ERROR_BODY_BYTES + 256];
    let oversize_header = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        http_guard::MAX_JSON_RESPONSE_BYTES + 1
    )
    .into_bytes();
    let ok_json = br#"{"id":"bb_local","connectUrl":"ws://127.0.0.1:9/devtools/browser/a"}"#;
    let (addr, server) = spawn_raw_http_server(vec![
        raw_http_reply("500 Internal Server Error", "", &big_err),
        oversize_header,
        raw_http_reply("200 OK", "Content-Type: application/json\r\n", ok_json),
    ])
    .await;

    let backend = bb_backend(&format!("http://localhost:{}", addr.port()));

    let err_500 = backend
        .create_session()
        .await
        .expect_err("oversized 500 error")
        .to_string();
    assert!(err_500.contains("...[truncated]"), "{err_500}");

    let err_oom = backend
        .create_session()
        .await
        .expect_err("oversized 200 JSON rejected")
        .to_string();
    assert!(err_oom.contains("exceeded"), "{err_oom}");

    let session = backend
        .create_session()
        .await
        .expect("localhost pinned loopback succeeds");
    assert_eq!(session.bb_session_id, "bb_local");
    assert_eq!(server.await.expect("server join"), 3);
}
