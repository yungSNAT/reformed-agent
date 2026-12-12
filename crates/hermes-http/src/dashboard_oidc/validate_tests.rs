use std::collections::HashSet;

use axum::http::header::COOKIE;
use axum::http::{HeaderMap, HeaderValue};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::Mac;
use serde_json::{json, Value};

use super::config::parse_bool_flag;
use super::cookies::{sign_json, verify_signed_json};
use super::validate::{
    discovery_url_for_issuer, parse_allowed_origin, sanitize_return_to, validate_endpoint_url,
    validate_issuer_url, validate_override_triple, validate_provider_metadata,
};
use super::*;

pub(super) fn sample_config() -> DashboardOidcConfig {
    DashboardOidcConfig {
        issuer: "https://issuer.example".to_string(),
        client_id: "hermes-dashboard".to_string(),
        client_secret: Some("super-secret-client-canary".to_string()),
        redirect_uri: "http://127.0.0.1:8787/auth/oidc/callback".to_string(),
        scopes: vec!["openid".to_string(), "email".to_string()],
        allowed_emails: HashSet::new(),
        allowed_domains: HashSet::new(),
        allowed_endpoint_origins: HashSet::new(),
        session_ttl_seconds: 3600,
        authorization_endpoint: Some("https://issuer.example/authorize".to_string()),
        token_endpoint: Some("https://issuer.example/token".to_string()),
        jwks_uri: Some("https://issuer.example/jwks".to_string()),
        cookie_secure: false,
        session_secret: b"0123456789abcdef-session-canary".to_vec(),
    }
}

#[test]
fn signed_session_cookie_round_trips_and_checks_issuer() {
    let mut cfg = sample_config();
    let session = DashboardSessionClaims {
        sub: "user-1".to_string(),
        email: Some("user@example.com".to_string()),
        name: Some("User".to_string()),
        iss: cfg.issuer.clone(),
        exp: jiff::Timestamp::now().as_second() + 60,
    };
    let signed = sign_json(&session, cfg.session_secret());
    let mut headers = HeaderMap::new();
    headers.insert(
        COOKIE,
        HeaderValue::from_str(&format!("{SESSION_COOKIE}={signed}")).unwrap(),
    );
    assert_eq!(
        verify_session_from_headers(&headers, &cfg).unwrap().sub,
        "user-1"
    );

    cfg.issuer = "https://other-issuer.example".to_string();
    assert_eq!(
        verify_session_from_headers(&headers, &cfg).unwrap_err(),
        "session issuer mismatch"
    );
}

#[test]
fn signed_cookie_rejects_malformed_signature_body_and_payload() {
    let cfg = sample_config();
    let secret = cfg.session_secret();
    let signed = sign_json(&json!({"unexpected": true}), secret);
    let (body_b64, _) = signed.split_once('.').unwrap();
    assert_eq!(
        verify_signed_json::<DashboardSessionClaims>(&format!("{body_b64}.***"), secret)
            .unwrap_err(),
        "signed cookie signature is malformed"
    );
    assert_eq!(
        verify_signed_json::<DashboardSessionClaims>(&format!("{body_b64}.AAAA"), secret)
            .unwrap_err(),
        "signed cookie signature mismatch"
    );
    assert_eq!(
        verify_signed_json::<DashboardSessionClaims>(&signed, secret).unwrap_err(),
        "signed cookie payload invalid"
    );
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret).unwrap();
    mac.update(b"***");
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    assert_eq!(
        verify_signed_json::<Value>(&format!("***.{sig}"), secret).unwrap_err(),
        "signed cookie body is malformed"
    );
}

