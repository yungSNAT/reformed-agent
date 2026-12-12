use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use serde_json::{json, Value};

use super::jwt::{claim_allowed, select_jwk, verify_id_token_with_jwks_at};
use super::validate_tests::sample_config;
use super::*;

fn generate_p256_pair() -> (Vec<u8>, Value) {
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

    let pkcs8 =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .expect("generate P-256 key");
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref())
        .expect("parse P-256 key");
    let point = pair.public_key().as_ref();
    let jwk = json!({
        "kty": "EC",
        "crv": "P-256",
        "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
        "y": URL_SAFE_NO_PAD.encode(&point[33..65])
    });
    (pkcs8.as_ref().to_vec(), jwk)
}

fn generate_p384_pair() -> (Vec<u8>, Value) {
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{EcdsaKeyPair, KeyPair, ECDSA_P384_SHA384_FIXED_SIGNING};

    let pkcs8 =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &SystemRandom::new())
            .expect("generate P-384 key");
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, pkcs8.as_ref())
        .expect("parse P-384 key");
    let point = pair.public_key().as_ref();
    let jwk = json!({
        "kty": "EC",
        "crv": "P-384",
        "kid": "k384",
        "use": "sig",
        "key_ops": ["verify"],
        "alg": "ES384",
        "x": URL_SAFE_NO_PAD.encode(&point[1..49]),
        "y": URL_SAFE_NO_PAD.encode(&point[49..97])
    });
    (pkcs8.as_ref().to_vec(), jwk)
}

fn rsa_jwk(kid: &str, extra: Value) -> Value {
    let mut obj = json!({"kty": "RSA", "kid": kid, "n": "AQAB", "e": "AQAB"});
    for (k, v) in extra.as_object().unwrap() {
        obj[k] = v.clone();
    }
    obj
}

fn multi_alg_jwks() -> JwkSet {
    let (_, p256) = generate_p256_pair();
    let (_, p384) = generate_p384_pair();
    serde_json::from_value(json!({
        "keys": [
            rsa_jwk("r256", json!({"use": "sig", "key_ops": ["verify"], "alg": "RS256"})),
            rsa_jwk("r384", json!({"alg": "RS384"})),
            rsa_jwk("r512", json!({"alg": "RS512"})),
            rsa_jwk("enc", json!({"use": "enc"})),
            rsa_jwk("sign-only", json!({"key_ops": ["sign"]})),
            rsa_jwk("dup", json!({})),
            rsa_jwk("dup", json!({})),
            p384,
            json!({"kty": "EC", "crv": "P-256", "kid": "k256", "x": p256["x"], "y": p256["y"]})
        ]
    }))
    .unwrap()
}

#[test]
fn jwk_selection_accepts_matching_asymmetric_keys_and_rejects_bad_kids() {
    let jwks = multi_alg_jwks();
    assert!(select_jwk(&jwks, Some("r256"), Algorithm::RS256).is_ok());
    assert!(select_jwk(&jwks, Some("r384"), Algorithm::RS384).is_ok());
    assert!(select_jwk(&jwks, Some("r512"), Algorithm::RS512).is_ok());
    assert!(select_jwk(&jwks, Some("k256"), Algorithm::ES256).is_ok());
    assert!(select_jwk(&jwks, Some("k384"), Algorithm::ES384).is_ok());
    assert_eq!(
        select_jwk(&jwks, Some("r256"), Algorithm::HS256).unwrap_err(),
        "OIDC token uses an unsupported signing algorithm"
    );
    assert_eq!(
        select_jwk(&jwks, Some("  "), Algorithm::RS256).unwrap_err(),
        "OIDC token signing key identifier is invalid"
    );
    assert_eq!(
        select_jwk(&jwks, Some("dup"), Algorithm::RS256).unwrap_err(),
        "OIDC JWKS contains duplicate signing key identifier"
    );
    let empty_jwks: JwkSet = serde_json::from_value(json!({"keys": []})).unwrap();
    assert_eq!(
        select_jwk(&empty_jwks, None, Algorithm::ES256).unwrap_err(),
        "OIDC JWKS contains no signing keys"
    );
    let (_, p384) = generate_p384_pair();
    let single_with_kid: JwkSet = serde_json::from_value(json!({"keys": [p384]})).unwrap();
    assert_eq!(
        select_jwk(&single_with_kid, None, Algorithm::ES384).unwrap_err(),
        "OIDC token is missing required key identifier"
    );
}

