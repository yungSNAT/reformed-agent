// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

fn seal_qqbot_bytes(key_b64: &str, plaintext: &[u8]) -> String {
    let key = BASE64_STANDARD.decode(key_b64).unwrap();
    let cipher = <Aes256Gcm as aes_gcm::aead::KeyInit>::new_from_slice(&key).unwrap();
    let nonce = aes_gcm::Nonce::from_slice(&[9u8; 12]);
    let ct = cipher.encrypt(nonce, plaintext).unwrap();
    let mut out = [9u8; 12].to_vec();
    out.extend_from_slice(&ct);
    BASE64_STANDARD.encode(out)
}

#[test]
fn qqbot_host_path_task_and_utf8_decrypt_validation_fail_closed() {
    for (host, rel) in [
        (" q.qq.com", "/create"),
        ("q.qq.com/bad", "/create"),
        ("127.0.0.2:443", "/create"),
        ("q.qq.com", " /create"),
        ("q.qq.com", "/a//b"),
        ("q.qq.com", "/a/../b"),
        ("q.qq.com", "/create?x=1"),
    ] {
        assert!(
            qqbot_join_https_url(host, rel).is_err(),
            "accepted {host:?}/{rel:?}"
        );
    }
    let key = qqbot_generate_bind_key_base64();
    let bad_utf8 = seal_qqbot_bytes(&key, &[0xff, 0xfe]);
    assert!(qqbot_decrypt_secret(&bad_utf8, &key)
        .unwrap_err()
        .to_string()
        .contains("invalid utf-8"));
}

#[tokio::test]
async fn qqbot_create_blocks_307_redirect_and_invalid_task_id() {
    let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_url = format!("http://{}", trap.local_addr().unwrap());
    let server = MockServer::start().await;
    let policy = qqbot_default_http_policy();
    let deadline = hermes_cli::auth_http::compute_deadline(Duration::from_secs(10)).unwrap();

    Mock::given(method("POST"))
        .and(path("/r307"))
        .respond_with(
            ResponseTemplate::new(307).insert_header("location", format!("{trap_url}/x")),
        )
        .expect(1)
        .mount(&server)
        .await;
    let r307_ep =
        hermes_cli::auth_http::validate_http_url(&format!("{}/r307", server.uri()), false).unwrap();
    assert!(qqbot_create_bind_task(&r307_ep, "k", &policy, deadline)
        .await
        .unwrap_err()
        .to_string()
        .contains("status 307"));

    Mock::given(method("POST"))
        .and(path("/create-bad-task"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"retcode": 0, "data": {"task_id": "bad\ntask"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let bad_ep = hermes_cli::auth_http::validate_http_url(
        &format!("{}/create-bad-task", server.uri()),
        false,
    )
    .unwrap();
    assert!(qqbot_create_bind_task(&bad_ep, "k", &policy, deadline)
        .await
        .is_err());
    assert!(tokio::time::timeout(Duration::from_millis(50), trap.accept())
        .await
        .is_err());
    server.verify().await;
}

#[tokio::test]
async fn qqbot_poll_stops_immediately_on_308_redirect_with_zero_target_hits() {
    let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_url = format!("http://{}", trap.local_addr().unwrap());
    let server = MockServer::start().await;
    let policy = qqbot_default_http_policy();

    Mock::given(method("POST"))
        .and(path("/create-ok"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"retcode": 0, "data": {"task_id": "t-perm"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/poll-308"))
        .respond_with(
            ResponseTemplate::new(308).insert_header("location", format!("{trap_url}/y")),
        )
        .expect(1)
        .mount(&server)
        .await;
    let ok_ep = hermes_cli::auth_http::validate_http_url(
        &format!("{}/create-ok", server.uri()),
        false,
    )
    .unwrap();
    let p308_ep = hermes_cli::auth_http::validate_http_url(
        &format!("{}/poll-308", server.uri()),
        false,
    )
    .unwrap();
    let err =
        qqbot_qr_login_with_endpoints(&ok_ep, &p308_ep, 10, Duration::from_millis(10), &policy)
            .await
            .unwrap_err();
    assert!(err.to_string().contains("status 308"), "{err}");
    assert!(tokio::time::timeout(Duration::from_millis(50), trap.accept())
        .await
        .is_err());
    server.verify().await;
}

#[tokio::test]
async fn qqbot_create_transport_and_deadline_overflow_fail_closed() {
    let policy = qqbot_default_http_policy();
    let drop_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let drop_addr = drop_l.local_addr().unwrap();
    let drop_srv = tokio::spawn(async move {
        let (sock, _) = drop_l.accept().await.unwrap();
        drop(sock);
    });
    let drop_ep =
        hermes_cli::auth_http::validate_http_url(&format!("http://{drop_addr}/c"), false).unwrap();
    let deadline = hermes_cli::auth_http::compute_deadline(Duration::from_secs(5)).unwrap();
    assert!(matches!(
        qqbot_create_bind_task(&drop_ep, "k", &policy, deadline).await,
        Err(AgentError::Io(_))
    ));
    let _ = drop_srv.await;

    let dead = hermes_cli::auth_http::compute_deadline(Duration::ZERO).unwrap();
    assert!(matches!(
        qqbot_create_bind_task(&drop_ep, "k", &policy, dead).await,
        Err(AgentError::Timeout(_))
    ));
    assert!(matches!(
        qqbot_qr_login_with_endpoints(&drop_ep, &drop_ep, u64::MAX, Duration::ZERO, &policy)
            .await,
        Err(AgentError::Timeout(_))
    ));
}

async fn spawn_stalled_qqbot_poll(
    entered: Arc<Notify>,
    release: Arc<Notify>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 512];
        let _ = sock.read(&mut buf).await;
        entered.notify_one();
        release.notified().await;
    });
    (format!("http://{addr}/p"), srv)
}

#[tokio::test]
async fn qqbot_poll_stall_expires_on_shared_flow_deadline() {
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (stall_url, stall_srv) =
        spawn_stalled_qqbot_poll(Arc::clone(&entered), Arc::clone(&release)).await;
    let stall_ep = hermes_cli::auth_http::validate_http_url(&stall_url, false).unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/c"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"retcode": 0, "data": {"task_id": "t1"}})),
        )
        .mount(&server)
        .await;
    let c_ep =
        hermes_cli::auth_http::validate_http_url(&format!("{}/c", server.uri()), false).unwrap();
    let task = tokio::spawn(async move {
        let p = qqbot_default_http_policy();
        qqbot_qr_login_with_endpoints(&c_ep, &stall_ep, 1, Duration::from_millis(10), &p).await
    });
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap(),
        Err(AgentError::Timeout(_))
    ));
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), stall_srv)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn qqbot_poll_rejects_missing_malformed_and_unknown_status_after_one_poll() {
    let policy = qqbot_default_http_policy();
    for (body, expected) in [
        (json!({"retcode": 0}), "missing data object"),
        (json!({"retcode": 0, "data": {}}), "missing or malformed status"),
        (
            json!({"retcode": 0, "data": {"status": "bad"}}),
            "missing or malformed status",
        ),
        (json!({"retcode": 0, "data": {"status": 99}}), "unexpected status=99"),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/c"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"retcode": 0, "data": {"task_id": "t-mal"}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/p"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
        let c_ep =
            hermes_cli::auth_http::validate_http_url(&format!("{}/c", server.uri()), false)
                .unwrap();
        let p_ep =
            hermes_cli::auth_http::validate_http_url(&format!("{}/p", server.uri()), false)
                .unwrap();
        let err =
            qqbot_qr_login_with_endpoints(&c_ep, &p_ep, 5, Duration::from_millis(5), &policy)
                .await
                .unwrap_err();
        assert!(err.to_string().contains(expected), "got {err}");
        server.verify().await;
    }
}

