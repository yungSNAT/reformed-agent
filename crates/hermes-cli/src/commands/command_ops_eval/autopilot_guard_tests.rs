use super::*;

use super::skill_resolution_sec_tests::{
    chunked_http_response, closed_loopback_base_url, raw_http_body, raw_http_declared_len,
    raw_http_header_response, spawn_raw_http_responses,
};

#[test]
fn contextlattice_url_validation_accepts_https_and_canonical_loopback() {
    for (raw, expected_loopback) in [
        ("http://127.0.0.1:8075", true),
        ("http://127.0.0.2:8075/", true),
        ("http://localhost:8075", true),
        ("http://LOCALHOST:8075", true),
        ("http://[::1]:8075", true),
        ("http://[::1]", true),
        ("https://127.0.0.1:8443", true),
        ("https://cl.example.com", false),
        ("https://cl.example.com/v1", false),
        ("https://192.0.2.1:8443", false),
        ("https://[2001:db8::1]:8443", false),
    ] {
        let validated = validate_contextlattice_base_url(raw)
            .unwrap_or_else(|e| panic!("expected valid url {raw}: {e}"));
        assert_eq!(validated.is_loopback, expected_loopback, "{raw}");
    }
    assert!(build_contextlattice_http_client(true).is_ok());
    assert!(build_contextlattice_http_client(false).is_ok());
}

#[test]
fn contextlattice_url_validation_rejects_bad_schemes_userinfo_and_aliases() {
    let cred_url = ["http://", "alice", ":", "demo", "@127.0.0.1:8075"].concat();
    let cases = [
        "",
        "http://127.0.0.1:8075\n",
        "http://127.0.0.1: 8075",
        "http://127.0.0.1\\x",
        "127.0.0.1:8075",
        "ftp://127.0.0.1:8075",
        "file:///etc/passwd",
        "http://127.0.0.1:8075?x=1",
        "http://127.0.0.1:8075#frag",
        "http:///health",
        cred_url.as_str(),
        "http://127.0.0.1%2e:8075",
        "http://[]/",
        "http://[[::1]]/",
        "http://[::1]extra",
        "http://[::1]:0",
        "http://[::1]:99999",
        "http://127.0.0.1]:8075",
        "http://127.0.0.1:0",
        "http://127.0.0.1:abc",
        "http://:8075",
        "http://example.com:8075",
        "http://169.254.169.254",
        "https://[not-ipv6]",
        "http://0177.0.0.1:8075",
        "http://2130706433:8075",
        "http://127.1:8075",
        "http://[::ffff:127.0.0.1]:8075",
        "http://[0:0:0:0:0:0:0:1]:8075",
        "http://localhost.:8075",
        "http://sub.localhost:8075",
        "https://127.1:8443",
    ];
    for raw in cases {
        assert!(
            validate_contextlattice_base_url(raw).is_err(),
            "expected rejected url: {raw}"
        );
    }
}

async fn assert_preflight_warnings(base: &str, health_needle: &str, search_needle: &str) {
    let sec = run_contextlattice_preflight_for_url(base).await;
    assert_eq!(sec["ok"], false);
    let payload = parse_contextlattice_payload(&sec).expect("preflight payload");
    let warnings = payload["warnings"].as_array().expect("warnings");
    assert!(warnings[0].as_str().expect("w0").contains(health_needle));
    assert!(warnings[1].as_str().expect("w1").contains(search_needle));
}

#[tokio::test]
async fn contextlattice_preflight_blocks_redirects_and_rejected_urls() {
    let redir_body = br#"{"ok":true}"#;
    let headers = format!(
        "Location: http://169.254.169.254/meta\r\nContent-Length: {}\r\n",
        redir_body.len()
    );
    let redir = raw_http_header_response("302 Found", &headers, redir_body);
    let (base, task) = spawn_raw_http_responses(vec![redir.clone(), redir]).await;
    assert_preflight_warnings(
        &base,
        "health_request_failed: HTTP status 302",
        "search_request_failed: HTTP status 302",
    )
    .await;
    task.await.expect("redir task");

    let cred_url = ["http://", "alice", ":", "demo-token", "@127.0.0.1:8075"].concat();
    let rejected = run_contextlattice_preflight_for_url(&cred_url).await;
    assert_eq!(rejected["ok"], false);
    assert_eq!(rejected["exit_code"], -1);
    assert!(!rejected.to_string().contains("demo-token"));
}

