// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::path::PathBuf;
use std::sync::OnceLock;

use base64::engine::general_purpose::URL_SAFE;
use base64::Engine;
use tempfile::TempDir;
use zeroize::Zeroizing;

use super::config::MIN_TTL_SECONDS;
use super::revocation::RevocationStore;
use super::scrypt::{hash_password_with_params, ScryptParams};
use super::tokens::{
    derive_session_key, sign_token, unsign_token, TokenPayload, TOKEN_KIND_ACCESS,
    TOKEN_KIND_REFRESH,
};
use super::{BasicAuthError, BasicAuthProvider, ResolvedBasicAuthSettings};

fn test_salt() -> &'static [u8; 16] {
    static SALT: OnceLock<[u8; 16]> = OnceLock::new();
    SALT.get_or_init(|| {
        let mut salt = [0u8; 16];
        getrandom::fill(&mut salt).expect("OS CSPRNG available for test salt");
        salt
    })
}

fn random_test_value() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS CSPRNG available for test fixture");
    hex::encode(bytes)
}

fn fast_hash(input: &str) -> String {
    let params = ScryptParams {
        n: 16,
        r: 1,
        p: 1,
        dklen: 32,
    };
    hash_password_with_params(input, test_salt(), params).expect("fast hash")
}

fn sample_secret() -> Zeroizing<Vec<u8>> {
    Zeroizing::new(b"0123456789abcdef0123456789abcdef".to_vec())
}

fn make_provider(dir: &TempDir, username: &str, input: &str, ttl: i64) -> BasicAuthProvider {
    let settings = ResolvedBasicAuthSettings {
        username: username.to_string(),
        password_hash: fast_hash(input),
        secret: sample_secret(),
        ttl_seconds: ttl,
        credential_id: String::new(),
        cookie_secure: false,
    };
    BasicAuthProvider::new(settings, dir.path().join("dashboard_auth/revoked.json"))
        .expect("construct provider")
}

#[test]
fn token_key_and_wire_format_match_python_provider() {
    let key = derive_session_key(b"0123456789abcdef0123456789abcdef", "alice", "cred-1");
    let expected_key = concat!(
        "648c88d8fef8b28bec8583115c4d4939",
        "82930e74e69639856924dea036a9499d"
    );
    assert_eq!(hex::encode(*key), expected_key);

    let payload = TokenPayload {
        sub: "alice".to_string(),
        jti: "jti-1".to_string(),
        sid: "sid-1".to_string(),
        kind: TOKEN_KIND_ACCESS.to_string(),
        exp: 2_000_000_000,
    };
    let tok = sign_token(&payload, &key);
    let py_tok = concat!(
        "eyJzdWIiOiJhbGljZSIsImp0aSI6Imp0aS0xIiwic2lkIjoic2lkLTEiLCJraW5kIjoiYWNjZXNzIiwi",
        "ZXhwIjoyMDAwMDAwMDAwfVKWAtTrD3Mpr5ferlAwJUgccr8A_D1bn86ghKJ9G_yq"
    );
    assert_eq!(tok, py_tok);
    assert_eq!(
        unsign_token(&tok, &key, TOKEN_KIND_ACCESS, 1_999_999_999),
        Some(payload)
    );
    assert!(unsign_token(&tok, &key, TOKEN_KIND_ACCESS, 2_000_000_000).is_none());
    assert!(unsign_token(&tok, &key, TOKEN_KIND_REFRESH, 1_999_999_999).is_none());
}

#[test]
fn unsign_token_rejects_malformed_tampered_and_empty_sid_tokens() {
    let key = derive_session_key(b"0123456789abcdef0123456789abcdef", "alice", "cred-1");
    assert!(unsign_token("!!!not-base64!!!", &key, TOKEN_KIND_ACCESS, 0).is_none());
    let short = URL_SAFE.encode([0u8; 32]);
    assert!(unsign_token(&short, &key, TOKEN_KIND_ACCESS, 0).is_none());

    let valid = sign_token(
        &TokenPayload {
            sub: "alice".to_string(),
            jti: "j1".to_string(),
            sid: "s1".to_string(),
            kind: TOKEN_KIND_ACCESS.to_string(),
            exp: 500,
        },
        &key,
    );
    let mut bytes = URL_SAFE.decode(valid.as_bytes()).expect("decode valid");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    assert!(unsign_token(&URL_SAFE.encode(bytes), &key, TOKEN_KIND_ACCESS, 100).is_none());

    let empty_sid = sign_token(
        &TokenPayload {
            sub: "alice".to_string(),
            jti: "j1".to_string(),
            sid: String::new(),
            kind: TOKEN_KIND_ACCESS.to_string(),
            exp: 500,
        },
        &key,
    );
    assert!(unsign_token(&empty_sid, &key, TOKEN_KIND_ACCESS, 100).is_none());

    let mut mac = <hmac::Hmac<sha2::Sha256> as hmac::Mac>::new_from_slice(&*key).unwrap();
    let bad_json = b"not-json";
    hmac::Mac::update(&mut mac, bad_json);
    let mut bad_blob = bad_json.to_vec();
    bad_blob.extend_from_slice(&hmac::Mac::finalize(mac).into_bytes());
    assert!(unsign_token(&URL_SAFE.encode(bad_blob), &key, TOKEN_KIND_ACCESS, 100).is_none());
}

