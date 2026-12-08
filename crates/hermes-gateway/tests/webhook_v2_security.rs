//! Webhook V2 cryptographic, replay-window, scheme-pinning, and durable replay tests.

#![cfg(feature = "webhook")]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use hermes_core::traits::PlatformAdapter;
use hermes_gateway::platforms::webhook::{
    WebhookAdapter, WebhookClock, WebhookConfig, WebhookReplayStore, WebhookSignatureScheme,
    REPLAY_TTL_SECS, REPLAY_WINDOW_SECS,
};
use hermes_gateway::platforms::webhook_auth::{
    content_encoding_allowed, is_rejected_secret, parse_canonical_timestamp, system_clock,
    verify_pinned_auth, within_replay_window, ParsedHeaders,
};

const NOW: i64 = 1_760_000_000;

fn fixed_clock(ts: i64) -> WebhookClock {
    Arc::new(move || Some(ts))
}

fn sign_raw(secret: &[u8], data: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
    mac.update(data);
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn sign_v2(secret: &str, ts: &str, body: &[u8]) -> String {
    let mut msg = Vec::with_capacity(ts.len() + 1 + body.len());
    msg.extend_from_slice(ts.as_bytes());
    msg.push(b'.');
    msg.extend_from_slice(body);
    sign_raw(secret.as_bytes(), &msg)
}

fn headers(lines: &[(&str, &str)]) -> ParsedHeaders {
    let mut raw = String::from("POST /webhook HTTP/1.1\r\n");
    for (k, v) in lines {
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    ParsedHeaders::parse(raw.as_bytes())
}

#[test]
fn canonical_timestamp_and_window_enforce_strict_decimal_and_300s_symmetry() {
    assert_eq!(parse_canonical_timestamp("0"), Some(0));
    assert_eq!(parse_canonical_timestamp("1760000000"), Some(NOW));
    for bad in [
        "",
        "+1760000000",
        "-1",
        "01",
        "00",
        " 1760000000",
        "1760000000 ",
        "12a3",
        "99999999999999999999999",
    ] {
        assert_eq!(parse_canonical_timestamp(bad), None, "{bad:?}");
    }
    assert!(within_replay_window(NOW, NOW));
    assert!(within_replay_window(NOW - REPLAY_WINDOW_SECS, NOW));
    assert!(within_replay_window(NOW + REPLAY_WINDOW_SECS, NOW));
    assert!(!within_replay_window(NOW - REPLAY_WINDOW_SECS - 1, NOW));
    assert!(!within_replay_window(NOW + REPLAY_WINDOW_SECS + 1, NOW));
    assert!(!within_replay_window(i64::MIN, NOW));
    assert!(system_clock()().is_some());
}

#[test]
fn generic_v2_enforces_lowercase_hex_raw_body_encoding_and_rejects_v1_and_ambiguity() {
    let secret = "route-secret";
    let body = br#"{"event":"ping","n":1}"#;
    let ts = NOW.to_string();
    let sig = sign_v2(secret, &ts, body);
    let clock = fixed_clock(NOW);

    let ok = headers(&[
        ("X-Webhook-Timestamp", &ts),
        ("X-Webhook-Signature-V2", &sig),
        ("Content-Encoding", "identity"),
    ]);
    assert!(
        verify_pinned_auth(WebhookSignatureScheme::Generic, &ok, body, secret, &clock).is_some()
    );

    // Uppercase hex rejected.
    let upper = headers(&[
        ("X-Webhook-Timestamp", &ts),
        ("X-Webhook-Signature-V2", &sig.to_ascii_uppercase()),
    ]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Generic,
        &upper,
        body,
        secret,
        &clock
    )
    .is_none());

    // Wrong length or non-hex rejected.
    let short = headers(&[
        ("X-Webhook-Timestamp", &ts),
        ("X-Webhook-Signature-V2", "abcd"),
    ]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Generic,
        &short,
        body,
        secret,
        &clock
    )
    .is_none());

    // Unsupported Content-Encoding rejected.
    let gzip = headers(&[
        ("X-Webhook-Timestamp", &ts),
        ("X-Webhook-Signature-V2", &sig),
        ("Content-Encoding", "gzip"),
    ]);
    assert!(!content_encoding_allowed(&gzip));
    assert!(
        verify_pinned_auth(WebhookSignatureScheme::Generic, &gzip, body, secret, &clock).is_none()
    );

    // Legacy V1 header rejected (alone or alongside V2).
    let v1_only = headers(&[("X-Webhook-Signature", &sign_raw(secret.as_bytes(), body))]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Generic,
        &v1_only,
        body,
        secret,
        &clock
    )
    .is_none());
    let mixed = headers(&[
        ("X-Webhook-Timestamp", &ts),
        ("X-Webhook-Signature-V2", &sig),
        ("X-Webhook-Signature", &sign_raw(secret.as_bytes(), body)),
    ]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Generic,
        &mixed,
        body,
        secret,
        &clock
    )
    .is_none());

    // Duplicate auth header rejected.
    let dup = headers(&[
        ("X-Webhook-Timestamp", &ts),
        ("X-Webhook-Signature-V2", &sig),
        ("X-Webhook-Signature-V2", &sig),
    ]);
    assert!(
        verify_pinned_auth(WebhookSignatureScheme::Generic, &dup, body, secret, &clock).is_none()
    );

    // Clock failure fails closed.
    let broken_clock: WebhookClock = Arc::new(|| None);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Generic,
        &ok,
        body,
        secret,
        &broken_clock
    )
    .is_none());

    // Expired timestamp fails closed.
    let old_ts = (NOW - REPLAY_WINDOW_SECS - 1).to_string();
    let old_sig = sign_v2(secret, &old_ts, body);
    let expired = headers(&[
        ("X-Webhook-Timestamp", &old_ts),
        ("X-Webhook-Signature-V2", &old_sig),
    ]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Generic,
        &expired,
        body,
        secret,
        &clock
    )
    .is_none());
}