#[tokio::test]
async fn contextlattice_preflight_enforces_one_mib_json_cap() {
    let big_cl = raw_http_declared_len("200 OK", CONTEXTLATTICE_PREFLIGHT_MAX_JSON_BYTES + 1, b"");
    let big_chunk = vec![b'a'; 64 * 1024];
    let big_chunks = vec![big_chunk.as_slice(); 17];
    let big_chunked = chunked_http_response("200 OK", &big_chunks);
    let (base, task) = spawn_raw_http_responses(vec![big_cl, big_chunked]).await;
    assert_preflight_warnings(
        &base,
        "health_json_parse_failed: response exceeded maximum size",
        "search_json_parse_failed: response exceeded maximum size",
    )
    .await;
    task.await.expect("cap task");
}

#[tokio::test]
async fn contextlattice_preflight_covers_healthy_invalid_json_and_client_err() {
    let health_ok = br#"{"ok":true,"telemetry":{"queueDepth":4}}"#;
    let search_ok =
        br#"{"degraded":false,"retrieval_debug":{"route_owner_class":"rust"},"result_state":"hit"}"#;
    let responses = vec![
        raw_http_body("200 OK", health_ok),
        raw_http_body("200 OK", search_ok),
        raw_http_body("200 OK", b"bad"),
        raw_http_body("200 OK", b"bad"),
    ];
    let (base, task) = spawn_raw_http_responses(responses).await;
    {
        let _lock = crate::test_env_lock::lock_async().await;
        let _guard = crate::test_env_lock::EnvGuard::capture(&[
            "CONTEXTLATTICE_ORCHESTRATOR_URL",
            "CONTEXTLATTICE_URL",
        ]);
        std::env::set_var("CONTEXTLATTICE_ORCHESTRATOR_URL", &base);
        let ok_sec = contextlattice_preflight_section().await;
        assert_eq!(
            (ok_sec["ok"].as_bool(), ok_sec["exit_code"].as_i64()),
            (Some(true), Some(0))
        );
        assert_eq!(contextlattice_preflight_section().await["ok"], false);
        let err = contextlattice_preflight_section_with_client::<&str>(Err("sim err")).await;
        assert!(err["stderr_tail"]
            .as_str()
            .expect("stderr")
            .contains("sim err"));
    }
    let closed = closed_loopback_base_url().await;
    assert_eq!(
        run_contextlattice_preflight_for_url(&closed).await["ok"],
        false
    );
    task.await.expect("healthy mock task");
}

#[tokio::test]
async fn autopilot_probe_scrubs_secrets_and_caps_streams() {
    let dir = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .expect("join")
        .expect("tempdir");
    {
        let _lock = crate::test_env_lock::lock_async().await;
        let _guard = crate::test_env_lock::EnvGuard::capture(&[
            "HERMES_TEST_PROBE_API_KEY",
            "HERMES_TEST_PROBE_KEEP",
        ]);
        std::env::set_var("HERMES_TEST_PROBE_API_KEY", "probe-secret");
        std::env::set_var("HERMES_TEST_PROBE_KEEP", "probe-kept");
        let report = run_autopilot_probe_command_with_timeout(
            "printf 'K=%s S=%s' \"$HERMES_TEST_PROBE_KEEP\" \"$HERMES_TEST_PROBE_API_KEY\"",
            dir.path(),
            200,
            Duration::from_secs(10),
        )
        .await;
        let out = report["stdout_tail"].as_str().expect("stdout");
        assert!(
            report["ok"] == true && out.contains("K=probe-kept") && !out.contains("probe-secret")
        );
    }
    let capped = run_guarded_autopilot_probe_command(
        "printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaTAIL_OK'",
        dir.path(),
        32,
        Duration::from_secs(10),
        16,
    )
    .await;
    let tail = capped["stdout_tail"].as_str().expect("capped stdout");
    assert!(capped["ok"] == true && tail.ends_with("TAIL_OK") && tail.len() <= 16);
}

