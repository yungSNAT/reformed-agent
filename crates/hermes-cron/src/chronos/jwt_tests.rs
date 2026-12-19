//! Focused security verification tests for Chronos JWK/JWT parity.

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{
    EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING, ECDSA_P384_SHA384_FIXED_SIGNING,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use serde_json::{json, Value};

use super::jwt::{decoding_key_for_token_with_alg, verify_nas_fire_token, FIRE_PURPOSE};
use super::ChronosConfig;

fn p256_jwk_and_signer(kid: Option<&str>) -> (Value, impl Fn(Value) -> String) {
    let pkcs8 =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .expect("generate P-256 key");
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref())
        .expect("parse P-256 key");
    let point = pair.public_key().as_ref();
    let mut jwk = json!({
        "kty": "EC",
        "crv": "P-256",
        "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
        "y": URL_SAFE_NO_PAD.encode(&point[33..65]),
    });
    if let Some(kid) = kid {
        jwk["kid"] = json!(kid);
    }
    let header_kid = kid.map(str::to_string);
    let key = EncodingKey::from_ec_der(pkcs8.as_ref());
    let sign = move |claims: Value| {
        let mut header = Header::new(Algorithm::ES256);
        header.kid = header_kid.clone();
        encode(&header, &claims, &key).expect("encode ES256 token")
    };
    (jwk, sign)
}

fn p384_jwk() -> Value {
    let pkcs8 =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &SystemRandom::new())
            .expect("generate P-384 key");
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, pkcs8.as_ref())
        .expect("parse P-384 key");
    let point = pair.public_key().as_ref();
    json!({
        "kty": "EC",
        "crv": "P-384",
        "x": URL_SAFE_NO_PAD.encode(&point[1..49]),
        "y": URL_SAFE_NO_PAD.encode(&point[49..97]),
    })
}

fn valid_claims() -> Value {
    json!({
        "aud": "agent:abc",
        "iss": "https://portal.example",
        "exp": 4_102_444_800_u64,
        "purpose": FIRE_PURPOSE,
    })
}

fn config_with_jwks(jwks: String) -> ChronosConfig {
    ChronosConfig {
        provider: "chronos".to_string(),
        portal_url: "https://portal.example".to_string(),
        expected_audience: "agent:abc".to_string(),
        nas_jwks_url: jwks,
        ..ChronosConfig::default()
    }
}

#[tokio::test]
async fn rejects_enc_use_bad_key_ops_and_mismatched_alg() {
    let (base_jwk, sign) = p256_jwk_and_signer(Some("k1"));
    let token = sign(valid_claims());

    let cases = [
        ("use", json!("enc"), "use is not signature"),
        ("key_ops", json!(["sign"]), "does not permit verification"),
        (
            "key_ops",
            json!(["sign", "verify"]),
            "does not permit verification",
        ),
        ("alg", json!("RS256"), "algorithm mismatch"),
    ];
    for (field, value, expected) in cases {
        let mut bad = base_jwk.clone();
        bad[field] = value;
        let jwks = json!({ "keys": [bad] }).to_string();
        let err = verify_nas_fire_token(&token, &config_with_jwks(jwks))
            .await
            .expect_err("invalid JWK metadata must be rejected");
        assert!(err.to_string().contains(expected), "got: {err}");
    }
}

#[tokio::test]
async fn rejects_mismatched_ec_curve_for_es256() {
    let (_p256, sign) = p256_jwk_and_signer(Some("k1"));
    let mut wrong_curve = p384_jwk();
    wrong_curve["kid"] = json!("k1");
    let jwks = json!({ "keys": [wrong_curve] }).to_string();
    let err = verify_nas_fire_token(&sign(valid_claims()), &config_with_jwks(jwks))
        .await
        .expect_err("P-384 key must be rejected for ES256");
    assert!(
        err.to_string()
            .contains("incompatible with token algorithm"),
        "got: {err}"
    );
}

