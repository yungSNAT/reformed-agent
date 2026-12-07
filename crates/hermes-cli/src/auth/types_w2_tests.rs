use super::*;
use serde_json::json;

#[test]
fn codex_device_code_options_default_opens_browser_with_short_timeout() {
    let options = CodexDeviceCodeOptions::default();
    assert!(options.open_browser);
    assert_eq!(options.timeout_seconds, 15.0);
}

#[test]
fn nous_runtime_api_key_is_none_for_blank_access_token() {
    let state: NousAuthState = serde_json::from_value(json!({
        "portal_base_url": DEFAULT_NOUS_PORTAL_URL,
        "inference_base_url": DEFAULT_NOUS_INFERENCE_URL,
        "client_id": DEFAULT_NOUS_CLIENT_ID,
        "token_type": "Bearer",
        "access_token": "   ",
        "agent_key": " ",
        "obtained_at": "2026-01-01T00:00:00Z"
    }))
    .expect("nous state");
    assert_eq!(state.runtime_api_key(), None);
}

#[test]
fn codex_token_expires_in_accepts_null_blank_and_rejects_bool() {
    let null: CodexTokenResponse =
        serde_json::from_value(json!({"expires_in": null})).expect("null");
    assert_eq!(null.expires_in, None);

    let blank: CodexTokenResponse =
        serde_json::from_value(json!({"expires_in": "  "})).expect("blank");
    assert_eq!(blank.expires_in, None);

    let numeric: CodexTokenResponse =
        serde_json::from_value(json!({"expires_in": " 3600 "})).expect("numeric string");
    assert_eq!(numeric.expires_in, Some(3600));

    let err = serde_json::from_value::<CodexTokenResponse>(json!({"expires_in": true}))
        .expect_err("bool expires_in");
    assert!(
        err.to_string()
            .contains("expected integer or numeric string, got true"),
        "{err}"
    );
}