#[tokio::test]
async fn autopilot_probe_reports_spawn_error_and_timeout() {
    let dir = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .expect("join")
        .expect("tempdir");
    let missing_dir = dir.path().join("nonexistent-probe-dir");
    let spawn_err = run_autopilot_probe_command_with_timeout(
        "echo hi",
        &missing_dir,
        100,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(spawn_err["exit_code"], -1);
    assert!(spawn_err["stderr_tail"]
        .as_str()
        .expect("spawn stderr")
        .starts_with("spawn failed:"));

    let timed_out = run_autopilot_probe_command_with_timeout(
        "sleep 3",
        dir.path(),
        100,
        Duration::from_millis(80),
    )
    .await;
    assert_eq!(timed_out["exit_code"], -1);
    assert!(timed_out["stderr_tail"]
        .as_str()
        .expect("timeout stderr")
        .contains("timed out after"));
    #[cfg(windows)]
    assert_eq!(
        resolve_autopilot_bash_from_path(None),
        PathBuf::from("bash")
    );
}

#[test]
fn subprocess_env_scrubber_strips_secrets_and_preserves_toolchain() {
    let secrets = [
        "OPENAI_API_KEY",
        "openai_api_key",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_ACCESS_KEY_ID",
        "GITHUB_TOKEN",
        "HERMES_GATEWAY_TOKEN",
        "HERMES_AUTH_COOKIE",
        "CUSTOM_WEBHOOK_SECRET",
        "NPM_TOKEN",
    ];
    let mut vars: Vec<(&str, &str)> = vec![("PATH", "/usr/bin"), ("CARGO_HOME", "/tmp/cargo")];
    vars.extend(secrets.iter().map(|&k| (k, "demo-val")));
    let scrubbed = scrubbed_subprocess_env_from(vars);
    assert!(scrubbed.contains_key("CARGO_HOME"));
    assert!(secrets.iter().all(|k| !scrubbed.contains_key(*k)));
}

#[tokio::test]
async fn bounded_stream_reader_supports_head_tail_none_and_io_error() {
    let head = read_bounded_async_stream(&b"abcdefghijkl"[..], 5, StreamCaptureMode::Head)
        .await
        .expect("head");
    assert_eq!(
        (head.bytes.as_slice(), head.truncated),
        (&b"abcde"[..], true)
    );
    let ok = read_bounded_async_stream(&b"abc"[..], 5, StreamCaptureMode::Head)
        .await
        .expect("ok");
    assert_eq!((ok.bytes.as_slice(), ok.truncated), (&b"abc"[..], false));
    let tail = read_bounded_async_stream(&b"0123456789"[..], 4, StreamCaptureMode::Tail)
        .await
        .expect("tail");
    assert_eq!(
        (tail.bytes.as_slice(), tail.truncated),
        (&b"6789"[..], true)
    );
    let mut buf = b"abcd".to_vec();
    let mut trunc = false;
    append_bounded_stream_chunk(&mut buf, b"efg", 5, StreamCaptureMode::Tail, &mut trunc);
    assert_eq!((buf.as_slice(), trunc), (&b"cdefg"[..], true));
    let none = read_optional_bounded_stream::<&[u8]>(None, 16, StreamCaptureMode::Head)
        .await
        .expect("none");
    assert!(none.bytes.is_empty() && !none.truncated);
    struct FailRead;
    impl tokio::io::AsyncRead for FailRead {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Err(std::io::Error::other("broken")))
        }
    }
    assert!(
        read_bounded_async_stream(FailRead, 16, StreamCaptureMode::Head)
            .await
            .is_err()
    );
}
