// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::model_switch::seed_catalog_cache_for_test;
use crate::test_env_lock;

const LOCAL_URL_ENVS: &[&str] = &[
    "OLLAMA_BASE_URL",
    "LLAMA_CPP_BASE_URL",
    "VLLM_BASE_URL",
    "MLX_BASE_URL",
    "APPLE_ANE_BASE_URL",
    "SGLANG_BASE_URL",
    "TGI_BASE_URL",
    "LMSTUDIO_BASE_URL",
    "LMDEPLOY_BASE_URL",
    "LOCALAI_BASE_URL",
    "KOBOLDCPP_BASE_URL",
    "TEXT_GENERATION_WEBUI_BASE_URL",
    "TABBYAPI_BASE_URL",
];

fn setup_snapshot_env_and_seed_caches(home: &std::path::Path) -> test_env_lock::EnvGuard {
    let mut keys = vec![
        "HOME",
        "HERMES_HOME",
        "HERMES_AUTH_FILE",
        "HERMES_NOUS_OAUTH_FILE",
        "HERMES_PROVENANCE_SIGNING_KEY",
        "HERMES_HF_CATALOG_DISABLE_LIVE",
    ];
    keys.extend_from_slice(LOCAL_URL_ENVS);
    let guard = test_env_lock::EnvGuard::capture(&keys);
    std::env::set_var("HOME", home);
    std::env::set_var("HERMES_HOME", home);
    std::env::set_var("HERMES_AUTH_FILE", home.join("auth.json"));
    std::env::set_var("HERMES_NOUS_OAUTH_FILE", home.join("nous-oauth.json"));
    std::env::set_var(
        "HERMES_PROVENANCE_SIGNING_KEY",
        "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
    );
    std::env::set_var("HERMES_HF_CATALOG_DISABLE_LIVE", "1");
    for key in LOCAL_URL_ENVS {
        std::env::set_var(key, "disabled");
    }
    for slug in curated_provider_slugs() {
        if matches!(slug, "llama-cpp" | "mlx" | "localai" | "moa" | "coreweave") {
            continue;
        }
        let sample = if slug == "nous" {
            vec!["claude-opus-4-6".to_string()]
        } else {
            vec!["gemma".to_string()]
        };
        seed_catalog_cache_for_test(slug, &sample);
    }
    guard
}

#[test]
fn build_provider_route_candidate_scores_reasoning_context_and_nous_bonus() {
    let nous_reasoning = build_provider_route_candidate("nous", "claude-opus-4-6".to_string());
    assert!(nous_reasoning.supports_tools);
    assert!(nous_reasoning.supports_reasoning);
    assert!(nous_reasoning.context_window >= 128_000);
    assert!((nous_reasoning.score - 3.25).abs() < f64::EPSILON);

    let openai_reasoning = build_provider_route_candidate("openai", "claude-opus-4-6".to_string());
    assert!((openai_reasoning.score - 3.0).abs() < f64::EPSILON);

    let small_context = build_provider_route_candidate("ollama-local", "gemma".to_string());
    assert!(small_context.supports_tools);
    assert!(!small_context.supports_reasoning);
    assert!(small_context.context_window < 128_000);
    assert!((small_context.score - 1.0).abs() < f64::EPSILON);
}

#[tokio::test]
async fn provider_router_snapshot_deduplicates_local_probes_and_respects_limit() {
    let _lock = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = setup_snapshot_env_and_seed_caches(tmp.path());

    let shared_local = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": "deepseek-r1-local"}]
        })))
        .expect(1)
        .mount(&shared_local)
        .await;
    let shared_url = format!("{}/v1", shared_local.uri());
    for key in ["LLAMA_CPP_BASE_URL", "MLX_BASE_URL", "LOCALAI_BASE_URL"] {
        std::env::set_var(key, &shared_url);
    }

    let top_six = provider_router_snapshot(6).await;
    assert_eq!(top_six.len(), 6);
    assert_eq!(top_six[0].provider, "nous");
    assert_eq!(top_six[0].model, "claude-opus-4-6");
    assert!((top_six[0].score - 3.25).abs() < f64::EPSILON);
    shared_local.verify().await;

    let min_one = provider_router_snapshot(0).await;
    assert_eq!(min_one.len(), 1);
    assert_eq!(min_one[0].provider, "nous");
}
