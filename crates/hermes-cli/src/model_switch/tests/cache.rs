// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::super::{
    cached_provider_catalog_status, clear_provider_catalog_cache, load_provider_catalog_cache,
    persist_provider_catalog_cache, provider_catalog_cache_path, provider_catalog_signature_path,
};
use super::{env_guard, ScopedCatalogEnv};

#[test]
fn signed_provider_catalog_cache_round_trip_verifies() {
    let _guard = env_guard();
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());

    let models = vec!["gpt-4o".to_string(), "gpt-4o-mini".to_string()];
    persist_provider_catalog_cache("openai", &models);
    assert_eq!(load_provider_catalog_cache("openai"), Some(models));
    assert!(
        cached_provider_catalog_status("openai")
            .expect("cache status")
            .verified
    );
}

#[test]
fn clearing_provider_catalog_cache_removes_payload_and_signature() {
    let _guard = env_guard();
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());

    persist_provider_catalog_cache("openai", &["gpt-4o".to_string()]);
    assert!(cached_provider_catalog_status("openai").is_some());
    assert!(clear_provider_catalog_cache("openai").expect("clear cache"));
    assert!(cached_provider_catalog_status("openai").is_none());
    assert!(!provider_catalog_cache_path("openai").unwrap().exists());
    assert!(!provider_catalog_signature_path("openai").unwrap().exists());
    assert!(!clear_provider_catalog_cache("openai").expect("idempotent clear"));
}

#[cfg(unix)]
#[test]
fn provider_catalog_cache_does_not_write_through_a_planted_link() {
    let _guard = env_guard();
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());
    let victim = tmp.path().join("victim.txt");
    std::fs::write(&victim, "keep").expect("victim");
    let cache = provider_catalog_cache_path("openai").unwrap();
    let sig = provider_catalog_signature_path("openai").unwrap();
    std::fs::create_dir_all(cache.parent().unwrap()).expect("cache dir");
    std::os::unix::fs::symlink(&victim, cache.with_extension("json.tmp")).expect("link");
    std::os::unix::fs::symlink(&victim, sig.with_extension("sig.json.tmp")).expect("link");

    let models = vec!["gpt-4o".to_string()];
    persist_provider_catalog_cache("openai", &models);
    assert_eq!(std::fs::read_to_string(&victim).expect("victim"), "keep");
    assert_eq!(load_provider_catalog_cache("openai"), Some(models));
}

#[cfg(unix)]
#[test]
fn the_provenance_key_the_cache_creates_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = env_guard();
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());
    std::env::remove_var("HERMES_PROVENANCE_SIGNING_KEY");

    let models = vec!["gpt-4o".to_string()];
    persist_provider_catalog_cache("openai", &models);
    let key = tmp.path().join("auth").join("provenance.key");
    let perm = std::fs::metadata(&key).expect("key").permissions().mode() & 0o777;
    assert_eq!(perm, 0o600, "provenance.key mode {perm:o}");
    assert_eq!(load_provider_catalog_cache("openai"), Some(models));
}

#[test]
fn signed_provider_catalog_cache_detects_tamper() {
    let _guard = env_guard();
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());

    persist_provider_catalog_cache("openai", &["gpt-4o".to_string()]);
    let path = provider_catalog_cache_path("openai").unwrap();
    let raw = std::fs::read_to_string(&path)
        .expect("read cache")
        .replace("gpt-4o", "gpt-4o-tampered");
    std::fs::write(&path, raw).expect("write tampered cache");

    assert!(load_provider_catalog_cache("openai").is_none());
    assert!(
        !cached_provider_catalog_status("openai")
            .expect("cache status")
            .verified
    );
}

#[test]
fn provider_catalog_cache_rejects_names_that_leave_the_cache_folder() {
    let _guard = env_guard();
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());
    persist_provider_catalog_cache("openai", &["gpt-4o".to_string()]);
    for file in ["victim.json", "victim.sig.json"] {
        std::fs::write(tmp.path().join(file), "{}").expect("write victim");
    }
    let absolute = tmp.path().join("victim");
    let bad_names = [
        "../../victim",
        absolute.to_str().unwrap(),
        "sub/openai",
        "sub\\openai",
        "..",
        ".",
        "",
        "  ",
        "c:victim",
        "con",
        "NUL",
        "aux.x",
        "com1",
        "lpt9",
    ];
    for name in bad_names {
        assert!(matches!(clear_provider_catalog_cache(name), Ok(false)));
        persist_provider_catalog_cache(name, &["m".to_string()]);
    }
    for file in ["victim.json", "victim.sig.json"] {
        assert_eq!(
            std::fs::read_to_string(tmp.path().join(file)).unwrap(),
            "{}"
        );
    }
    let written = std::fs::read_dir(tmp.path().join("cache").join("provider-model-catalog"))
        .expect("cache folder")
        .count();
    assert_eq!(written, 2);
    assert!(provider_catalog_cache_path("com1").is_none());
    assert!(provider_catalog_cache_path("comx").is_some());
    assert!(cached_provider_catalog_status("../provider-model-catalog/openai").is_none());
    assert!(cached_provider_catalog_status("OpenAI").is_some());
}