#[test]
fn authorization_url_and_return_to_enforce_pkce_and_reject_injections() {
    let cfg = sample_config();
    let ep = validate_endpoint_url("https://issuer.example/authorize", "authorization_endpoint")
        .unwrap();
    let nonce = Uuid::new_v4().simple().to_string();
    let url = build_authorization_url(&cfg, &ep, "state-1", &nonce, "challenge-1");
    for needle in [
        "response_type=code",
        "client_id=hermes-dashboard",
        "code_challenge=challenge-1",
        "code_challenge_method=S256",
        &format!("nonce={nonce}"),
    ] {
        assert!(url.contains(needle));
    }
    assert_eq!(sanitize_return_to(Some("/dashboard")), "/dashboard");
    assert_eq!(
        sanitize_return_to(Some("/dashboard?tab=chat")),
        "/dashboard?tab=chat"
    );
    for rejected in [
        None,
        Some(""),
        Some(" /dashboard"),
        Some("/dash board"),
        Some("https://evil.example"),
        Some("//evil.example"),
        Some("/\\evil.example"),
        Some("/path\\escape"),
        Some("/\r\nX-Inject: 1"),
        Some("/\t/evil.example"),
        Some("/\0evil"),
    ] {
        assert_eq!(sanitize_return_to(rejected), "/");
    }
}

#[test]
fn raw_url_validation_rejects_credentials_and_malformed_authority() {
    let mut with_creds = String::from("https://");
    with_creds.push_str("alice:secret");
    with_creds.push('@');
    with_creds.push_str("issuer.example");
    let mut empty_userinfo = String::from("http://");
    empty_userinfo.push('@');
    empty_userinfo.push_str("127.0.0.1");
    for cred_url in [&with_creds, &empty_userinfo] {
        assert_eq!(
            validate_issuer_url(cred_url).unwrap_err(),
            "OIDC issuer URL must not contain credentials"
        );
    }
    for invalid in [
        "",
        " https://issuer.example",
        "https://issuer.example ",
        "https://issuer.example\r\n",
        "https://issuer.example\\path",
        "http:/localhost:8080",
        "https://[::1",
        "http://[::1]extra",
        "http://[::1]:0",
        "http://[::g]:8080",
        "https://issuer.example:",
        "https://issuer.example:0",
        "https://issuer.example:0443",
        "https://issuer.example:+443",
        "https://issuer.example:99999",
    ] {
        assert_eq!(
            validate_issuer_url(invalid).unwrap_err(),
            "OIDC issuer URL is invalid"
        );
    }
}

#[test]
fn raw_url_validation_rejects_disallowed_components_and_schemes() {
    assert_eq!(
        validate_issuer_url("https://issuer.example?q=1").unwrap_err(),
        "OIDC issuer URL contains a disallowed component"
    );
    assert_eq!(
        validate_issuer_url("https://issuer.example#frag").unwrap_err(),
        "OIDC issuer URL contains a disallowed component"
    );
    assert_eq!(
        validate_endpoint_url("javascript:alert(1)", "authorization_endpoint").unwrap_err(),
        "OIDC authorization_endpoint URL is invalid"
    );
    assert_eq!(
        validate_endpoint_url("ftp://issuer.example/auth", "authorization_endpoint").unwrap_err(),
        "OIDC authorization_endpoint URL must use HTTPS or loopback HTTP"
    );
}

#[test]
fn loopback_and_discovery_path_and_allowed_origin_rules_hold() {
    for non_loopback_http in [
        "http://issuer.example",
        "http://127.1:8080",
        "http://[::ffff:127.0.0.1]:8080",
        "http://localhost.:8080",
        "http://0.0.0.0:8080",
    ] {
        assert_eq!(
            validate_issuer_url(non_loopback_http).unwrap_err(),
            "OIDC issuer URL must use HTTPS outside loopback"
        );
    }
    let ipv4 = validate_issuer_url("http://127.0.0.1").unwrap();
    assert!(ipv4.is_loopback && !ipv4.is_localhost_domain && ipv4.port == 80);
    let ipv6 = validate_issuer_url("http://[::1]:8080").unwrap();
    assert!(ipv6.is_loopback && !ipv6.is_localhost_domain && ipv6.port == 8080);
    let ipv6_default = validate_issuer_url("https://[::1]").unwrap();
    assert!(ipv6_default.is_loopback && ipv6_default.port == 443);
    let https_local = validate_issuer_url("https://localhost").unwrap();
    assert!(https_local.is_loopback && https_local.is_localhost_domain && https_local.port == 443);

    let disc = discovery_url_for_issuer("https://issuer.example/tenant///").unwrap();
    assert_eq!(
        disc.url.as_str(),
        "https://issuer.example/tenant/.well-known/openid-configuration"
    );
    assert_eq!(
        parse_allowed_origin("https://cdn.example/").unwrap(),
        "https://cdn.example"
    );
    assert_eq!(
        parse_allowed_origin("https://cdn.example/sub").unwrap_err(),
        "OIDC allowed_endpoint_origin must not contain a path"
    );
}

