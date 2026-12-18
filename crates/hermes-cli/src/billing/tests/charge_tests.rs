use super::*;
use crate::auth::save_nous_auth_state;
use crate::test_env_lock;
use serde_json::json;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::net::TcpListener;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const STATIC_ACK_CASES: &[(u16, &str, bool)] = &[
    (202, r#"{"chargeId":"fixture-charge"}"#, true),
    (202, r#"{"charge_id":"fixture-charge"}"#, true),
    (
        202,
        r#"{"chargeId":"fixture-charge","charge_id":"fixture-charge"}"#,
        true,
    ),
    (202, r#"{"detail":"provider-only-acknowledgement"}"#, false),
    (202, r#"{"chargeId":" "}"#, false),
    (202, r#"{"chargeId":42}"#, false),
    (
        202,
        r#"{"chargeId":"fixture-charge","chargeId":"fixture-charge"}"#,
        false,
    ),
    (
        202,
        r#"{"chargeId":"fixture-charge","charge_id":"other"}"#,
        false,
    ),
    (
        202,
        r#"{"chargeId":null,"charge_id":"fixture-charge"}"#,
        false,
    ),
    (
        202,
        r#"{"chargeId":"fixture-charge","charge_id":null}"#,
        false,
    ),
    (202, "{", false),
    (202, r#"["fixture-charge","fixture-charge"]"#, false),
    (202, r#"{"chargeId":"."}"#, false),
    (202, r#"{"chargeId":".."}"#, false),
    (202, r#"{"chargeId":"--"}"#, false),
    (202, r#"{"chargeId":"before\u0000after"}"#, false),
    (202, r#"{"chargeId":"before\u001bafter"}"#, false),
    (202, r#"{"chargeId":"two parts"}"#, false),
    (202, r#"{"chargeId":"two/segments"}"#, false),
    (202, r#"{"chargeId":"two%2Fsegments"}"#, false),
    (202, r#"{"chargeId":"before?after#fragment"}"#, false),
    (200, r#"{"chargeId":"fixture-charge"}"#, false),
    (408, r#"{"message":"provider-only-acknowledgement"}"#, false),
    (429, r#"{"message":"provider-only-acknowledgement"}"#, false),
    (503, r#"{"message":"provider-only-acknowledgement"}"#, false),
];

fn acknowledgement_cases(
    bounded: &str,
    oversized: &str,
    oversized_id: &str,
) -> Vec<(u16, String, bool)> {
    let mut cases: Vec<(u16, String, bool)> = STATIC_ACK_CASES
        .iter()
        .map(|&(status, body, ok)| (status, body.to_string(), ok))
        .collect();
    cases.push((202, bounded.to_string(), true));
    cases.push((202, oversized.to_string(), false));
    cases.push((202, oversized_id.to_string(), false));
    cases
}

async fn assert_charge_ack_case(
    server: &MockServer,
    index: usize,
    status: u16,
    body: &str,
    accepted: bool,
) {
    let key = format!("fixture-Key_{index}:step");
    Mock::given(method("POST"))
        .and(path("/api/billing/charge"))
        .and(header("idempotency-key", key.as_str()))
        .and(header("authorization", "Bearer access"))
        .and(body_json(json!({"amountUsd": 50.0})))
        .respond_with(
            ResponseTemplate::new(status).set_body_raw(body.as_bytes(), "application/json"),
        )
        .expect(1)
        .mount(server)
        .await;
    let key_arg = format!("--idempotency-key={key}");
    let result = if index.is_multiple_of(2) {
        handle_billing_args(&["charge".into(), "50".into(), "--confirm".into(), key_arg]).await
    } else {
        handle_billing_slash_args(&["charge", "50", "--confirm", &key_arg]).await
    };
    if accepted {
        let out = result.expect("documented acknowledgement must succeed");
        assert!(out.contains("charge_id: fixture-charge"));
        assert!(out.contains("hermes billing charge-status fixture-charge"));
    } else {
        let err = result
            .expect_err("non-conforming acknowledgement must fail")
            .to_string();
        assert!(err.contains("could not be confirmed") && err.contains(&key));
        assert!(!err.contains("provider-only-acknowledgement"));
    }
}

async fn start_saved_portal(token: String) -> (MockServer, PortalEnv) {
    let server = MockServer::start().await;
    let env = set_portal_env(Some(&server.uri()));
    save_nous_auth_state(&sample_state(token, server.uri())).expect("save state");
    (server, env)
}

#[tokio::test]
async fn charge_submission_requires_a_single_verified_acknowledgement() {
    let _guard = test_env_lock::lock_async().await;
    let (server, _env) = start_saved_portal("access".into()).await;

    let mut bounded = r#"{"chargeId":"fixture-charge"}"#.to_string();
    bounded.extend(std::iter::repeat_n(' ', 64 * 1024 - bounded.len()));
    let oversized = format!("{bounded} ");
    let oversized_id = json!({ "chargeId": "x".repeat(1025) }).to_string();
    for (index, (status, body, accepted)) in
        acknowledgement_cases(&bounded, &oversized, &oversized_id)
            .into_iter()
            .enumerate()
    {
        assert_charge_ack_case(&server, index, status, &body, accepted).await;
    }
    Mock::given(method("GET"))
        .and(path("/api/billing/charge/fixture-charge"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "status": "pending" })))
        .expect(1)
        .mount(&server)
        .await;
    let status = handle_billing_args(&["charge-status".into(), "fixture-charge".into()])
        .await
        .expect("charge status");
    assert!(status.contains("pending"));
}

#[tokio::test]
async fn charge_submission_keeps_the_original_destination_and_key() {
    let _guard = test_env_lock::lock_async().await;
    let (server, _env) = start_saved_portal("access".into()).await;
    let other = MockServer::start().await;
    Mock::given(path(CHARGE_PATH))
        .respond_with(
            ResponseTemplate::new(202).set_body_json(json!({ "chargeId": "fixture-charge" })),
        )
        .expect(0)
        .mount(&other)
        .await;
    Mock::given(method("POST"))
        .and(path(CHARGE_PATH))
        .and(header("idempotency-key", "fixture-key"))
        .respond_with(
            ResponseTemplate::new(307)
                .insert_header("Location", format!("{}{CHARGE_PATH}", other.uri())),
        )
        .expect(1)
        .mount(&server)
        .await;
    let err =
        handle_billing_slash_args(&["charge", "50", "--confirm", "--idempotency-key=fixture-key"])
            .await
            .expect_err("redirected charge must report uncertain outcome")
            .to_string();
    assert!(err.contains("could not be confirmed") && err.contains("fixture-key"));
    assert_eq!(server.received_requests().await.expect("requests").len(), 1);
}

#[tokio::test]
async fn charge_submission_rejects_invalid_portal_components_and_keys() {
    let _guard = test_env_lock::lock_async().await;
    let (server, _env) = start_saved_portal("access".into()).await;

    for component in ["?attempt=1", "#example"] {
        let _portal = test_env_lock::EnvGuard::capture(&["HERMES_PORTAL_BASE_URL"]);
        std::env::set_var(
            "HERMES_PORTAL_BASE_URL",
            format!("{}{component}", server.uri()),
        );
        let err = handle_billing_slash_args(&[
            "charge",
            "50",
            "--confirm",
            "--idempotency-key=fixture-key",
        ])
        .await
        .expect_err("invalid base URL must fail")
        .to_string();
        assert!(err.contains("valid base URL"));
    }
    for key in [
        " fixture-key",
        "fixture-key ",
        "fixture-\tkey",
        "fixture-\u{00e9}",
    ] {
        let arg = format!("--idempotency-key={key}");
        let cli = handle_billing_args(&[
            "charge".into(),
            "50".into(),
            "--confirm".into(),
            arg.clone(),
        ])
        .await;
        let slash = handle_billing_slash_args(&["charge", "50", "--confirm", &arg]).await;
        for outcome in [cli, slash] {
            assert!(outcome
                .expect_err("bad key must fail")
                .to_string()
                .contains("printable ASCII"));
        }
    }
    assert!(server
        .received_requests()
        .await
        .expect("requests")
        .is_empty());
}

async fn read_and_drop_charge_request(listener: TcpListener) {
    let (stream, _) = listener.accept().await.expect("accept charge request");
    let mut request = BufReader::new(stream);
    let mut line = String::new();
    request.read_line(&mut line).await.expect("request line");
    assert_eq!(line, "POST /api/billing/charge HTTP/1.1\r\n");
    let mut original_key = false;
    loop {
        line.clear();
        assert!(request.read_line(&mut line).await.expect("request header") > 0);
        if line == "\r\n" {
            break;
        }
        if let Some((_, value)) = line
            .split_once(':')
            .filter(|(name, _)| name.eq_ignore_ascii_case("idempotency-key"))
        {
            original_key = value.trim() == "fixture-Recovery_09";
        }
    }
    const EXPECTED_BODY: &[u8] = br#"{"amountUsd":50.0}"#;
    let mut body = [0; EXPECTED_BODY.len()];
    request.read_exact(&mut body).await.expect("charge body");
    assert_eq!(&body, EXPECTED_BODY);
    assert!(original_key, "delivered request must keep original key");
}

#[tokio::test]
async fn charge_submission_disconnect_after_delivery_preserves_recovery_key() {
    let _guard = test_env_lock::lock_async().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listen");
    let portal = format!("http://{}", listener.local_addr().expect("local address"));
    let _env = set_portal_env(Some(&portal));
    save_nous_auth_state(&sample_state("access".into(), portal)).expect("save state");

    let receive = tokio::spawn(tokio::time::timeout(
        Duration::from_secs(5),
        read_and_drop_charge_request(listener),
    ));
    let err = handle_billing_args(&[
        "charge".into(),
        "50".into(),
        "--confirm".into(),
        "--idempotency-key=fixture-Recovery_09".into(),
    ])
    .await
    .expect_err("disconnected submission must report uncertain outcome")
    .to_string();
    assert!(receive.await.expect("join").is_ok());
    assert!(err.contains("could not be confirmed"));
    assert!(err.contains("Could not reach Nous Portal"));
    assert!(err.contains("Idempotency key: fixture-Recovery_09"));
    assert!(!err.contains("Billing charge submitted"));
}

async fn mount_auto_reload_mocks(server: &MockServer) {
    for (threshold, response) in [
        (
            20.0,
            ResponseTemplate::new(200)
                .set_body_json(json!({"processorDetail": "provider-only-update-fixture"})),
        ),
        (25.0, ResponseTemplate::new(204)),
        (26.0, ResponseTemplate::new(200).set_body_string(" \n\t")),
        (
            30.0,
            ResponseTemplate::new(200).set_body_string("provider-only-invalid-fixture"),
        ),
        (
            31.0,
            ResponseTemplate::new(200)
                .set_body_raw(b"{\"unknown\":\"\xff\"}".to_vec(), "application/json"),
        ),
        (
            35.0,
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "8")
                .set_body_json(json!({"error": "rate_limited"})),
        ),
    ] {
        Mock::given(method("PATCH"))
            .and(path("/api/billing/auto-top-up"))
            .and(header("authorization", "Bearer access"))
            .and(body_json(
                json!({"enabled": true, "threshold": threshold, "topUpAmount": 50.0}),
            ))
            .respond_with(response)
            .expect(1)
            .mount(server)
            .await;
    }
}

#[tokio::test]
async fn auto_reload_acknowledges_a_confirmed_update_without_provider_details() {
    let _guard = test_env_lock::lock_async().await;
    let (server, _env) = start_saved_portal("access".into()).await;
    mount_auto_reload_mocks(&server).await;

    let ok_runs = [
        handle_billing_args(&[
            "auto-reload".into(),
            "20".into(),
            "50".into(),
            "--confirm".into(),
        ])
        .await,
        handle_billing_slash_args(&["auto-reload", "25", "50", "--confirm"]).await,
        handle_billing_slash_args(&["auto-reload", "26", "50", "--confirm"]).await,
    ];
    for output in ok_runs {
        let text = output.expect("confirmed auto-reload update");
        let body = text
            .strip_prefix("Billing auto-reload updated\n")
            .expect("update heading");
        assert_eq!(
            serde_json::from_str::<Value>(body).expect("json"),
            json!({"ok": true})
        );
    }
    for threshold in ["30", "31"] {
        let err = handle_billing_slash_args(&["auto-reload", threshold, "50", "--confirm"])
            .await
            .expect_err("invalid body must fail")
            .to_string();
        assert!(err.contains("Auto-reload update could not be confirmed."));
        assert!(!err.contains("provider-only-invalid-fixture"));
    }
    let rate_err = handle_billing_slash_args(&["auto-reload", "35", "50", "--confirm"])
        .await
        .expect_err("429 must fail")
        .to_string();
    assert!(rate_err.contains("Retry after 8s."));
}

#[tokio::test]
async fn handle_charge_reports_unconfirmed_when_response_lacks_charge_id() {
    let _guard = test_env_lock::lock_async().await;
    let (server, _env) = start_saved_portal(scoped_jwt(json!(BILLING_MANAGE_SCOPE))).await;
    Mock::given(method("POST"))
        .and(path("/api/billing/charge"))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({})))
        .mount(&server)
        .await;

    let err = handle_billing_args(&[
        "charge".into(),
        "50".into(),
        "--confirm".into(),
        "--idempotency-key=key-missing-id".into(),
    ])
    .await
    .expect_err("missing charge id must fail");
    assert!(err
        .to_string()
        .contains("Billing charge submission could not be confirmed."));
}
