use super::*;
use crate::auth::{save_nous_auth_state, DEFAULT_NOUS_CLIENT_ID, DEFAULT_NOUS_INFERENCE_URL};
use crate::test_env_lock;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::json;
use std::time::Duration;
use tempfile::tempdir;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod charge_tests;
mod http_guard_tests;

pub(super) struct PortalEnv {
    _env: test_env_lock::EnvGuard,
    _tmp: tempfile::TempDir,
}

pub(super) fn set_portal_env(portal: Option<&str>) -> PortalEnv {
    let env = test_env_lock::EnvGuard::capture(&[
        "NO_PROXY",
        "HERMES_HOME",
        "HOME",
        "HERMES_AUTH_FILE",
        "HERMES_NOUS_OAUTH_FILE",
        "HERMES_PORTAL_BASE_URL",
        "NOUS_PORTAL_BASE_URL",
    ]);
    let tmp = tempdir().expect("tempdir");
    std::env::set_var("NO_PROXY", "127.0.0.1");
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::set_var("HOME", tmp.path());
    std::env::set_var("HERMES_AUTH_FILE", tmp.path().join("auth.json"));
    std::env::set_var("HERMES_NOUS_OAUTH_FILE", tmp.path().join("nous_oauth.json"));
    match portal {
        Some(url) => std::env::set_var("HERMES_PORTAL_BASE_URL", url),
        None => std::env::remove_var("HERMES_PORTAL_BASE_URL"),
    }
    std::env::remove_var("NOUS_PORTAL_BASE_URL");
    PortalEnv {
        _env: env,
        _tmp: tmp,
    }
}

pub(super) fn sample_state(access_token: String, portal_base_url: String) -> NousAuthState {
    NousAuthState {
        portal_base_url,
        inference_base_url: DEFAULT_NOUS_INFERENCE_URL.to_string(),
        client_id: DEFAULT_NOUS_CLIENT_ID.to_string(),
        scope: Some(DEFAULT_NOUS_SCOPE.to_string()),
        token_type: "Bearer".to_string(),
        access_token,
        refresh_token: Some("refresh".to_string()),
        obtained_at: "2026-06-25T00:00:00Z".to_string(),
        obtained_at_trusted: false,
        expires_at: None,
        expires_in: Some(900),
        agent_key: None,
        agent_key_id: None,
        agent_key_expires_at: None,
        agent_key_expires_in: None,
        agent_key_reused: None,
        agent_key_obtained_at: None,
    }
}

pub(super) fn scoped_jwt(scope: Value) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let payload = URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&json!({"scope": scope})).expect("serialize jwt scope payload"));
    format!("{header}.{payload}.sig")
}

#[test]
fn money_parse_and_format_matches_terminal_contract() {
    assert_eq!(parse_money_str("142.5").as_deref(), Some("142.5"));
    assert_eq!(format_money("142.5"), "$142.50");
    assert_eq!(format_money("100"), "$100");
    assert_eq!(format_money("0.01"), "$0.01");
    assert_eq!(format_money("1.239"), "$1.24");
    assert!(parse_money_str("12x").is_none());
}

#[test]
fn billing_state_parses_payload_and_renders_overview() {
    let state = billing_state_from_payload(
        &json!({
            "org": {"id": "org1", "slug": "acme", "name": "Acme", "role": "OWNER"},
            "balanceUsd": "142.5",
            "cliBillingEnabled": true,
            "chargePresets": ["100", "250"],
            "bounds": {"minUsd": "10", "maxUsd": "10000"},
            "card": {"brand": "visa", "last4": "4242"},
            "monthlyCap": {"limitUsd": "1000", "spentThisMonthUsd": "180", "isDefaultCeiling": true},
            "autoReload": {"enabled": true, "thresholdUsd": "20", "reloadToUsd": "100"},
            "portalUrl": "/billing?topup=open"
        }),
        "https://portal.example/billing?topup=open".to_string(),
    );
    assert!(state.can_charge());
    assert_eq!(state.balance_usd.as_deref(), Some("142.5"));
    assert_eq!(state.charge_presets, vec!["100", "250"]);
    let rendered = render_billing_state(&state);
    assert!(rendered.contains("Nous billing"));
    assert!(rendered.contains("$142.50"));
    assert!(rendered.contains("$180 of $1000 used"));
    assert!(rendered.contains("18%"));
    assert!(rendered.contains("Charge bounds: $10 - $10000"));
    assert!(rendered.contains("Charge presets: $100, $250"));
    assert!(rendered.contains("Manage on portal:"));
}

