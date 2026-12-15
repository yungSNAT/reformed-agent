// Coverage tests for the private helpers in `model_switch::live_catalog`.

use super::*;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// Provider names that no lookup table recognises.
const UNKNOWN_PROVIDERS: [&str; 3] = ["definitely-not-a-provider", "", "   "];

#[tokio::test]
async fn model_catalog_filters_ids_and_returns_empty_on_failures() {
    let server = MockServer::start().await;
    let timeout = std::time::Duration::from_secs(5);
    let policy = live_catalog_http_policy();
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"id": " Zeta-vision "},
                {"id": "zeta-VISION"},
                {"id": "   "},
                {"id": 42},
                {"owner": "fixture"},
                {"id": "beta"}
            ]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let ep = crate::auth_http::validate_http_url(&format!("{}/models", server.uri()), false).unwrap();
    let ids = fetch_model_catalog_ids_with_policy(&ep, None, &policy).await;
    assert_eq!(ids, ["Zeta-vision", "beta"]);

    for (route, response) in [
        (
            "/unavailable",
            ResponseTemplate::new(503).set_body_json(json!({"data": [{"id": "not-available"}]})),
        ),
        (
            "/invalid-json",
            ResponseTemplate::new(200).set_body_string("invalid JSON"),
        ),
        (
            "/invalid-data",
            ResponseTemplate::new(200).set_body_json(json!({"data": false})),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        let ep = crate::auth_http::validate_http_url(&format!("{}{route}", server.uri()), false)
            .unwrap();
        let models = fetch_model_catalog_ids_with_policy(&ep, None, &policy).await;
        assert!(models.is_empty(), "{route} returned {models:?}");
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let disconnect = async {
        let (socket, _) = tokio::time::timeout(timeout, listener.accept())
            .await
            .unwrap()
            .unwrap();
        drop(socket);
    };
    let ep = crate::auth_http::validate_http_url(&format!("http://{addr}/models"), false).unwrap();
    let (models, ()) = tokio::join!(
        fetch_model_catalog_ids_with_policy(&ep, None, &policy),
        disconnect
    );
    assert!(models.is_empty());
    server.verify().await;
}

fn set_env(name: &str, value: &str) {
    std::env::set_var(name, value);
}

fn remove_env(name: &str) {
    // `remove_var` is unsafe in edition 2024 and safe in earlier editions.
    std::env::remove_var(name);
}

fn restore_env(name: &str, previous: Option<String>) {
    match previous {
        Some(value) => set_env(name, &value),
        None => remove_env(name),
    }
}

#[test]
fn unknown_provider_has_no_default_base_url() {
    if run_isolated("unknown_provider_has_no_default_base_url") {
        return;
    }

    for provider in UNKNOWN_PROVIDERS {
        assert_eq!(local_provider_default_base_url(provider), None);
    }
}

#[test]
fn unknown_provider_has_no_base_url_env_var() {
    if run_isolated("unknown_provider_has_no_base_url_env_var") {
        return;
    }

    for provider in UNKNOWN_PROVIDERS {
        assert_eq!(local_provider_base_url_env_var(provider), None);
    }
}

#[test]
fn unknown_provider_has_no_api_key() {
    if run_isolated("unknown_provider_has_no_api_key") {
        return;
    }

    for provider in UNKNOWN_PROVIDERS {
        assert_eq!(local_provider_api_key(provider), None);
    }
}

#[test]
fn unknown_provider_has_no_resolved_base_url() {
    if run_isolated("unknown_provider_has_no_resolved_base_url") {
        return;
    }

    assert_eq!(
        local_provider_resolved_base_url("definitely-not-a-provider"),
        None
    );
    assert!(!is_local_openai_compatible_provider(
        "definitely-not-a-provider"
    ));
}

#[test]
fn unknown_provider_has_no_catalog_credentials() {
    if run_isolated("unknown_provider_has_no_catalog_credentials") {
        return;
    }

    assert_eq!(
        openai_compatible_catalog_credentials("definitely-not-a-provider"),
        None
    );
    assert_eq!(openai_compatible_catalog_credentials(""), None);
}

#[test]
fn deepinfra_catalog_credentials_use_env_token_and_base_url() {
    if run_isolated("deepinfra_catalog_credentials_use_env_token_and_base_url") {
        return;
    }

    let prev_key = std::env::var("DEEPINFRA_API_KEY").ok();
    let prev_base = std::env::var("DEEPINFRA_BASE_URL").ok();

    // Token set, base URL unset: the default DeepInfra endpoint is used and
    // the token is trimmed.
    set_env("DEEPINFRA_API_KEY", "  deepinfra-token  ");
    remove_env("DEEPINFRA_BASE_URL");
    let default_result = openai_compatible_catalog_credentials("deepinfra");

    // An explicit base URL overrides the default; raw padding is preserved for URL validation.
    set_env("DEEPINFRA_BASE_URL", "https://example.invalid/v1");
    let override_result = openai_compatible_catalog_credentials("deepinfra");

    // Empty base URL falls back to the default, whereas whitespace-only is preserved to fail closed.
    set_env("DEEPINFRA_BASE_URL", "");
    let empty_base_result = openai_compatible_catalog_credentials("deepinfra");
    set_env("DEEPINFRA_BASE_URL", "  https://example.invalid/v1\n");
    let padded_base_result = openai_compatible_catalog_credentials("deepinfra");

    // Without a token there are no credentials, whatever the base URL.
    remove_env("DEEPINFRA_API_KEY");
    let missing_token_result = openai_compatible_catalog_credentials("deepinfra");

    // Restore before asserting so a failure cannot leak env changes.
    restore_env("DEEPINFRA_API_KEY", prev_key);
    restore_env("DEEPINFRA_BASE_URL", prev_base);

    assert_eq!(
        default_result,
        Some((
            "https://api.deepinfra.com/v1/openai".to_string(),
            "deepinfra-token".to_string()
        ))
    );
    assert_eq!(
        override_result,
        Some((
            "https://example.invalid/v1".to_string(),
            "deepinfra-token".to_string()
        ))
    );
    assert_eq!(
        empty_base_result,
        Some((
            "https://api.deepinfra.com/v1/openai".to_string(),
            "deepinfra-token".to_string()
        ))
    );
    let (padded_url, _) = padded_base_result.expect("raw padded base URL preserved");
    assert!(validated_catalog_endpoint(&padded_url, &[]).is_err());
    assert_eq!(missing_token_result, None);
}

#[test]
fn openai_compatible_models_url_trims_trailing_slashes() {
    if run_isolated("openai_compatible_models_url_trims_trailing_slashes") {
        return;
    }

    assert_eq!(
        openai_compatible_models_url("https://api.deepinfra.com/v1/openai///"),
        "https://api.deepinfra.com/v1/openai/models?output_modalities=all"
    );
}

/// Re-runs one test of this module alone in a child test process with the isolation marker set,
/// because these tests change process-wide state. Returns true in the parent (which then returns)
/// once the child passed, and false inside the child, which runs the test body.
fn run_isolated(test: &str) -> bool {
    if std::env::var_os("HERMES_COVERAGE_GEN_ISOLATED").is_some() {
        return false;
    }
    let path = format!("{}::{test}", module_path!());
    let name = path
        .split_once("::")
        .map_or(path.as_str(), |(_, rest)| rest);
    let out = std::process::Command::new(std::env::current_exe().expect("test binary")) // nosemgrep: rust.lang.security.current-exe.current-exe
        .args([name, "--exact", "--test-threads=1", "--nocapture"])
        .env("HERMES_COVERAGE_GEN_ISOLATED", "1")
        .output()
        .expect("run the isolated test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "isolated test {name} failed:\n{stdout}\n{stderr}"
    );
    true
}

#[tokio::test]
async fn catalog_cache_and_nous_fallback_cover_edge_branches() {
    if run_isolated("catalog_cache_and_nous_fallback_cover_edge_branches") {
        return;
    }

    let sandbox = tempfile::tempdir().unwrap();
    let prev_home = std::env::var("HERMES_HOME").ok();
    let prev_key = std::env::var("HERMES_PROVENANCE_SIGNING_KEY").ok();
    let prev_nous_key = std::env::var("NOUS_API_KEY").ok();
    let prev_nous_url = std::env::var("NOUS_INFERENCE_BASE_URL").ok();

    // Exercise restore_env(Some(...)) explicitly.
    set_env("HERMES_PROVENANCE_SIGNING_KEY", "not-hex");
    restore_env(
        "HERMES_PROVENANCE_SIGNING_KEY",
        Some("still-not-hex".to_string()),
    );

    // parse_hex_key edge cases: empty & too short.
    assert!(parse_hex_key("   ").is_none());
    assert!(parse_hex_key("deadbeef").is_none());

    // write_by_rename edge cases: no parent & missing dir.
    assert!(!write_by_rename(std::path::Path::new(""), b"x"));
    assert!(!write_by_rename(
        &sandbox.path().join("missing-dir").join("f.json"),
        b"x"
    ));

    // When auth dir is blocked by a regular file, ensure_provenance_key and persist fail cleanly.
    let blocked_home = sandbox.path().join("blocked");
    std::fs::create_dir_all(&blocked_home).unwrap();
    std::fs::write(blocked_home.join("auth"), b"not-a-dir").unwrap();
    set_env("HERMES_HOME", blocked_home.to_str().unwrap());
    assert!(ensure_provenance_key().is_none());
    persist_provider_catalog_cache("openai", &["m1".to_string()]);
    struct FailingCacheSerialize;
    impl serde::Serialize for FailingCacheSerialize {
        fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("forced serialize error"))
        }
    }
    let tmp_cache = sandbox.path().join("ser_fail.json");
    let tmp_sig = sandbox.path().join("ser_fail.sig.json");
    assert!(!persist_catalog_cache_record(
        &tmp_cache,
        &tmp_sig,
        &FailingCacheSerialize,
        sign_cache_payload,
    ));
    assert!(!persist_catalog_cache_record(
        &tmp_cache,
        &tmp_sig,
        &0u8,
        |_| Some(FailingCacheSerialize),
    ));

    // Valid HERMES_HOME with invalid provenance.key on disk falls back to generating a new key.
    let home = sandbox.path().join("home");
    std::fs::create_dir_all(home.join("auth")).unwrap();
    std::fs::write(home.join("auth").join("provenance.key"), "bad-key").unwrap();
    set_env("HERMES_HOME", home.to_str().unwrap());
    let key = ensure_provenance_key().expect("generated provenance key");
    assert_eq!(key.len(), 32);

    // Helper to write a signed cache record with custom fields.
    let write_signed = |provider: &str, record: &ProviderCatalogCacheRecord| {
        let cache_path = provider_catalog_cache_path(provider).unwrap();
        let sig_path = provider_catalog_signature_path(provider).unwrap();
        std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
        let payload = serde_json::to_vec_pretty(record).unwrap();
        let sig = sign_cache_payload(&payload).unwrap();
        std::fs::write(&cache_path, &payload).unwrap();
        std::fs::write(&sig_path, serde_json::to_vec_pretty(&sig).unwrap()).unwrap();
    };

    // Expired cache (> TTL) returns None.
    write_signed(
        "openai",
        &ProviderCatalogCacheRecord {
            version: PROVIDER_CATALOG_CACHE_VERSION,
            provider: "openai".to_string(),
            generated_at: "2020-01-01T00:00:00Z".to_string(),
            models: vec!["old".to_string()],
        },
    );
    assert!(load_provider_catalog_cache("openai").is_none());

    // Wrong version returns None.
    write_signed(
        "openai",
        &ProviderCatalogCacheRecord {
            version: PROVIDER_CATALOG_CACHE_VERSION + 1,
            provider: "openai".to_string(),
            generated_at: hermes_core::time::now_rfc3339(),
            models: vec!["v2".to_string()],
        },
    );
    assert!(load_provider_catalog_cache("openai").is_none());

    // Mismatched provider returns None.
    write_signed(
        "openai",
        &ProviderCatalogCacheRecord {
            version: PROVIDER_CATALOG_CACHE_VERSION,
            provider: "anthropic".to_string(),
            generated_at: hermes_core::time::now_rfc3339(),
            models: vec!["other".to_string()],
        },
    );
    assert!(load_provider_catalog_cache("openai").is_none());

    // clear_provider_catalog_cache returns Err(Io) when cache path is a directory.
    let _ = clear_provider_catalog_cache("openai").unwrap();
    let cache_dir_as_file = provider_catalog_cache_path("openai").unwrap();
    std::fs::create_dir_all(&cache_dir_as_file).unwrap();
    assert!(clear_provider_catalog_cache("openai").is_err());
    std::fs::remove_dir(&cache_dir_as_file).unwrap();

    // Nous fallback reads access_token from auth.json when NOUS_API_KEY and agent_key are absent.
    remove_env("NOUS_API_KEY");
    remove_env("NOUS_INFERENCE_BASE_URL");
    let auth_json = serde_json::json!({
        "providers": {
            "nous": {
                "access_token": "nous-fallback-token"
            }
        }
    });
    std::fs::write(home.join("auth.json"), auth_json.to_string()).unwrap();
    let resolved = resolve_nous_catalog_endpoint_and_token().await;
    assert_eq!(
        resolved.as_ref().map(|(_, tok)| tok.as_str()),
        Some("nous-fallback-token")
    );

    restore_env("HERMES_HOME", prev_home);
    restore_env("HERMES_PROVENANCE_SIGNING_KEY", prev_key);
    restore_env("NOUS_API_KEY", prev_nous_key);
    restore_env("NOUS_INFERENCE_BASE_URL", prev_nous_url);
}