#[test]
fn pinned_schemes_verify_only_their_own_headers_and_reject_cross_scheme_confusion() {
    let secret = "pinned-secret";
    let body = br#"{"ok":true}"#;
    let clock = fixed_clock(NOW);
    let raw_hex = sign_raw(secret.as_bytes(), body);

    // GitHub
    let gh = headers(&[
        ("X-Hub-Signature-256", &format!("sha256={raw_hex}")),
        ("X-GitHub-Delivery", "del-1"),
    ]);
    assert!(
        verify_pinned_auth(WebhookSignatureScheme::Github, &gh, body, secret, &clock).is_some()
    );
    assert!(
        verify_pinned_auth(WebhookSignatureScheme::Generic, &gh, body, secret, &clock).is_none()
    );
    let gh_mixed = headers(&[
        ("X-Hub-Signature-256", &format!("sha256={raw_hex}")),
        ("X-Gitlab-Token", secret),
    ]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Github,
        &gh_mixed,
        body,
        secret,
        &clock
    )
    .is_none());

    // Linear
    let linear = headers(&[("Linear-Signature", &raw_hex)]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Linear,
        &linear,
        body,
        secret,
        &clock
    )
    .is_some());
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Github,
        &linear,
        body,
        secret,
        &clock
    )
    .is_none());
    let linear_mixed = headers(&[("Linear-Signature", &raw_hex), ("X-Gitlab-Token", secret)]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Linear,
        &linear_mixed,
        body,
        secret,
        &clock
    )
    .is_none());

    // GitLab
    let gl = headers(&[("X-Gitlab-Token", secret), ("X-Gitlab-Event-UUID", "u-1")]);
    assert!(
        verify_pinned_auth(WebhookSignatureScheme::Gitlab, &gl, body, secret, &clock).is_some()
    );
    let gl_bad = headers(&[("X-Gitlab-Token", "wrong")]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Gitlab,
        &gl_bad,
        body,
        secret,
        &clock
    )
    .is_none());
    let gl_mixed = headers(&[("X-Gitlab-Token", secret), ("Linear-Signature", &raw_hex)]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Gitlab,
        &gl_mixed,
        body,
        secret,
        &clock
    )
    .is_none());

    // Svix (whsec_ and plain secret + timestamp window)
    let raw_key = b"svix-signing-key";
    let svix_secret = format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode(raw_key)
    );
    let ts = NOW.to_string();
    let mut mac = Hmac::<Sha256>::new_from_slice(raw_key).unwrap();
    mac.update(format!("msg_1.{ts}.").as_bytes());
    mac.update(body);
    let svix_b64 = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
    let svix = headers(&[
        ("svix-id", "msg_1"),
        ("svix-timestamp", &ts),
        ("svix-signature", &format!("v1,{svix_b64}")),
    ]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Svix,
        &svix,
        body,
        &svix_secret,
        &clock
    )
    .is_some());
    let svix_bad_sig = headers(&[
        ("svix-id", "msg_1"),
        ("svix-timestamp", &ts),
        ("svix-signature", "v1,AAAA"),
    ]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Svix,
        &svix_bad_sig,
        body,
        &svix_secret,
        &clock
    )
    .is_none());
    let svix_old = headers(&[
        ("svix-id", "msg_1"),
        (
            "svix-timestamp",
            &(NOW - REPLAY_WINDOW_SECS - 5).to_string(),
        ),
        ("svix-signature", &format!("v1,{svix_b64}")),
    ]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Svix,
        &svix_old,
        body,
        &svix_secret,
        &clock
    )
    .is_none());
    let svix_mixed = headers(&[
        ("svix-id", "msg_1"),
        ("svix-timestamp", &ts),
        ("svix-signature", &format!("v1,{svix_b64}")),
        ("X-Gitlab-Token", secret),
    ]);
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Svix,
        &svix_mixed,
        body,
        &svix_secret,
        &clock
    )
    .is_none());

    // INSECURE_NO_AUTH is always rejected.
    assert!(is_rejected_secret("INSECURE_NO_AUTH"));
    assert!(is_rejected_secret(" INSECURE_NO_AUTH "));
    assert!(verify_pinned_auth(
        WebhookSignatureScheme::Generic,
        &gl,
        body,
        "INSECURE_NO_AUTH",
        &clock
    )
    .is_none());
}