#[tokio::test]
async fn rejects_duplicate_blank_and_missing_kids() {
    let (jwk, sign) = p256_jwk_and_signer(Some("dup"));
    let dup_jwks = json!({ "keys": [jwk.clone(), jwk.clone()] }).to_string();
    let err = verify_nas_fire_token(&sign(valid_claims()), &config_with_jwks(dup_jwks))
        .await
        .expect_err("duplicate kid must be rejected");
    assert!(
        err.to_string().contains("duplicate signing key identifier"),
        "got: {err}"
    );

    let blank_jwks = json!({ "keys": [jwk] }).to_string();
    let err = decoding_key_for_token_with_alg(
        &Some("   ".to_string()),
        &blank_jwks,
        Some(Algorithm::ES256),
    )
    .await
    .expect_err("blank kid must be rejected");
    assert!(
        err.to_string().contains("key identifier is invalid"),
        "got: {err}"
    );

    let err = decoding_key_for_token_with_alg(&None, &blank_jwks, Some(Algorithm::ES256))
        .await
        .expect_err("missing kid on keyed single JWKS must be rejected");
    assert!(
        err.to_string().contains("missing required key identifier"),
        "got: {err}"
    );

    let empty_jwks = json!({ "keys": [] }).to_string();
    let err = decoding_key_for_token_with_alg(&None, &empty_jwks, Some(Algorithm::ES256))
        .await
        .expect_err("empty JWKS must be rejected");
    assert!(
        err.to_string().contains("contains no signing keys"),
        "got: {err}"
    );
}

#[tokio::test]
async fn inline_single_jwk_enforces_kid_and_accepts_strict_sig_key() {
    let (mut jwk, sign) = p256_jwk_and_signer(Some("inline-1"));
    jwk["use"] = json!("sig");
    jwk["key_ops"] = json!(["verify"]);
    jwk["alg"] = json!("ES256");

    verify_nas_fire_token(&sign(valid_claims()), &config_with_jwks(jwk.to_string()))
        .await
        .expect("strict inline JWK should verify");

    let err = decoding_key_for_token_with_alg(
        &Some("other-kid".to_string()),
        &jwk.to_string(),
        Some(Algorithm::ES256),
    )
    .await
    .expect_err("mismatched inline kid must be rejected");
    assert!(
        err.to_string().contains("did not contain matching kid"),
        "got: {err}"
    );

    let err = decoding_key_for_token_with_alg(
        &Some(" ".to_string()),
        &jwk.to_string(),
        Some(Algorithm::ES256),
    )
    .await
    .expect_err("blank inline kid must be rejected");
    assert!(
        err.to_string().contains("key identifier is invalid"),
        "got: {err}"
    );
}

#[tokio::test]
async fn accepts_es384_and_rsa_alg_checks_and_rejects_unsupported_or_mismatched_algs() {
    let p384 = p384_jwk();
    decoding_key_for_token_with_alg(&None, &p384.to_string(), Some(Algorithm::ES384))
        .await
        .expect("P-384 JWK matches ES384");

    let err = decoding_key_for_token_with_alg(&None, &p384.to_string(), Some(Algorithm::HS256))
        .await
        .expect_err("HS256 is unsupported");
    assert!(
        err.to_string().contains("unsupported signing algorithm"),
        "got: {err}"
    );

    let err = decoding_key_for_token_with_alg(&None, &p384.to_string(), Some(Algorithm::RS256))
        .await
        .expect_err("EC key is incompatible with RS256");
    assert!(
        err.to_string()
            .contains("incompatible with token algorithm"),
        "got: {err}"
    );

    let rsa_jwk = json!({
        "kty": "RSA",
        "n": "AQAB",
        "e": "AQAB",
    })
    .to_string();
    for alg in [Algorithm::RS256, Algorithm::RS384, Algorithm::RS512] {
        let res = decoding_key_for_token_with_alg(&None, &rsa_jwk, Some(alg)).await;
        if let Err(err) = res {
            assert!(
                err.to_string().contains("Chronos JWK key invalid"),
                "alg {alg:?} got: {err}"
            );
        }
    }
}
