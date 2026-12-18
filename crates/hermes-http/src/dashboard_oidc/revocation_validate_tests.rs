//! Unit tests for RFC 7009 OIDC revocation metadata, URL, form, and error validation.

use std::collections::HashSet;

use serde_json::{json, Value};

use super::super::validate::{
    build_revocation_form, extract_oauth_error_code, validate_provider_metadata,
    validate_revocation_endpoint_url, RevocationRequest,
};
use super::super::OidcProviderMetadata;

fn metadata_with_revocation(issuer: &str, revocation: Option<String>) -> OidcProviderMetadata {
    OidcProviderMetadata {
        issuer: issuer.to_string(),
        authorization_endpoint: format!("{issuer}/authorize"),
        token_endpoint: format!("{issuer}/token"),
        jwks_uri: format!("{issuer}/jwks"),
        revocation_endpoint: revocation,
    }
}

fn sample_req<'a>() -> RevocationRequest<'a> {
    RevocationRequest {
        token: "tok-1",
        token_type_hint: Some("refresh_token"),
        client_id: "dash-client",
        client_secret: None,
    }
}

#[test]
fn revocation_metadata_serde_handles_omitted_null_and_present_values() {
    let empty = HashSet::new();
    let base = json!({
        "issuer": "https://issuer.example",
        "authorization_endpoint": "https://issuer.example/a",
        "token_endpoint": "https://issuer.example/t",
        "jwks_uri": "https://issuer.example/j"
    });
    let omitted: OidcProviderMetadata =
        serde_json::from_value(base.clone()).expect("omitted revocation deserializes");
    assert!(omitted.revocation_endpoint.is_none());
    assert!(format!("{omitted:?}").contains("revocation_endpoint: None"));
    assert!(serde_json::to_value(&omitted)
        .expect("metadata serializes")
        .get("revocation_endpoint")
        .is_none());
    assert!(
        validate_provider_metadata(&omitted, "https://issuer.example", &empty)
            .expect("metadata without revocation validates")
            .revocation
            .is_none()
    );
    let mut with_null = base;
    with_null["revocation_endpoint"] = Value::Null;
    let null_meta: OidcProviderMetadata =
        serde_json::from_value(with_null).expect("null revocation deserializes");
    assert!(null_meta.revocation_endpoint.is_none());
}

#[test]
fn revocation_metadata_enforces_origin_allowlist_and_https_downgrade() {
    let empty = HashSet::new();
    let mut meta = metadata_with_revocation(
        "https://issuer.example",
        Some("https://issuer.example/revoke?tenant=demo".into()),
    );
    let validated = validate_provider_metadata(&meta, "https://issuer.example", &empty)
        .expect("same-origin HTTPS revocation validates");
    assert_eq!(
        validated
            .revocation
            .as_ref()
            .expect("revocation present")
            .url
            .as_str(),
        "https://issuer.example/revoke?tenant=demo"
    );
    let partner = HashSet::from(["https://partner.example".to_string()]);
    meta.revocation_endpoint = Some("https://partner.example/revoke".into());
    assert!(
        validate_provider_metadata(&meta, "https://issuer.example", &partner)
            .expect("allowlisted cross-origin revocation validates")
            .revocation
            .is_some()
    );
    assert_eq!(
        validate_provider_metadata(&meta, "https://issuer.example", &empty)
            .expect_err("unapproved cross-origin revocation rejected"),
        "OIDC revocation_endpoint origin is not allowed"
    );
    meta.revocation_endpoint = Some("http://127.0.0.1:8080/revoke".into());
    assert_eq!(
        validate_provider_metadata(&meta, "https://issuer.example", &empty)
            .expect_err("HTTPS issuer rejects loopback HTTP downgrade"),
        "OIDC revocation_endpoint URL must use HTTPS"
    );
}

#[test]
fn revocation_url_validation_rejects_blank_bad_schemes_and_credentials() {
    let creds = format!("https://{}:{}@issuer.example/revoke", "alice", "secret");
    for (raw, expected) in [
        ("", "OIDC revocation_endpoint URL is invalid"),
        ("   ", "OIDC revocation_endpoint URL is invalid"),
        (
            "http://remote.example/revoke",
            "OIDC revocation_endpoint URL must use HTTPS outside loopback",
        ),
        (
            "file:///etc/passwd",
            "OIDC revocation_endpoint URL must use HTTPS or loopback HTTP",
        ),
        (
            "ftp://issuer.example/revoke",
            "OIDC revocation_endpoint URL must use HTTPS or loopback HTTP",
        ),
        (
            creds.as_str(),
            "OIDC revocation_endpoint URL must not contain credentials",
        ),
    ] {
        assert_eq!(
            validate_revocation_endpoint_url(raw).expect_err("bad revocation URL rejected"),
            expected,
            "case={raw:?}"
        );
    }
}