#[test]
fn scope_detection_is_tokenized_not_substring() {
    assert!(nous_token_has_billing_scope(
        Some("inference:invoke billing:manage"),
        None
    ));
    assert!(!nous_token_has_billing_scope(
        Some("inference:invoke notbilling:manage"),
        None
    ));
    let token = scoped_jwt(json!(["profile", BILLING_MANAGE_SCOPE]));
    assert!(nous_token_has_billing_scope(None, Some(&token)));
}

#[test]
fn charge_status_displays_only_documented_settlement_fields() {
    let output = render_charge_status(&json!({
        "status": "settled",
        "amountUsd": "50.00",
        "settledAt": "2026-11-21T00:00:00Z",
        "processorDetail": "unrelated-provider-detail-fixture"
    }))
    .expect("verified settlement");
    let result: Value = serde_json::from_str(
        output
            .strip_prefix("Billing charge status\n")
            .expect("status heading"),
    )
    .expect("charge status JSON");
    assert_eq!(
        result,
        json!({
            "status": "settled",
            "amountUsd": "50.00",
            "settledAt": "2026-11-21T00:00:00Z"
        })
    );
}

#[test]
fn charge_status_preserves_known_states_and_valid_optional_values() {
    for (payload, expected) in [
        (json!({"status": "pending"}), json!({"status": "pending"})),
        (
            json!({
                "status": "settled",
                "amountUsd": 50.125,
                "settledAt": "2026-11-21T11:00:00.500+11:00"
            }),
            json!({
                "status": "settled",
                "amountUsd": 50.125,
                "settledAt": "2026-11-21T11:00:00.500+11:00"
            }),
        ),
        (
            json!({"status": "failed", "reason": "authentication_required", "settledAt": null}),
            json!({"status": "failed", "reason": "authentication_required", "settledAt": null}),
        ),
        (
            json!({"status": "failed", "reason": "provider-only-detail"}),
            json!({"status": "failed"}),
        ),
    ] {
        let output = render_charge_status(&payload).expect("verified charge status");
        let rendered: Value = serde_json::from_str(
            output
                .strip_prefix("Billing charge status\n")
                .expect("status heading"),
        )
        .expect("charge status JSON");
        assert_eq!(rendered, expected);
    }
}

#[test]
fn charge_status_preserves_verified_fields_when_other_details_are_invalid() {
    for (payload, expected) in [
        (
            json!({"status": "failed", "amountUsd": {"detail": "provider-only-detail"}, "reason": "card_declined"}),
            json!({"status": "failed", "reason": "card_declined"}),
        ),
        (
            json!({"status": "settled", "amountUsd": "-20.00", "settledAt": "2026-11-21T19:00:00Z"}),
            json!({"status": "settled", "settledAt": "2026-11-21T19:00:00Z"}),
        ),
        (
            json!({"status": "settled", "amountUsd": " 50.00 ", "settledAt": "2026-11-31T19:00:00Z"}),
            json!({"status": "settled", "amountUsd": "50.00"}),
        ),
        (
            json!({"status": "settled", "settledAt": "2026-11-21T19:00:00Z[provider-only-detail]"}),
            json!({"status": "settled"}),
        ),
    ] {
        let output = render_charge_status(&payload).expect("verified charge status");
        let rendered: Value = serde_json::from_str(
            output
                .strip_prefix("Billing charge status\n")
                .expect("status heading"),
        )
        .expect("charge status JSON");
        assert_eq!(rendered, expected);
    }
}

#[test]
fn charge_status_reports_an_unknown_state_without_provider_details() {
    for payload in [
        json!(null),
        json!({"status": "provider-only-detail"}),
        json!({"status": false}),
    ] {
        let err = render_charge_status(&payload)
            .expect_err("unknown charge status must fail")
            .to_string();
        assert!(err.contains("Charge status could not be verified."));
        assert!(err.contains("Check the existing charge before resubmitting."));
        assert!(!err.contains("provider-only-detail"));
    }
}