#[test]
fn provider_constructor_validates_inputs_and_clamps_ttl() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("rev.json");
    let pw = random_test_value();
    let base = ResolvedBasicAuthSettings {
        username: "admin".to_string(),
        password_hash: fast_hash(&pw),
        secret: sample_secret(),
        ttl_seconds: 10,
        credential_id: String::new(),
        cookie_secure: true,
    };
    let ok = BasicAuthProvider::new(base.clone(), path.clone()).expect("valid provider");
    assert_eq!(ok.ttl_seconds(), MIN_TTL_SECONDS);
    assert!(ok.cookie_secure());
    assert_eq!(ok.provider_name(), "basic");
    let dbg = format!("{ok:?}");
    assert!(!dbg.contains(&base.password_hash));
    assert!(dbg.contains("<redacted>"));

    let mut empty_user = base;
    empty_user.username.clear();
    assert!(BasicAuthProvider::new(empty_user.clone(), path.clone()).is_err());
    empty_user.username = "admin".to_string();
    empty_user.password_hash.clear();
    assert!(BasicAuthProvider::new(empty_user.clone(), path.clone()).is_err());
    empty_user.password_hash = "bad-hash".to_string();
    assert!(BasicAuthProvider::new(empty_user.clone(), path.clone()).is_err());
    empty_user.password_hash = fast_hash(&pw);
    empty_user.secret = Zeroizing::new(vec![b'x'; 15]);
    assert!(BasicAuthProvider::new(empty_user, path).is_err());
}

#[test]
fn provider_login_and_non_interactive_errors() {
    let dir = TempDir::new().expect("tempdir");
    let alpha = random_test_value();
    let wrong = random_test_value();
    let p1 = make_provider(&dir, "alice", &alpha, 300);
    assert!(matches!(
        p1.start_login(),
        Err(BasicAuthError::NonInteractive(_))
    ));
    assert!(matches!(
        p1.complete_login(),
        Err(BasicAuthError::NonInteractive(_))
    ));
    assert!(p1
        .start_login()
        .unwrap_err()
        .to_string()
        .contains("/auth/password-login"));
    assert!(matches!(
        p1.complete_password_login_at("bob", &alpha, 1_000),
        Err(BasicAuthError::InvalidCredentials(_))
    ));
    assert!(matches!(
        p1.complete_password_login_at("alice", &wrong, 1_000),
        Err(BasicAuthError::InvalidCredentials(_))
    ));

    let s1 = p1
        .complete_password_login_at("alice", &alpha, 1_000)
        .expect("login 1");
    let s2 = p1
        .complete_password_login_at("alice", &alpha, 1_000)
        .expect("login 2");
    assert_ne!(s1.access_token, s2.access_token);
    assert_eq!(s1.expires_at, 1_300);
    let sess_dbg = format!("{s1:?}");
    assert!(sess_dbg.contains("BasicSession"));
    assert!(sess_dbg.contains("<redacted>"));
    assert!(!sess_dbg.contains(&s1.access_token));
    assert!(!sess_dbg.contains(&s1.refresh_token));
}

