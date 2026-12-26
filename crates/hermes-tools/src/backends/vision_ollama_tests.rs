// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

const OLLAMA_VISION_ENV_KEYS: &[&str] = &[
    "AUXILIARY_VISION_PROVIDER",
    "AUXILIARY_VISION_BASE_URL",
    "AUXILIARY_VISION_API_KEY",
    "AUXILIARY_VISION_MODEL",
    "VISION_PROVIDER",
    "VISION_BASE_URL",
    "VISION_API_KEY",
    "VISION_MODEL",
    "OLLAMA_BASE_URL",
    "OLLAMA_API_KEY",
    "OLLAMA_VISION_BASE_URL",
    "OLLAMA_VISION_MODEL",
    "HERMES_OPENAI_API_KEY",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENROUTER_API_KEY",
    "HERMES_CLOUD_ESCALATION",
];

#[test]
fn ollama_vision_endpoint_uses_independent_env_precedence() {
    let _lock = crate::test_env::lock_env();
    let _guard = tests::EnvGuard::clear(OLLAMA_VISION_ENV_KEYS);

    // Default local Ollama vision endpoint needs no OpenAI key and ignores ambient OPENAI_API_KEY.
    std::env::set_var("VISION_PROVIDER", "ollama-local");
    std::env::set_var("OPENAI_API_KEY", "openai-ambient-ignored-by-ollama");
    let cfg = VisionEndpointConfig::from_env().expect("default ollama vision");
    assert_eq!(cfg.provider, "ollama");
    assert_eq!(cfg.base_url, "http://127.0.0.1:11434/v1");
    assert_eq!(cfg.model, "llava");
    assert_eq!(cfg.api_key, "ollama");

    // Compatible Ollama chat URL is used as fallback when vision URL is unset.
    std::env::set_var("OLLAMA_BASE_URL", "http://127.0.0.1:11434/v1/");
    let cfg = VisionEndpointConfig::from_env().expect("chat fallback ollama vision");
    assert_eq!(cfg.base_url, "http://127.0.0.1:11434/v1");

    // Explicit OLLAMA_VISION_* overrides both OLLAMA_BASE_URL and AUXILIARY_VISION_*.
    std::env::set_var("OLLAMA_API_KEY", "ollama-custom-token");
    std::env::set_var("OPENAI_API_KEY", "openai-must-not-leak-to-ollama");
    std::env::set_var("AUXILIARY_VISION_BASE_URL", "http://127.0.0.1:11436/v1");
    std::env::set_var("OLLAMA_VISION_BASE_URL", "http://127.0.0.1:11435/v1/");
    std::env::set_var("OLLAMA_VISION_MODEL", "llama3.2-vision");
    let cfg = VisionEndpointConfig::from_env().expect("explicit ollama vision");
    assert_eq!(cfg.base_url, "http://127.0.0.1:11435/v1");
    assert_eq!(cfg.model, "llama3.2-vision");
    assert_eq!(cfg.api_key, "ollama-custom-token");
}

#[test]
fn ollama_vision_env_never_switches_non_ollama_provider() {
    let _lock = crate::test_env::lock_env();
    let _guard = tests::EnvGuard::clear(OLLAMA_VISION_ENV_KEYS);

    std::env::set_var("VISION_PROVIDER", "openai");
    std::env::set_var("OPENAI_API_KEY", "vision-fixture-value");
    std::env::set_var("OLLAMA_API_KEY", "ollama-must-not-leak-to-openai");
    std::env::set_var("OLLAMA_VISION_BASE_URL", "http://127.0.0.1:11435/v1");
    std::env::set_var("OLLAMA_VISION_MODEL", "llava");

    let cfg = VisionEndpointConfig::from_env().expect("openai vision");
    assert_eq!(cfg.provider, "openai");
    assert_eq!(cfg.api_key, "vision-fixture-value");
    assert_eq!(cfg.base_url, "https://api.openai.com/v1");
    assert_eq!(cfg.model, "gpt-4o");
}

use crate::cloud_guard::tests::{assert_refused, stand_in, with_cloud_forbidden, ELSEWHERE};

async fn ask_about_an_image(backend: OpenAiVisionBackend) -> Result<String, ToolError> {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("dot.png");
    tokio::fs::write(&image, b"\x89PNG\r\n\x1a\n")
        .await
        .unwrap();
    backend.analyze(image.to_str().unwrap(), "describe").await
}

#[test]
fn a_forbidden_cloud_leaves_only_a_vision_service_on_this_computer() {
    for vars in [
        [("VISION_PROVIDER", "openai"), ("OPENAI_API_KEY", "fixture")],
        [
            ("VISION_PROVIDER", "openrouter"),
            ("OPENROUTER_API_KEY", "fixture"),
        ],
        [
            ("AUXILIARY_VISION_BASE_URL", ELSEWHERE),
            ("AUXILIARY_VISION_API_KEY", "fixture"),
        ],
        [
            ("VISION_PROVIDER", "ollama"),
            ("OLLAMA_VISION_BASE_URL", ELSEWHERE),
        ],
        [
            ("VISION_PROVIDER", "ollama"),
            ("OLLAMA_VISION_MODEL", "qwen3-vl:235b-cloud"),
        ],
    ] {
        with_cloud_forbidden(&vars, async {
            let backend = OpenAiVisionBackend::from_env().unwrap();
            assert_refused(ask_about_an_image(backend).await);
        });
    }
}

#[test]
fn a_vision_service_on_this_computer_answers_when_the_cloud_is_forbidden() {
    with_cloud_forbidden(&[], async {
        let server = stand_in(json!({"choices": [{"message": {"content": "A dot."}}]})).await;
        let backend = OpenAiVisionBackend::new("k".into(), server.uri(), "llava".into());
        assert_eq!(ask_about_an_image(backend).await.unwrap(), "A dot.");
    });
}