#[test]
fn revocation_url_validation_enforces_canonical_loopback_hosts() {
    for alias in [
        "http://127.1/revoke",
        "http://[::ffff:127.0.0.1]/revoke",
        "http://localhost./revoke",
    ] {
        assert_eq!(
            validate_revocation_endpoint_url(alias).expect_err("loopback alias rejected"),
            "OIDC revocation_endpoint URL is invalid",
            "case={alias:?}"
        );
    }
    for ok in [
        "http://127.0.0.1:8080/revoke",
        "http://[::1]:8080/revoke",
        "http://localhost:8080/revoke",
    ] {
        assert!(
            validate_revocation_endpoint_url(ok)
                .expect("canonical loopback revocation validates")
                .is_loopback
        );
    }
}

#[test]
fn revocation_url_validation_rejects_control_chars_fragments_and_reserved_queries() {
    let reserved = "OIDC revocation_endpoint URL contains a reserved query parameter";
    for (raw, expected) in [
        (
            "https://issuer.example/revoke\r\n",
            "OIDC revocation_endpoint URL is invalid",
        ),
        (
            "https://issuer.example/revoke\\x",
            "OIDC revocation_endpoint URL is invalid",
        ),
        (
            "https://issuer.example/revoke#frag",
            "OIDC revocation_endpoint URL contains a disallowed component",
        ),
        ("https://issuer.example/revoke?token=evil", reserved),
        ("https://issuer.example/revoke?%74oken=evil", reserved),
        (
            "https://issuer.example/revoke?token_type_hint=access_token",
            reserved,
        ),
        ("https://issuer.example/revoke?client_id=evil", reserved),
        ("https://issuer.example/revoke?client_secret=evil", reserved),
    ] {
        assert_eq!(
            validate_revocation_endpoint_url(raw).expect_err("smuggled revocation URL rejected"),
            expected,
            "case={raw:?}"
        );
    }
}

#[test]
fn revocation_form_builder_validates_required_and_optional_fields() {
    let blank_token = RevocationRequest {
        token: " \t ",
        ..sample_req()
    };
    assert_eq!(
        build_revocation_form(&blank_token).expect_err("blank token rejected"),
        "OIDC revocation token is required"
    );
    let blank_client = RevocationRequest {
        client_id: "   ",
        ..sample_req()
    };
    assert_eq!(
        build_revocation_form(&blank_client).expect_err("blank client_id rejected"),
        "OIDC revocation client_id is required"
    );
    let minimal = RevocationRequest {
        token_type_hint: Some("   "),
        ..sample_req()
    };
    assert_eq!(
        build_revocation_form(&minimal).expect("minimal revocation form builds"),
        vec![("token", "tok-1"), ("client_id", "dash-client")]
    );
    let full = RevocationRequest {
        token: "tok-2",
        token_type_hint: Some(" refresh_token "),
        client_id: "dash-client",
        client_secret: Some("sec-2"),
    };
    assert_eq!(
        build_revocation_form(&full).expect("full revocation form builds"),
        vec![
            ("token", "tok-2"),
            ("client_id", "dash-client"),
            ("token_type_hint", "refresh_token"),
            ("client_secret", "sec-2"),
        ]
    );
}

#[test]
fn oauth_error_code_extractor_enforces_ascii_charset_and_length() {
    let max_code = "a".repeat(64);
    let over_code = "a".repeat(65);
    assert_eq!(
        extract_oauth_error_code(format!("{{\"error\":\"{max_code}\"}}").as_bytes()).as_deref(),
        Some(max_code.as_str())
    );
    assert_eq!(
        extract_oauth_error_code(b"{\"error\":\"invalid-client_1\"}").as_deref(),
        Some("invalid-client_1")
    );
    for rejected in [
        format!("{{\"error\":\"{over_code}\"}}").into_bytes(),
        b"{\"error\":\"\"}".to_vec(),
        b"{\"error\":\"bad\\ncode\"}".to_vec(),
        b"{\"error\":\"bad code\"}".to_vec(),
        b"{\"error\":123}".to_vec(),
        b"{\"detail\":\"secret\"}".to_vec(),
        b"not-json".to_vec(),
    ] {
        assert_eq!(extract_oauth_error_code(&rejected), None);
    }
}
