// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use crate::fs_bounded::tests::make_test_link;
use crate::test_env_lock;

const TEST_SIGNING_KEY_HEX: &str =
    "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

fn write_signed_record(provider: &str, record: &ProviderCatalogCacheRecord) {
    let cache_path = provider_catalog_cache_path(provider).expect("valid provider cache path");
    let sig_path = provider_catalog_signature_path(provider).expect("valid provider sig path");
    std::fs::create_dir_all(cache_path.parent().expect("cache parent")).expect("create cache dir");
    let bytes = serde_json::to_vec_pretty(record).expect("serialize record");
    let sig = sign_cache_payload(&bytes).expect("sign cache payload");
    std::fs::write(&cache_path, &bytes).expect("write cache record");
    std::fs::write(
        &sig_path,
        serde_json::to_vec_pretty(&sig).expect("serialize signature"),
    )
    .expect("write signature");
}

#[test]
fn oversized_cache_writes_preserve_both_files() {
    let dir = tempfile::tempdir().expect("create cache folder");
    let payload = dir.path().join("cache.json");
    let signature = dir.path().join("cache.sig.json");
    // Two bytes per JSON string for the surrounding quotes.
    let data = "x".repeat(MAX_CATALOG_CACHE_BYTES - 2);
    let tag = "s".repeat(MAX_CATALOG_SIGNATURE_BYTES - 2);
    let save = |data: &str, tag: &str| {
        persist_catalog_cache_record(&payload, &signature, &data, |_| Some(tag.to_owned()))
    };
    assert!(save(&data, &tag));
    let original = std::fs::read(&payload).expect("read payload");
    let original_tag = std::fs::read(&signature).expect("read sidecar");
    assert_eq!(original.len(), MAX_CATALOG_CACHE_BYTES);
    assert_eq!(original_tag.len(), MAX_CATALOG_SIGNATURE_BYTES);
    assert!(!save(&format!("{data}x"), "new"));
    assert!(!save("new", &format!("{tag}s")));
    assert!(std::fs::read(&payload).expect("read previous payload") == original);
    assert!(std::fs::read(&signature).expect("read previous sidecar") == original_tag);
}

#[test]
fn failed_cache_payload_write_keeps_the_previous_sidecar() {
    let dir = tempfile::tempdir().expect("create cache folder");
    let signature = dir.path().join("cache.sig.json");
    std::fs::write(&signature, "previous").expect("write sidecar");
    assert!(!persist_catalog_cache_record(
        dir.path(),
        &signature,
        &"data",
        |_| Some("new")
    ));
    assert_eq!(
        std::fs::read(&signature).expect("read sidecar"),
        b"previous"
    );
}

#[test]
fn verify_cache_payload_rejects_bad_version_algorithm_and_mac_variants() {
    let _guard = test_env_lock::lock();
    let dir = tempfile::tempdir().expect("create tempdir");
    let _env = test_env_lock::EnvGuard::capture(&["HERMES_HOME", "HERMES_PROVENANCE_SIGNING_KEY"]);
    std::env::set_var("HERMES_HOME", dir.path());
    std::env::set_var("HERMES_PROVENANCE_SIGNING_KEY", TEST_SIGNING_KEY_HEX);

    let payload = br#"{"models":["gpt-4o"]}"#;
    let valid = sign_cache_payload(payload).expect("sign valid payload");
    assert_eq!(verify_cache_payload(payload, &valid), Some(true));

    let mut wrong_version = valid.clone();
    wrong_version.version = PROVIDER_CATALOG_CACHE_VERSION + 1;
    assert_eq!(verify_cache_payload(payload, &wrong_version), Some(false));

    let mut wrong_alg = valid.clone();
    wrong_alg.algorithm = "sha256".to_string();
    assert_eq!(verify_cache_payload(payload, &wrong_alg), Some(false));

    let mut bad_hex = valid.clone();
    bad_hex.signature_hex = "not-valid-hex!".to_string();
    assert_eq!(verify_cache_payload(payload, &bad_hex), Some(false));

    let mut wrong_mac = valid.clone();
    wrong_mac.signature_hex = "00".repeat(32);
    assert_eq!(verify_cache_payload(payload, &wrong_mac), Some(false));
}

#[test]
fn load_provider_catalog_cache_rejects_expired_wrong_version_and_wrong_provider() {
    let _guard = test_env_lock::lock();
    let dir = tempfile::tempdir().expect("create tempdir");
    let _env = test_env_lock::EnvGuard::capture(&[
        "HERMES_HOME",
        "HERMES_PROVENANCE_SIGNING_KEY",
        "HERMES_PROVIDER_MODEL_CACHE_TTL_SECS",
    ]);
    std::env::set_var("HERMES_HOME", dir.path());
    std::env::set_var("HERMES_PROVENANCE_SIGNING_KEY", TEST_SIGNING_KEY_HEX);
    std::env::set_var("HERMES_PROVIDER_MODEL_CACHE_TTL_SECS", "60");

    let expired = ProviderCatalogCacheRecord {
        version: PROVIDER_CATALOG_CACHE_VERSION,
        provider: "openai".to_string(),
        generated_at: "2020-01-01T00:00:00Z".to_string(),
        models: vec!["stale-model".to_string()],
    };
    write_signed_record("openai", &expired);
    assert!(load_provider_catalog_cache("openai").is_none());

    let wrong_version = ProviderCatalogCacheRecord {
        version: PROVIDER_CATALOG_CACHE_VERSION + 9,
        provider: "openai".to_string(),
        generated_at: hermes_core::time::now_rfc3339(),
        models: vec!["v9-model".to_string()],
    };
    write_signed_record("openai", &wrong_version);
    assert!(load_provider_catalog_cache("openai").is_none());

    let wrong_provider = ProviderCatalogCacheRecord {
        version: PROVIDER_CATALOG_CACHE_VERSION,
        provider: "anthropic".to_string(),
        generated_at: hermes_core::time::now_rfc3339(),
        models: vec!["claude-sonnet".to_string()],
    };
    write_signed_record("openai", &wrong_provider);
    assert!(load_provider_catalog_cache("openai").is_none());
}

#[test]
fn ensure_provenance_key_refuses_links_and_regenerates_corrupt_regular_file() {
    let _guard = test_env_lock::lock();
    let dir = tempfile::tempdir().expect("create tempdir");
    let _env = test_env_lock::EnvGuard::capture(&["HERMES_HOME", "HERMES_PROVENANCE_SIGNING_KEY"]);
    std::env::set_var("HERMES_HOME", dir.path());
    std::env::remove_var("HERMES_PROVENANCE_SIGNING_KEY");

    let auth_dir = dir.path().join("auth");
    std::fs::create_dir_all(&auth_dir).expect("create auth dir");
    let key_path = auth_dir.join("provenance.key");
    let target_dir = dir.path().join("link-target");
    std::fs::create_dir(&target_dir).expect("create target dir");
    make_test_link(&key_path, &target_dir);
    assert!(ensure_provenance_key().is_none());

    #[cfg(unix)]
    std::fs::remove_file(&key_path).expect("remove symlink");
    #[cfg(windows)]
    std::fs::remove_dir(&key_path).expect("remove junction");

    std::fs::write(&key_path, "short\n").expect("write short corrupt key");
    let generated = ensure_provenance_key().expect("regenerate key from corrupt regular file");
    assert_eq!(generated.len(), 32);
    assert_eq!(
        ensure_provenance_key().expect("reload generated key"),
        generated
    );
}