#[tokio::test]
async fn cli_and_slash_reject_charge_status_without_exposing_payload() {
    let _guard = test_env_lock::lock_async().await;
    let _env = set_portal_env(None);
    let server = MockServer::start().await;
    save_nous_auth_state(&sample_state("access".into(), server.uri())).expect("save state");
    Mock::given(method("GET"))
        .and(path("/api/billing/charge/fixture"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "provider-only-detail"
        })))
        .expect(2)
        .mount(&server)
        .await;

    let cli = handle_billing_args(&["charge-status".into(), "fixture".into()]).await;
    let slash = handle_billing_slash_args(&["charge-status", "fixture"]).await;
    for outcome in [cli, slash] {
        let err = outcome
            .expect_err("invalid status payload must fail")
            .to_string();
        assert!(err.contains("Charge status could not be verified."));
        assert!(!err.contains("provider-only-detail"));
    }
}

#[test]
fn tui_prepares_a_key_and_renders_charge_references() {
    let key = prepare_tui_charge_key("/billing charge 50 --confirm").expect("recovery key");
    assert!(Uuid::parse_str(&key).is_ok(), "recovery key must be a UUID");
    for other in [
        "/billing charge 50",
        "/billing charge 50 --yes --idempotency-key=caller-key",
        "/billing charge invalid --yes",
        "/billing auto-reload 20 50 --yes",
        "/other charge 50 --confirm",
    ] {
        assert!(prepare_tui_charge_key(other).is_none());
    }
    assert_eq!(
        render_billing_reference("fixture-charge.1"),
        "fixture-charge.1"
    );
    assert_eq!(
        render_billing_reference("example\x1b[0m\nnext"),
        r#""example\u{1b}[0m\nnext""#
    );
}

#[tokio::test]
async fn client_maps_state_and_charge_contracts() {
    let _guard = test_env_lock::lock_async().await;
    let server = MockServer::start().await;
    let _env = set_portal_env(Some(&server.uri()));
    Mock::given(method("GET"))
        .and(path("/api/billing/state"))
        .and(header("authorization", "Bearer access"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "org": {"name": "Acme", "role": "ADMIN"},
            "balanceUsd": "10",
            "cliBillingEnabled": true,
            "portalUrl": "/billing?topup=open"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/billing/charge"))
        .and(header("idempotency-key", "key-1"))
        .and(body_json(json!({"amountUsd": 50.0})))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({"chargeId": "ch_1"})))
        .mount(&server)
        .await;

    let client = NousBillingClient::from_state(&sample_state("access".into(), server.uri()))
        .expect("client");
    let state = client.get_state().await.expect("state");
    assert_eq!(
        state.portal_url.as_deref(),
        Some(format!("{}/billing?topup=open", server.uri()).as_str())
    );
    let charge = client.post_charge("50", "key-1").await.expect("charge");
    assert_eq!(charge.get("chargeId").and_then(Value::as_str), Some("ch_1"));
}

#[tokio::test]
async fn charge_status_timeout_reports_the_cause_without_the_request_url() {
    let _guard = test_env_lock::lock_async().await;
    let server = MockServer::start().await;
    let _env = set_portal_env(Some(&server.uri()));
    Mock::given(method("GET"))
        .and(path("/api/billing/charge/private-charge-fixture"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(1)))
        .mount(&server)
        .await;
    let mut client = NousBillingClient::from_state(&sample_state("access".into(), server.uri()))
        .expect("client");
    client.client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(75))
        .build()
        .expect("HTTP client");

    let error = client
        .get_charge_status("private-charge-fixture")
        .await
        .expect_err("delayed charge status must time out");
    assert_eq!(error.kind, BillingErrorKind::Network);
    let rendered = billing_error_to_agent_error(error).to_string();
    assert!(!rendered.contains(&server.uri()));
    assert!(!rendered.contains("private-charge-fixture"));
    assert!(rendered.contains("Nous Portal did not respond in time."));
}

#[tokio::test]
async fn client_maps_typed_error_envelopes() {
    let _guard = test_env_lock::lock_async().await;
    let server = MockServer::start().await;
    let _env = set_portal_env(Some(&server.uri()));
    Mock::given(method("POST"))
        .and(path("/api/billing/charge"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": "insufficient_scope",
            "message": "need scope",
            "portalUrl": "/billing"
        })))
        .mount(&server)
        .await;
    let client = NousBillingClient::from_state(&sample_state("access".into(), server.uri()))
        .expect("client");
    let err = client
        .post_charge("50", "key-1")
        .await
        .expect_err("403 scope required must fail");
    assert_eq!(err.kind, BillingErrorKind::ScopeRequired);
    assert_eq!(
        err.portal_url.as_deref(),
        Some(format!("{}/billing", server.uri()).as_str())
    );
    assert_eq!(
        billing_error_to_agent_error(err).to_string(),
        "Authentication failed: This action needs the billing:manage scope. (403) Run `hermes billing step-up` to request billing:manage."
    );
}