#[test]
fn jwk_selection_enforces_use_key_ops_alg_and_curve_compatibility() {
    let jwks = multi_alg_jwks();
    assert_eq!(
        select_jwk(&jwks, Some("enc"), Algorithm::RS256).unwrap_err(),
        "OIDC signing key use is not signature"
    );
    assert_eq!(
        select_jwk(&jwks, Some("sign-only"), Algorithm::RS256).unwrap_err(),
        "OIDC signing key does not permit verification"
    );
    assert_eq!(
        select_jwk(&jwks, Some("r384"), Algorithm::RS256).unwrap_err(),
        "OIDC signing key algorithm mismatch"
    );
    for (kid, alg) in [
        ("k384", Algorithm::ES256),
        ("k256", Algorithm::ES384),
        ("r256", Algorithm::ES256),
    ] {
        assert_eq!(
            select_jwk(&jwks, Some(kid), alg).unwrap_err(),
            "OIDC signing key is incompatible with token algorithm"
        );
    }
}

#[test]
fn jwt_verifier_enforces_time_claims_subject_and_exact_issuer() {
    let mut cfg = sample_config();
    let (pkcs8, jwk) = generate_p256_pair();
    let jwks: JwkSet = serde_json::from_value(json!({"keys": [jwk]})).unwrap();
    let key = EncodingKey::from_ec_der(&pkcs8);
    let sign = |claims: Value| encode(&Header::new(Algorithm::ES256), &claims, &key).unwrap();
    let now = 2_000_000_000_u64;

    let valid = sign(json!({
        "iss": cfg.issuer, "sub": "user-1", "aud": cfg.client_id, "azp": cfg.client_id,
        "exp": 4_102_444_800_u64, "nbf": 1_000_000_000_u64, "iat": now + 30, "nonce": "n1"
    }));
    assert!(verify_id_token_with_jwks_at(&valid, &jwks, &cfg, Some("n1"), now).is_ok());

    let mistyped_nbf = sign(json!({
        "iss": cfg.issuer, "sub": "user-1", "aud": cfg.client_id,
        "exp": 4_102_444_800_u64, "nbf": "4102444800", "nonce": "n1"
    }));
    assert_eq!(
        verify_id_token_with_jwks(&mistyped_nbf, &jwks, &cfg, Some("n1")).unwrap_err(),
        "OIDC token rejected"
    );
    let future_iat = sign(json!({
        "iss": cfg.issuer, "sub": "user-1", "aud": cfg.client_id,
        "exp": 4_102_444_800_u64, "iat": now + 120
    }));
    assert_eq!(
        verify_id_token_with_jwks_at(&future_iat, &jwks, &cfg, None, now).unwrap_err(),
        "OIDC token issued in the future"
    );
    let blank_sub = sign(json!({
        "iss": cfg.issuer, "sub": "   ", "aud": cfg.client_id, "exp": 4_102_444_800_u64
    }));
    assert_eq!(
        verify_id_token_with_jwks_at(&blank_sub, &jwks, &cfg, None, now).unwrap_err(),
        "OIDC token subject is empty"
    );
    cfg.issuer = "https://issuer.example/".to_string();
    assert_eq!(
        verify_id_token_with_jwks_at(&valid, &jwks, &cfg, Some("n1"), now).unwrap_err(),
        "OIDC token rejected"
    );
}