#[test]
fn provider_verify_and_refresh_session() {
    let dir = TempDir::new().expect("tempdir");
    let alpha = random_test_value();
    let p1 = make_provider(&dir, "alice", &alpha, 300);
    let s1 = p1
        .complete_password_login_at("alice", &alpha, 1_000)
        .expect("login");
    let verified = p1
        .verify_session_at(&s1.access_token, 1_299)
        .expect("valid before expiry");
    assert_eq!(verified.user_id, "alice");
    assert!(p1.verify_session_at(&s1.access_token, 1_300).is_none());
    assert!(p1.verify_session_at(&s1.refresh_token, 1_100).is_none());

    let rotated = p1
        .refresh_session_at(&s1.refresh_token, 1_200)
        .expect("refresh succeeds");
    assert_ne!(rotated.access_token, s1.access_token);
    assert_eq!(rotated.expires_at, 1_500);
    assert!(matches!(
        p1.refresh_session_at("", 1_200),
        Err(BasicAuthError::RefreshExpired(_))
    ));
    assert!(matches!(
        p1.refresh_session_at(&s1.access_token, 1_200),
        Err(BasicAuthError::RefreshExpired(_))
    ));
}

#[test]
fn provider_empty_sub_fallback_and_credential_binding() {
    let dir = TempDir::new().expect("tempdir");
    let (alpha, beta) = (random_test_value(), random_test_value());
    let p1 = make_provider(&dir, "alice", &alpha, 300);
    let s1 = p1
        .complete_password_login_at("alice", &alpha, 1_000)
        .expect("login");
    let key = derive_session_key(&sample_secret(), "alice", &fast_hash(&alpha));
    let empty_sub_refresh = sign_token(
        &TokenPayload {
            sub: String::new(),
            jti: "jti-x".to_string(),
            sid: "sid-x".to_string(),
            kind: TOKEN_KIND_REFRESH.to_string(),
            exp: 2_000,
        },
        &key,
    );
    let renewed = p1
        .refresh_session_at(&empty_sub_refresh, 1_200)
        .expect("empty sub fallback");
    assert_eq!(renewed.user_id, "alice");

    let p_changed_pwd = make_provider(&dir, "alice", &beta, 300);
    assert!(p_changed_pwd
        .verify_session_at(&s1.access_token, 1_100)
        .is_none());
    let p_changed_user = make_provider(&dir, "alice2", &alpha, 300);
    assert!(p_changed_user
        .verify_session_at(&s1.access_token, 1_100)
        .is_none());

    // Explicit credential_id binds the signing key independently of password_hash salt.
    let with_cred = |cred: &str| {
        let settings = ResolvedBasicAuthSettings {
            username: "alice".to_string(),
            password_hash: fast_hash(&alpha),
            secret: sample_secret(),
            ttl_seconds: 300,
            credential_id: cred.to_string(),
            cookie_secure: false,
        };
        BasicAuthProvider::new(settings, dir.path().join("dashboard_auth/revoked.json")).unwrap()
    };
    let (c1, c2) = (with_cred("cred-v1"), with_cred("cred-v2"));
    let tok_c1 = c1
        .complete_password_login_at("alice", &alpha, 1_000)
        .unwrap();
    assert!(c1.verify_session_at(&tok_c1.access_token, 1_050).is_some());
    assert!(c2.verify_session_at(&tok_c1.access_token, 1_050).is_none());
}

#[test]
fn revocation_ends_chain_across_processes_and_preserves_other_logins() {
    let dir = TempDir::new().expect("tempdir");
    let alpha = random_test_value();
    let p1 = make_provider(&dir, "alice", &alpha, 300);
    let p2 = make_provider(&dir, "alice", &alpha, 300);

    let login_a = p1
        .complete_password_login_at("alice", &alpha, 1_000)
        .expect("login a");
    let login_a_renewed = p1
        .refresh_session_at(&login_a.refresh_token, 1_050)
        .expect("renew a");
    let login_b = p1
        .complete_password_login_at("alice", &alpha, 1_000)
        .expect("login b");

    p1.revoke_session_at("invalid-refresh", 1_100);
    p1.revoke_access_session_at("invalid-access", 1_100);
    p1.revoke_session_at(&login_a.refresh_token, 1_100);
    assert!(p1.verify_session_at(&login_a.access_token, 1_101).is_none());
    assert!(p1
        .verify_session_at(&login_a_renewed.access_token, 1_101)
        .is_none());
    assert!(p1
        .refresh_session_at(&login_a_renewed.refresh_token, 1_101)
        .is_err());
    assert!(p2
        .verify_session_at(&login_a_renewed.access_token, 1_101)
        .is_none());
    assert!(p2.verify_session_at(&login_b.access_token, 1_101).is_some());
    p2.revoke_access_session_at(&login_b.access_token, 1_150);
    assert!(p1.verify_session_at(&login_b.access_token, 1_151).is_none());
    assert!(p1
        .refresh_session_at(&login_b.refresh_token, 1_500)
        .is_err());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(dir.path().join("dashboard_auth/revoked.json")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let lock_meta =
            std::fs::metadata(dir.path().join("dashboard_auth/revoked.json.lock")).unwrap();
        assert_eq!(lock_meta.permissions().mode() & 0o777, 0o600);
    }
    assert!(dir.path().join("dashboard_auth/revoked.json.lock").exists());
}