#[test]
fn durable_replay_store_survives_restart_scopes_by_profile_route_and_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state").join("replay.json");

    let store1 = WebhookReplayStore::new(Some(path.clone()));
    assert!(store1
        .check_and_record("prod", "deploy", "digest-a", NOW)
        .unwrap());
    assert!(!store1
        .check_and_record("prod", "deploy", "digest-a", NOW + 10)
        .unwrap());
    // Different profile or route is isolated.
    assert!(store1
        .check_and_record("staging", "deploy", "digest-a", NOW + 10)
        .unwrap());
    assert!(store1
        .check_and_record("prod", "alerts", "digest-a", NOW + 10)
        .unwrap());

    // Fresh store instance (simulated gateway restart) still rejects replay within 600s.
    let store2 = WebhookReplayStore::new(Some(path.clone()));
    assert!(!store2
        .check_and_record("prod", "deploy", "digest-a", NOW + REPLAY_TTL_SECS)
        .unwrap());
    // After TTL expiry (> 600s), entry is pruned and allowed again.
    assert!(store2
        .check_and_record("prod", "deploy", "digest-a", NOW + REPLAY_TTL_SECS + 1)
        .unwrap());

    // Capacity exhaustion fails closed.
    let tiny = WebhookReplayStore::with_capacity(None, 1);
    assert!(tiny.check_and_record("p", "r", "d1", NOW).unwrap());
    assert!(tiny.check_and_record("p", "r", "d2", NOW).is_err());

    // Corrupt file fails closed.
    let bad_path = dir.path().join("corrupt.json");
    std::fs::write(&bad_path, b"{not json").unwrap();
    let bad_store = WebhookReplayStore::new(Some(bad_path));
    assert!(bad_store.check_and_record("p", "r", "d1", NOW).is_err());

    // Unwritable path (directory passed as file path) fails closed.
    let dir_as_file = dir.path().join("as_dir");
    std::fs::create_dir(&dir_as_file).unwrap();
    let unwritable = WebhookReplayStore::new(Some(dir_as_file));
    assert!(unwritable.check_and_record("p", "r", "d1", NOW).is_err());
}

#[tokio::test]
async fn adapter_refuses_insecure_no_auth_even_on_loopback() {
    let adapter = WebhookAdapter::new(WebhookConfig {
        host: "127.0.0.1".into(),
        port: 0,
        path: "/webhook".into(),
        secret: "INSECURE_NO_AUTH".into(),
        signature_scheme: WebhookSignatureScheme::Generic,
        profile: "default".into(),
        replay_store_path: None,
        rate_limit: 30,
        max_body_bytes: 1_048_576,
        routes: BTreeMap::new(),
    });
    assert!(adapter.start().await.is_err());
}

#[test]
fn clock_advancement_allows_new_timestamp_and_rejects_replay() {
    let current = Arc::new(AtomicI64::new(NOW));
    let clock_ref = Arc::clone(&current);
    let clock: WebhookClock = Arc::new(move || Some(clock_ref.load(Ordering::SeqCst)));
    let store = WebhookReplayStore::new(None);
    let body = br#"{"ping":1}"#;
    let ts1 = NOW.to_string();
    let h1 = headers(&[
        ("X-Webhook-Timestamp", &ts1),
        ("X-Webhook-Signature-V2", &sign_v2("sec", &ts1, body)),
    ]);
    let d1 = verify_pinned_auth(WebhookSignatureScheme::Generic, &h1, body, "sec", &clock).unwrap();
    assert!(store.check_and_record("p", "r", &d1, NOW).unwrap());
    assert!(!store.check_and_record("p", "r", &d1, NOW + 1).unwrap());

    current.store(NOW + 2, Ordering::SeqCst);
    let ts2 = (NOW + 2).to_string();
    let h2 = headers(&[
        ("X-Webhook-Timestamp", &ts2),
        ("X-Webhook-Signature-V2", &sign_v2("sec", &ts2, body)),
    ]);
    let d2 = verify_pinned_auth(WebhookSignatureScheme::Generic, &h2, body, "sec", &clock).unwrap();
    assert!(store.check_and_record("p", "r", &d2, NOW + 2).unwrap());
}
