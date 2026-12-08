use super::*;

#[test]
fn ollama_vision_endpoint_uses_independent_env_precedence() {
    let _lock = tests::ENV_LOCK.lock().expect("env lock");
    let keys = [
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
        "HERMES_CLOUD_ESCALATION",
    ];
    let _guard = tests::EnvGuard::clear(&keys);

    // Default local Ollama vision endpoint needs no OpenAI key.
    std::env::set_var("VISION_PROVIDER", "ollama-local");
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
    std::env::set_var("AUXILIARY_VISION_BASE_URL", "http://127.0.0.1:11436/v1");
    std::env::set_var("OLLAMA_VISION_BASE_URL", "http://127.0.0.1:11435/v1/");
    std::env::set_var("OLLAMA_VISION_MODEL", "llama3.2-vision");
    let cfg = VisionEndpointConfig::from_env().expect("explicit ollama vision");
    assert_eq!(cfg.base_url, "http://127.0.0.1:11435/v1");
    assert_eq!(cfg.model, "llama3.2-vision");
}

#[test]
fn ollama_vision_env_never_switches_non_ollama_provider() {
    let _lock = tests::ENV_LOCK.lock().expect("env lock");
    let keys = [
        "AUXILIARY_VISION_PROVIDER",
        "AUXILIARY_VISION_BASE_URL",
        "AUXILIARY_VISION_API_KEY",
        "AUXILIARY_VISION_MODEL",
        "VISION_PROVIDER",
        "VISION_BASE_URL",
        "VISION_API_KEY",
        "VISION_MODEL",
        "OLLAMA_VISION_BASE_URL",
        "OLLAMA_VISION_MODEL",
        "HERMES_OPENAI_API_KEY",
        "OPENAI_API_KEY",
        "OPENAI_BASE_URL",
        "HERMES_CLOUD_ESCALATION",
    ];
    let _guard = tests::EnvGuard::clear(&keys);

    std::env::set_var("VISION_PROVIDER", "openai");
    std::env::set_var("OPENAI_API_KEY", "vision-fixture-value");
    std::env::set_var("OLLAMA_VISION_BASE_URL", "http://127.0.0.1:11435/v1");
    std::env::set_var("OLLAMA_VISION_MODEL", "llava");

    let cfg = VisionEndpointConfig::from_env().expect("openai vision");
    assert_eq!(cfg.provider, "openai");
    assert_eq!(cfg.base_url, "https://api.openai.com/v1");
    assert_eq!(cfg.model, "gpt-4o");
}

#[test]
fn vision_endpoint_enforces_cloud_escalation_never_for_all_providers() {
    let _lock = tests::ENV_LOCK.lock().expect("env lock");
    let keys = [
        "AUXILIARY_VISION_PROVIDER",
        "AUXILIARY_VISION_BASE_URL",
        "AUXILIARY_VISION_API_KEY",
        "AUXILIARY_VISION_MODEL",
        "VISION_PROVIDER",
        "VISION_BASE_URL",
        "VISION_API_KEY",
        "VISION_MODEL",
        "OLLAMA_VISION_BASE_URL",
        "OLLAMA_VISION_MODEL",
        "HERMES_CLOUD_ESCALATION",
    ];
    let _guard = tests::EnvGuard::clear(&keys);

    std::env::set_var("HERMES_CLOUD_ESCALATION", "never");
    std::env::set_var("VISION_PROVIDER", "ollama");
    std::env::set_var("OLLAMA_VISION_BASE_URL", "http://localhost:11435/v1");
    assert!(VisionEndpointConfig::from_env().is_ok());

    std::env::set_var("OLLAMA_VISION_BASE_URL", "http://[::1]:11435/v1");
    assert!(VisionEndpointConfig::from_env().is_ok());

    std::env::set_var("OLLAMA_VISION_BASE_URL", "https://remote-ollama.example/v1");
    let err = VisionEndpointConfig::from_env().unwrap_err();
    assert!(err.to_string().contains("cloud_escalation=never"));

    assert!(!is_strict_loopback_vision_url("not-a-url"));
    assert!(!is_strict_loopback_vision_url("ftp://127.0.0.1:11435/v1"));
    let userinfo_url = format!("http://{}@127.0.0.1:11435/v1", "alice");
    assert!(!is_strict_loopback_vision_url(&userinfo_url));
    assert!(!is_strict_loopback_vision_url("file:///etc/passwd"));
}
