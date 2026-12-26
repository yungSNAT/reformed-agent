// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Bearer token checks against a locally generated key and a mock key server.

use std::sync::OnceLock;

use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der};
use aws_lc_rs::rsa::{KeyPair as RsaKeyPair, KeySize};
use aws_lc_rs::signature::KeyPair as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use jsonwebtoken::{encode, EncodingKey, Header};
use serde_json::{json, Value};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::platforms::google_chat::GoogleChatAdapter;

pub(in crate::platforms::google_chat) const AUDIENCE: &str = "https://bot.example.test/chat";
const PROJECT_NUMBER: &str = "1234567890";
const KEY_ID: &str = "key-1";

struct FixtureKey {
    signing: EncodingKey,
    jwk: Value,
}

fn generate_key() -> FixtureKey {
    let pair = RsaKeyPair::generate(KeySize::Rsa2048).expect("generate RSA key");
    let der: Pkcs8V1Der<'static> = pair.as_der().expect("export RSA key");
    let label = "PRIVATE KEY";
    let pem = format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        STANDARD.encode(der.as_ref())
    );
    let public = pair.public_key();
    FixtureKey {
        signing: EncodingKey::from_rsa_pem(pem.as_bytes()).expect("RSA signing key"),
        jwk: json!({
            "kty": "RSA",
            "alg": "RS256",
            "use": "sig",
            "kid": KEY_ID,
            "n": URL_SAFE_NO_PAD.encode(public.modulus().big_endian_without_leading_zero()),
            "e": URL_SAFE_NO_PAD.encode(public.exponent().big_endian_without_leading_zero()),
        }),
    }
}

fn fixture_key() -> &'static FixtureKey {
    static KEY: OnceLock<FixtureKey> = OnceLock::new();
    KEY.get_or_init(generate_key)
}

fn key_set() -> Value {
    json!({"keys": [fixture_key().jwk]})
}

fn timestamp(offset: i64) -> i64 {
    jiff::Timestamp::now().as_second() + offset
}

fn id_token_claims() -> Value {
    json!({
        "iss": "https://accounts.google.com",
        "aud": AUDIENCE,
        "email": CHAT_SERVICE_ACCOUNT,
        "email_verified": true,
        "exp": timestamp(600),
    })
}

fn project_number_claims() -> Value {
    json!({"iss": CHAT_SERVICE_ACCOUNT, "aud": PROJECT_NUMBER, "exp": timestamp(600)})
}

fn header(key_id: Option<&str>) -> Header {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = key_id.map(ToOwned::to_owned);
    header
}

fn bearer_with(header: &Header, claims: &Value, key: &EncodingKey) -> String {
    format!(
        "Bearer {}",
        encode(header, claims, key).expect("sign token")
    )
}

fn bearer_for(claims: &Value) -> String {
    bearer_with(&header(Some(KEY_ID)), claims, &fixture_key().signing)
}

/// Return the header that Google would send for a Chat app with the fixture audience.
pub(in crate::platforms::google_chat) fn bearer() -> String {
    bearer_for(&id_token_claims())
}

/// Make the adapter hold the fixture key, as if it had just fetched it from Google.
pub(in crate::platforms::google_chat) async fn trust_fixture_key(adapter: &GoogleChatAdapter) {
    let verifier = adapter.token_verifier.as_ref().expect("token verifier");
    let keys = serde_json::from_value(key_set()).expect("key set");
    verifier.cache.lock().await.keys = Some((keys, Instant::now()));
}

fn verifier(audience: &str, service_account: Option<&str>, server: &MockServer) -> TokenVerifier {
    let base = BasePlatformAdapter::new("unused");
    let mut verifier = TokenVerifier::new(&base, audience, service_account).expect("verifier");
    verifier.keys_url = format!("{}/keys", server.uri());
    verifier.client = base
        .build_probe_client_for_url(
            &verifier.keys_url,
            DEFAULT_PROBE_CONNECT_TIMEOUT,
            DEFAULT_PROBE_REQUEST_TIMEOUT,
        )
        .expect("loopback client");
    verifier
}

async fn key_server(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path("/keys"))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

async fn working_key_server() -> MockServer {
    key_server(ResponseTemplate::new(200).set_body_json(key_set())).await
}

async fn fetches(server: &MockServer) -> usize {
    server.received_requests().await.expect("requests").len()
}

async fn move_clock(by: Duration) {
    tokio::time::pause();
    tokio::time::advance(by).await;
    tokio::time::resume();
}