#[test]
fn jwt_verifier_enforces_azp_and_rejects_malformed_headers_and_keys() {
    let cfg = sample_config();
    let (pkcs8, jwk) = generate_p256_pair();
    let jwks: JwkSet = serde_json::from_value(json!({"keys": [jwk]})).unwrap();
    let key = EncodingKey::from_ec_der(&pkcs8);
    let sign = |claims: Value| encode(&Header::new(Algorithm::ES256), &claims, &key).unwrap();
    let now = 2_000_000_000_u64;

    let single_many_aud = sign(json!({
        "iss": cfg.issuer, "sub": "user-1", "aud": [cfg.client_id], "exp": 4_102_444_800_u64
    }));
    assert!(verify_id_token_with_jwks_at(&single_many_aud, &jwks, &cfg, None, now).is_ok());

    let multi_no_azp = sign(json!({
        "iss": cfg.issuer, "sub": "user-1", "aud": ["other", cfg.client_id], "exp": 4_102_444_800_u64
    }));
    assert_eq!(
        verify_id_token_with_jwks_at(&multi_no_azp, &jwks, &cfg, None, now).unwrap_err(),
        "OIDC token authorized party required"
    );
    let bad_azp = sign(json!({
        "iss": cfg.issuer, "sub": "user-1", "aud": cfg.client_id, "azp": "wrong", "exp": 4_102_444_800_u64
    }));
    assert_eq!(
        verify_id_token_with_jwks_at(&bad_azp, &jwks, &cfg, None, now).unwrap_err(),
        "OIDC token authorized party mismatch"
    );
    assert_eq!(
        verify_id_token_with_jwks("not-a-jwt", &jwks, &cfg, None).unwrap_err(),
        "OIDC token header invalid"
    );
    let bad_jwk_set: JwkSet =
        serde_json::from_value(json!({"keys": [{"kty": "RSA", "n": "***", "e": "***"}]})).unwrap();
    let fake_rs256 = format!(
        "{}.{}.sig",
        URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256"}"#),
        URL_SAFE_NO_PAD.encode(b"{}")
    );
    assert_eq!(
        verify_id_token_with_jwks(&fake_rs256, &bad_jwk_set, &cfg, None).unwrap_err(),
        "OIDC signing key is invalid"
    );
}

#[test]
fn jwt_verifier_accepts_signed_es384_token() {
    let cfg = sample_config();
    let (p384_der, p384_jwk) = generate_p384_pair();
    let jwks384: JwkSet = serde_json::from_value(json!({"keys": [p384_jwk]})).unwrap();
    let mut h384 = Header::new(Algorithm::ES384);
    h384.kid = Some("k384".into());
    let tok384 = encode(
        &h384,
        &json!({"iss": cfg.issuer, "sub": "u384", "aud": cfg.client_id, "exp": 4_102_444_800_u64}),
        &EncodingKey::from_ec_der(&p384_der),
    )
    .unwrap();
    assert_eq!(
        verify_id_token_with_jwks(&tok384, &jwks384, &cfg, None)
            .unwrap()
            .sub,
        "u384"
    );
}

#[test]
fn allowlist_requires_verified_email_for_email_and_domain_rules() {
    let mut cfg = sample_config();
    cfg.allowed_domains.insert("example.com".to_string());
    let mut claims = DashboardIdTokenClaims {
        iss: cfg.issuer.clone(),
        sub: "user-1".to_string(),
        aud: Audience::One(cfg.client_id.clone()),
        exp: 4_102_444_800,
        iat: None,
        nbf: None,
        azp: None,
        nonce: Some("nonce".to_string()),
        email: Some("user@example.com".to_string()),
        email_verified: None,
        name: None,
    };
    assert!(!claim_allowed(&claims, &cfg));
    claims.email_verified = Some(false);
    assert!(!claim_allowed(&claims, &cfg));
    claims.email_verified = Some(true);
    assert!(claim_allowed(&claims, &cfg));
    cfg.allowed_domains.clear();
    cfg.allowed_domains.insert("other.example".to_string());
    assert!(!claim_allowed(&claims, &cfg));
    cfg.allowed_domains.clear();
    cfg.allowed_emails.insert("user@example.com".to_string());
    assert!(claim_allowed(&claims, &cfg));
    claims.email_verified = Some(false);
    assert!(!claim_allowed(&claims, &cfg));
}