#[test]
fn billing_http_errors_use_fixed_diagnostics() {
    let portal = "https://portal.example";
    let direct = [
        (
            StatusCode::BAD_REQUEST,
            json!({"error": "custom_error_code"}),
            "Billing request failed. (400)",
        ),
        (
            StatusCode::UNAUTHORIZED,
            json!({"error": "session_revoked"}),
            "Your Nous Portal session was logged out. (401)",
        ),
        (
            StatusCode::CONFLICT,
            json!({"error": "idempotency_conflict"}),
            "The idempotency key belongs to another request. Check the existing charge. (409)",
        ),
    ];
    for (status, body, expected) in direct {
        assert_eq!(
            BillingError::from_response(status, body, None, portal).to_string(),
            expected
        );
    }
    let agent = [
        (StatusCode::TOO_MANY_REQUESTS, json!({}), Some(2), "Authentication failed: Nous Portal is rate limiting billing requests. (429) Retry after 2s."),
        (StatusCode::SERVICE_UNAVAILABLE, json!({"error": "stripe_unavailable"}), Some(75), "Authentication failed: The payment service is temporarily unavailable. (503) Retry after 75s."),
        (StatusCode::TOO_MANY_REQUESTS, json!({"error": "upgrade_cap_exceeded"}), Some(2), "Authentication failed: The daily limit for plan changes was reached. Try again tomorrow. (429)"),
    ];
    for (status, body, retry, expected) in agent {
        let err = BillingError::from_response(status, body, retry, portal);
        assert_eq!(billing_error_to_agent_error(err).to_string(), expected);
    }
}

#[tokio::test]
async fn handle_overview_confirm_and_extract_charge_id_contracts() {
    let _guard = test_env_lock::lock_async().await;
    let _env = set_portal_env(None);
    let out = handle_billing_args(&[]).await.expect("overview");
    assert!(out.contains("Not logged into Nous Portal"));

    save_nous_auth_state(&sample_state(
        "access".into(),
        "https://portal.example".to_string(),
    ))
    .expect("save state");
    let refused = handle_billing_args(&["charge".into(), "50".into()])
        .await
        .expect("charge");
    assert!(refused.contains("without `--confirm`"));

    assert_eq!(
        extract_confirmed_charge_id(&json!({"chargeId": "chg_1"})).expect("camelCase id"),
        "chg_1"
    );
    assert_eq!(
        extract_confirmed_charge_id(&json!({"charge_id": "chg_2"})).expect("snake_case id"),
        "chg_2"
    );
    let err = extract_confirmed_charge_id(&json!({})).expect_err("missing id must fail");
    assert!(matches!(
        &err,
        AgentError::ToolExecution(msg)
            if msg == "Billing charge submission could not be confirmed. Check the charge in Nous Portal before submitting again."
    ));
}

#[tokio::test]
async fn rejected_portal_url_is_reported_as_an_error_not_logged_out() {
    let _guard = test_env_lock::lock_async().await;
    let _env = set_portal_env(Some("http://portal.example.com"));
    save_nous_auth_state(&sample_state(
        "access".into(),
        "https://portal.example".to_string(),
    ))
    .expect("save state");

    let state = build_billing_state().await;
    let error = state.error.as_deref().expect("rejected URL is surfaced");
    assert!(error.contains("valid base URL"), "{error}");
    let rendered = render_billing_state(&state);
    assert!(rendered.contains("Last error:"), "{rendered}");
    assert!(!rendered.contains("portal.example.com"), "{rendered}");
    assert_eq!(
        state.portal_url,
        Some(fallback_portal_url(DEFAULT_PORTAL_BASE_URL))
    );
}

#[tokio::test]
async fn missing_login_reports_logged_out_without_an_error() {
    let _guard = test_env_lock::lock_async().await;
    let _env = set_portal_env(None);
    let state = build_billing_state().await;
    assert!(!state.logged_in);
    assert_eq!(state.error, None);
}