#[track_caller]
fn assert_refused(result: Result<(), GatewayError>, what: &str) {
    assert!(
        matches!(result, Err(GatewayError::Auth(_))),
        "{what}: {result:?}"
    );
}

#[test]
fn keys_come_from_google_for_each_audience_type() {
    let base = BasePlatformAdapter::new("unused");
    for (audience, url) in [
        (AUDIENCE, "https://www.googleapis.com/oauth2/v3/certs"),
        (
            PROJECT_NUMBER,
            "https://www.googleapis.com/service_accounts/v1/jwk/chat@system.gserviceaccount.com",
        ),
    ] {
        let verifier = TokenVerifier::new(&base, audience, None).expect("verifier");
        assert_eq!(verifier.keys_url, url);
    }
}

#[tokio::test]
async fn tokens_that_google_documents_are_accepted_with_one_key_request() {
    let server = working_key_server().await;
    let endpoint = verifier(AUDIENCE, None, &server);
    for issuer in GOOGLE_ISSUERS {
        let mut claims = id_token_claims();
        claims["iss"] = json!(issuer);
        endpoint
            .verify(Some(&bearer_for(&claims)))
            .await
            .expect("ID token");
    }
    assert_eq!(fetches(&server).await, 1);

    let project = verifier(PROJECT_NUMBER, None, &server);
    project
        .verify(Some(&bearer_for(&project_number_claims())))
        .await
        .expect("project number token");

    let push_account = "push@fixture.iam.gserviceaccount.com";
    let push = verifier(AUDIENCE, Some(push_account), &server);
    let mut claims = id_token_claims();
    assert_refused(
        push.verify(Some(&bearer_for(&claims))).await,
        "Chat account",
    );
    claims["email"] = json!(push_account);
    push.verify(Some(&bearer_for(&claims)))
        .await
        .expect("Pub/Sub push token");
}

#[tokio::test]
async fn every_unexpected_claim_is_refused() {
    let server = working_key_server().await;
    let endpoint = verifier(AUDIENCE, None, &server);
    for (claim, value) in [
        ("aud", json!("https://other.example.test/chat")),
        ("aud", Value::Null),
        ("iss", json!("https://issuer.example.test")),
        ("iss", json!(CHAT_SERVICE_ACCOUNT)),
        ("iss", Value::Null),
        ("exp", json!(timestamp(-600))),
        ("exp", Value::Null),
        ("email", json!("someone@example.test")),
        ("email", Value::Null),
        ("email_verified", json!(false)),
        ("email_verified", Value::Null),
    ] {
        let mut claims = id_token_claims();
        let fields = claims.as_object_mut().expect("claims");
        if value.is_null() {
            fields.remove(claim);
        } else {
            fields.insert(claim.into(), value.clone());
        }
        let result = endpoint.verify(Some(&bearer_for(&claims))).await;
        assert_refused(result, &format!("{claim} = {value}"));
    }

    let project = verifier(PROJECT_NUMBER, None, &server);
    let mut claims = project_number_claims();
    claims["iss"] = json!("https://accounts.google.com");
    assert_refused(project.verify(Some(&bearer_for(&claims))).await, "issuer");
    claims = project_number_claims();
    claims["aud"] = json!("1234567891");
    assert_refused(project.verify(Some(&bearer_for(&claims))).await, "project");
}

#[tokio::test]
async fn forged_and_malformed_tokens_are_refused_without_being_quoted() {
    let server = working_key_server().await;
    let endpoint = verifier(AUDIENCE, None, &server);
    let claims = id_token_claims();
    let good = bearer();
    let token = good.strip_prefix("Bearer ").expect("scheme").to_owned();
    endpoint
        .verify(Some(&format!("bearer  {token}")))
        .await
        .expect("the scheme ignores case");

    let modulus = fixture_key().jwk["n"].as_str().expect("modulus");
    let shared_secret = EncodingKey::from_secret(modulus.as_bytes()).expect("HMAC key");
    let mut hmac = Header::new(Algorithm::HS256);
    hmac.kid = Some(KEY_ID.into());
    let (signed, _) = good.rsplit_once('.').expect("signature");
    for forged in [
        bearer_with(&header(Some(KEY_ID)), &claims, &generate_key().signing),
        bearer_with(&hmac, &claims, &shared_secret),
        bearer_with(&header(None), &claims, &fixture_key().signing),
        format!("{signed}."),
        format!("Basic {token}"),
        "Bearer not-a-token".to_owned(),
        "Bearer ".to_owned(),
        token.clone(),
    ] {
        let result = endpoint.verify(Some(&forged)).await;
        let payload = token.split('.').nth(1).expect("payload");
        assert!(!format!("{result:?}").contains(payload));
        assert_refused(result, &forged);
    }
    assert_refused(endpoint.verify(None).await, "no header");
}