#[test]
fn revocation_store_prunes_merges_and_survives_io_errors() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("revoked.json");
    std::fs::write(
        &path,
        r#"{"old_sid": 500, "eq_sid": 1000, "live_sid": 2000, "bad": "str"}"#,
    )
    .unwrap();
    let store = RevocationStore::new(path.clone());
    assert!(store.is_revoked("", 1000));
    assert!(!store.is_revoked("missing_sid", 0));
    assert!(!store.is_revoked("old_sid", 1000));
    assert!(!store.is_revoked("eq_sid", 1000));
    assert!(store.is_revoked("live_sid", 1999));
    assert!(!store.is_revoked("live_sid", 2000));
    store.revoke("", 5000, 1000);
    store.revoke("new_sid", 3000, 1000);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("old_sid"));
    assert!(!saved.contains("eq_sid"));
    assert!(saved.contains("live_sid"));
    assert!(saved.contains("new_sid"));

    let bad_json_path = dir.path().join("bad.json");
    std::fs::write(&bad_json_path, "not-json").unwrap();
    assert!(!RevocationStore::new(bad_json_path).is_revoked("sid-x", 100));

    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(std::io::sink)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let no_parent = RevocationStore::new(PathBuf::from("bare.json"));
        no_parent.revoke("mem-sid", 5000, 1000);
        assert!(no_parent.is_revoked("mem-sid", 1001));

        let dir_target = dir.path().join("as-dir");
        std::fs::create_dir(&dir_target).unwrap();
        let blocked = RevocationStore::new(dir_target);
        blocked.revoke("dir-sid", 5000, 1000);
        assert!(blocked.is_revoked("dir-sid", 1001));
    });
}

#[test]
fn revocation_retains_long_token_expiry_across_ttl_reduction_and_re_revocation() {
    let dir = TempDir::new().expect("tempdir");
    let sixty_days = 60 * 24 * 60 * 60;
    let thirty_five_days = 35 * 24 * 60 * 60;
    let alpha = random_test_value();
    let p_long = make_provider(&dir, "alice", &alpha, sixty_days);
    let p_short = make_provider(&dir, "alice", &alpha, 600);

    let session_a = p_long
        .complete_password_login_at("alice", &alpha, 1_000)
        .expect("login a");
    p_short.revoke_access_session_at(&session_a.access_token, 1_100);
    assert!(p_long
        .verify_session_at(&session_a.access_token, 1_000 + thirty_five_days)
        .is_none());

    let session_b = p_long
        .complete_password_login_at("alice", &alpha, 1_000)
        .expect("login b");
    p_long.revoke_access_session_at(&session_b.access_token, 1_100);
    p_short.revoke_session_at(&session_b.refresh_token, 1_200);
    assert!(p_long
        .verify_session_at(&session_b.access_token, 1_000 + thirty_five_days)
        .is_none());

    let store = RevocationStore::new(dir.path().join("dashboard_auth/direct.json"));
    store.revoke("keep-max", 9_000, 1_000);
    store.revoke("keep-max", 3_000, 1_000);
    assert!(store.is_revoked("keep-max", 8_999));
    store.revoke("keep-max", 12_000, 1_000);
    assert!(store.is_revoked("keep-max", 11_999));
}

#[test]
fn concurrent_revocations_preserve_every_session_on_disk() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("dashboard_auth/revoked.json");
    let handles: Vec<_> = (0..4)
        .map(|worker| {
            let worker_path = path.clone();
            std::thread::spawn(move || {
                let independent = RevocationStore::new(worker_path);
                for step in 0..6 {
                    independent.revoke(&format!("sid-{worker}-{step}"), 9_000, 1_000);
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("revoke thread");
    }
    let fresh = RevocationStore::new(path);
    for worker in 0..4 {
        for step in 0..6 {
            assert!(fresh.is_revoked(&format!("sid-{worker}-{step}"), 1_001));
        }
    }
}