struct QqEnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl QqEnvRestore {
    fn clear(keys: &[&'static str]) -> Self {
        let prev = keys
            .iter()
            .map(|&k| {
                let v = std::env::var_os(k);
                std::env::remove_var(k);
                (k, v)
            })
            .collect();
        Self(prev)
    }
}

impl Drop for QqEnvRestore {
    fn drop(&mut self) {
        for (k, v) in &self.0 {
            if let Some(val) = v {
                std::env::set_var(k, val);
            } else {
                std::env::remove_var(k);
            }
        }
    }
}

#[test]
fn qqbot_config_readers_preserve_malformed_whitespace_for_validation() {
    let _lock = crate::tests::env_lock();
    let vars = [
        "QQ_PORTAL_HOST",
        "QQ_ONBOARD_CREATE_PATH",
        "QQ_ONBOARD_POLL_PATH",
    ];
    let _restore = QqEnvRestore::clear(&vars);

    let mut gw = hermes_config::GatewayConfig::default();
    let mut pc = hermes_config::PlatformConfig::default();
    pc.extra
        .insert("portal_host".to_string(), json!(" q.qq.com\n"));
    pc.extra
        .insert("onboard_create_path".to_string(), json!(" /create"));
    pc.extra
        .insert("onboard_poll_path".to_string(), json!("/poll\n"));
    gw.platforms.insert("qqbot".to_string(), pc);
    let host = qqbot_portal_host_from_disk(&gw);
    let (create, poll) = qqbot_onboard_endpoints_from_disk(&gw);
    assert!(qqbot_join_https_url(&host, "/create").is_err());
    assert!(qqbot_join_https_url("q.qq.com", &create).is_err());
    assert!(qqbot_join_https_url("q.qq.com", &poll).is_err());

    std::env::set_var("QQ_PORTAL_HOST", " q.qq.com ");
    let env_host = qqbot_portal_host_from_disk(&hermes_config::GatewayConfig::default());
    assert_eq!(env_host, " q.qq.com ");
    assert!(qqbot_join_https_url(&env_host, "/create").is_err());
}

#[tokio::test]
async fn qqbot_qr_login_flow_zero_timeout_and_expired_poll_return_timeout() {
    let flow_err = qqbot_qr_login_flow("q.qq.com", "/api/create", "/api/poll", 0)
        .await
        .unwrap_err();
    assert!(matches!(flow_err, AgentError::Timeout(_)), "got {flow_err}");

    let poll_ep = hermes_cli::auth_http::validate_http_url("http://127.0.0.1:9/p", false).unwrap();
    let policy = qqbot_default_http_policy();
    let pre_err = qqbot_poll_until_settled(
        &poll_ep,
        "t-pre",
        "k",
        1,
        Duration::from_millis(50),
        &policy,
        tokio::time::Instant::now(),
    )
    .await
    .unwrap_err();
    assert!(matches!(pre_err, AgentError::Timeout(_)), "got {pre_err}");
}

#[tokio::test]
async fn qqbot_poll_sleep_bounded_expiry_returns_timeout() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/poll-wait"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"retcode": 0, "data": {"status": 0}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let poll_ep = hermes_cli::auth_http::validate_http_url(
        &format!("{}/poll-wait", server.uri()),
        false,
    )
    .unwrap();
    let policy = qqbot_default_http_policy();
    let sleep_err = qqbot_poll_until_settled(
        &poll_ep,
        "t-sleep",
        "k",
        1,
        Duration::from_secs(10),
        &policy,
        tokio::time::Instant::now() + Duration::from_secs(1),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(sleep_err, AgentError::Timeout(_)),
        "got {sleep_err}"
    );
    server.verify().await;
}