#[tokio::test]
async fn unknown_key_ids_cause_at_most_one_request_a_minute() {
    let server = working_key_server().await;
    let endpoint = verifier(AUDIENCE, None, &server);
    let unknown = bearer_with(
        &header(Some("key-2")),
        &id_token_claims(),
        &fixture_key().signing,
    );
    for _ in 0..3 {
        assert_refused(endpoint.verify(Some(&unknown)).await, "unknown key");
    }
    assert_eq!(fetches(&server).await, 1);
    endpoint
        .verify(Some(&bearer()))
        .await
        .expect("known keys still work");

    move_clock(KEYS_FETCH_INTERVAL).await;
    for _ in 0..3 {
        assert_refused(endpoint.verify(Some(&unknown)).await, "unknown key");
    }
    assert_eq!(fetches(&server).await, 2);
}

#[tokio::test]
async fn keys_older_than_an_hour_are_not_used() {
    let server = working_key_server().await;
    let endpoint = verifier(AUDIENCE, None, &server);
    endpoint.verify(Some(&bearer())).await.expect("fresh keys");
    // Google withdraws the key, and the next request for keys fails.
    server.reset().await;
    move_clock(KEYS_LIFETIME).await;
    assert_refused(endpoint.verify(Some(&bearer())).await, "expired keys");
    assert_eq!(fetches(&server).await, 1);
}

#[tokio::test]
async fn a_failed_key_request_is_repeated_after_five_seconds() {
    let server = MockServer::start().await;
    Mock::given(path("/keys"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(path("/keys"))
        .respond_with(ResponseTemplate::new(200).set_body_json(key_set()))
        .mount(&server)
        .await;
    let endpoint = verifier(AUDIENCE, None, &server);
    for _ in 0..3 {
        assert_refused(endpoint.verify(Some(&bearer())).await, "no keys yet");
    }
    assert_eq!(fetches(&server).await, 1);

    move_clock(Duration::from_secs(5)).await;
    endpoint
        .verify(Some(&bearer()))
        .await
        .expect("keys from the second request");

    // The shorter wait applies only after a failure.
    move_clock(Duration::from_secs(5)).await;
    let unknown = bearer_with(
        &header(Some("key-2")),
        &id_token_claims(),
        &fixture_key().signing,
    );
    assert_refused(endpoint.verify(Some(&unknown)).await, "unknown key");
    assert_eq!(fetches(&server).await, 2);
}

#[tokio::test]
async fn unusable_key_responses_refuse_the_event() {
    let elsewhere = working_key_server().await;
    let redirect = format!("{}/keys", elsewhere.uri());
    let mut oversized = key_set();
    oversized["padding"] = json!("x".repeat(SMALL_HTTP_BODY_MAX_BYTES));
    for (what, response) in [
        ("error", ResponseTemplate::new(503).set_body_json(key_set())),
        (
            "redirect",
            ResponseTemplate::new(302).insert_header("location", redirect.as_str()),
        ),
        (
            "oversized",
            ResponseTemplate::new(200).set_body_json(oversized),
        ),
        ("not JSON", ResponseTemplate::new(200).set_body_string("no")),
        (
            "no keys",
            ResponseTemplate::new(200).set_body_json(json!({"keys": []})),
        ),
    ] {
        let server = key_server(response).await;
        let endpoint = verifier(AUDIENCE, None, &server);
        assert_refused(endpoint.verify(Some(&bearer())).await, what);
        assert_eq!(fetches(&server).await, 1, "{what}");
    }
    assert_eq!(fetches(&elsewhere).await, 0, "followed a redirect");

    let mut unreachable = verifier(AUDIENCE, None, &elsewhere);
    unreachable.keys_url = "http://127.0.0.1:9/keys".into();
    assert_refused(unreachable.verify(Some(&bearer())).await, "unreachable");
}

#[test]
fn a_bad_proxy_stops_the_verifier_from_being_built() {
    let base = BasePlatformAdapter::new("token").with_proxy(crate::adapter::AdapterProxyConfig {
        http_proxy: Some("://invalid-proxy".into()),
        socks_proxy: None,
    });
    assert!(TokenVerifier::new(&base, AUDIENCE, None).is_err());
}