#[test]
fn override_triple_rejects_partial_and_https_to_http_downgrade() {
    let issuer = validate_issuer_url("https://issuer.example").unwrap();
    let empty = HashSet::new();
    assert!(validate_override_triple(&issuer, &empty, None, None, None)
        .unwrap()
        .is_none());
    let partial = validate_override_triple(
        &issuer,
        &empty,
        Some("https://issuer.example/a"),
        Some("https://issuer.example/t"),
        None,
    );
    assert!(partial.unwrap_err().contains("must specify all"));

    let allowed = HashSet::from([
        "https://auth.partner.example".to_string(),
        "http://127.0.0.1:9000".to_string(),
    ]);
    let downgrade = validate_override_triple(
        &issuer,
        &allowed,
        Some("https://auth.partner.example/a"),
        Some("http://127.0.0.1:9000/t"),
        Some("https://issuer.example/j"),
    );
    assert_eq!(
        downgrade.unwrap_err(),
        "OIDC token_endpoint URL must use HTTPS"
    );
}

#[test]
fn cross_origin_allowlist_and_exact_metadata_issuer_rules_hold() {
    let issuer = validate_issuer_url("https://issuer.example").unwrap();
    let empty = HashSet::new();
    let unapproved = validate_override_triple(
        &issuer,
        &empty,
        Some("https://auth.partner.example/a"),
        Some("https://issuer.example/t"),
        Some("https://issuer.example/j"),
    );
    assert_eq!(
        unapproved.unwrap_err(),
        "OIDC authorization_endpoint origin is not allowed"
    );

    let allowed = HashSet::from(["https://auth.partner.example".to_string()]);
    let ok = validate_override_triple(
        &issuer,
        &allowed,
        Some("https://auth.partner.example/a"),
        Some("https://auth.partner.example/t"),
        Some("https://issuer.example/j"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(ok.token.url.as_str(), "https://auth.partner.example/t");
    assert!(format!("{ok:?}").contains("ValidatedMetadata"));

    let meta = OidcProviderMetadata {
        issuer: "https://issuer.example".to_string(),
        authorization_endpoint: "https://issuer.example/a".to_string(),
        token_endpoint: "https://issuer.example/t".to_string(),
        jwks_uri: "https://issuer.example/j".to_string(),
    };
    assert_eq!(
        validate_provider_metadata(&meta, "https://issuer.example/", &empty).unwrap_err(),
        "OIDC discovery issuer mismatch"
    );
}

#[test]
fn debug_formatting_redacts_secrets_and_bool_parser_works() {
    assert_eq!(parse_bool_flag("yes"), Some(true));
    assert_eq!(parse_bool_flag("off"), Some(false));
    assert_eq!(parse_bool_flag("maybe"), None);

    let cfg_dbg = format!("{:?}", sample_config());
    assert!(!cfg_dbg.contains("super-secret-client-canary"));
    assert!(!cfg_dbg.contains("session-canary"));

    let tok_resp = OidcTokenResponse {
        id_token: "id-token-canary".into(),
        access_token: Some("access-token-canary".into()),
        token_type: Some("Bearer".into()),
        expires_in: Some(60),
        refresh_token: Some("refresh-token-canary".into()),
    };
    let tok_dbg = format!("{tok_resp:?}");
    for needle in [
        "id-token-canary",
        "access-token-canary",
        "refresh-token-canary",
    ] {
        assert!(!tok_dbg.contains(needle));
    }

    let cb = OidcCallbackParams {
        code: Some("code-canary".into()),
        state: Some("state-canary".into()),
        error: Some("err-canary".into()),
        error_description: Some("desc-canary".into()),
    };
    let cb_dbg = format!("{cb:?}");
    for needle in ["code-canary", "state-canary", "err-canary", "desc-canary"] {
        assert!(!cb_dbg.contains(needle));
    }

    let ep = validate_endpoint_url(
        "https://issuer.example/authorize?secret=ep-query-canary",
        "authorization_endpoint",
    )
    .unwrap();
    assert!(!format!("{ep:?}").contains("ep-query-canary"));
}
