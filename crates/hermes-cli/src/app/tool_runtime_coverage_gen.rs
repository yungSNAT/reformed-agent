use super::*;
use crate::test_env_lock::EnvGuard;

fn config_with_provider_model(provider: &str, model: &str) -> GatewayConfig {
    let mut config = GatewayConfig::default();
    config
        .llm_providers
        .entry(provider.to_string())
        .or_default()
        .model = Some(model.to_string());
    config
}

#[test]
fn resolve_startup_model_empty_defaults_to_gpt() {
    if run_isolated("resolve_startup_model_empty_defaults_to_gpt") {
        return;
    }

    let config = GatewayConfig::default();
    assert_eq!(resolve_startup_model(&config, ""), "gpt-5.5");
    assert_eq!(resolve_startup_model(&config, "   "), "gpt-5.5");
}

#[test]
fn resolve_startup_model_uses_qualified_provider_runtime_model() {
    if run_isolated("resolve_startup_model_uses_qualified_provider_runtime_model") {
        return;
    }

    let config = config_with_provider_model("nous", "custom:model-x");
    assert_eq!(resolve_startup_model(&config, "nous"), "custom:model-x");
    assert_eq!(resolve_startup_model(&config, "NOUS"), "custom:model-x");
}

#[test]
fn resolve_startup_model_prefixes_bare_provider_runtime_model() {
    if run_isolated("resolve_startup_model_prefixes_bare_provider_runtime_model") {
        return;
    }

    let config = config_with_provider_model("nous", "hermes-4");
    assert_eq!(resolve_startup_model(&config, "nous"), "nous:hermes-4");
}

#[test]
fn resolve_startup_model_ignores_runtime_model_equal_to_provider() {
    if run_isolated("resolve_startup_model_ignores_runtime_model_equal_to_provider") {
        return;
    }

    let config = config_with_provider_model("nous", "NOUS");
    assert_eq!(resolve_startup_model(&config, "nous"), "nous");
    let empty = config_with_provider_model("nous", "   ");
    assert_eq!(resolve_startup_model(&empty, "nous"), "nous");
}

#[test]
fn sync_runtime_model_env_blank_model_is_noop() {
    if run_isolated("sync_runtime_model_env_blank_model_is_noop") {
        return;
    }

    let before_model = std::env::var_os("HERMES_MODEL");
    let before_provider = std::env::var_os("HERMES_INFERENCE_PROVIDER");
    let config = GatewayConfig::default();
    sync_runtime_model_env(&config, "   ");
    assert_eq!(std::env::var_os("HERMES_MODEL"), before_model);
    assert_eq!(
        std::env::var_os("HERMES_INFERENCE_PROVIDER"),
        before_provider
    );
}

#[test]
fn parse_bool_env_recognises_values() {
    if run_isolated("parse_bool_env_recognises_values") {
        return;
    }

    for value in ["1", "true", "YES", " on "] {
        assert_eq!(parse_bool_env(value), Some(true), "value {value:?}");
    }
    for value in ["0", "False", "no", " OFF "] {
        assert_eq!(parse_bool_env(value), Some(false), "value {value:?}");
    }
    assert_eq!(parse_bool_env("maybe"), None);
    assert_eq!(parse_bool_env(""), None);
}

#[test]
fn default_pet_settings_reads_environment() {
    if run_isolated("default_pet_settings_reads_environment") {
        return;
    }

    let _restore = [
        "HERMES_PET",
        "HERMES_PET_SPECIES",
        "HERMES_PET_MOOD",
        "HERMES_PET_DOCK",
        "HERMES_PET_TICK_MS",
    ]
    .map(EnvGuard::remove);

    std::env::set_var("HERMES_PET", "yes");
    std::env::set_var("HERMES_PET_SPECIES", "cat");
    std::env::set_var("HERMES_PET_MOOD", "happy");
    std::env::set_var("HERMES_PET_DOCK", " LEFT ");
    std::env::set_var("HERMES_PET_TICK_MS", " 250 ");

    let settings = default_pet_settings();
    let expected = PetSettings {
        enabled: true,
        species: "cat".to_string(),
        mood: "happy".to_string(),
        dock: PetDock::Left,
        tick_ms: 250,
    }
    .normalized();
    assert_eq!(settings.enabled, expected.enabled);
    assert_eq!(settings.species, expected.species);
    assert_eq!(settings.mood, expected.mood);
    assert_eq!(settings.tick_ms, expected.tick_ms);
    assert!(matches!(settings.dock, PetDock::Left));

    std::env::set_var("HERMES_PET", "maybe");
    std::env::remove_var("HERMES_PET_SPECIES");
    std::env::remove_var("HERMES_PET_MOOD");
    std::env::set_var("HERMES_PET_DOCK", "right");
    std::env::set_var("HERMES_PET_TICK_MS", "abc");

    let settings = default_pet_settings();
    let expected = PetSettings {
        dock: PetDock::Right,
        ..PetSettings::default()
    }
    .normalized();
    assert_eq!(settings.enabled, expected.enabled);
    assert_eq!(settings.species, expected.species);
    assert_eq!(settings.mood, expected.mood);
    assert_eq!(settings.tick_ms, expected.tick_ms);
    assert!(matches!(settings.dock, PetDock::Right));
}

#[test]
fn persist_pet_settings_reports_io_failures() {
    if run_isolated("persist_pet_settings_reports_io_failures") {
        return;
    }

    let _restore = ["HERMES_HOME"].map(EnvGuard::remove);

    // Directory creation failure: home lives beneath a regular file.
    let file = tempfile::NamedTempFile::new().expect("temp file");
    let bad_home = file.path().join("sub");
    std::env::set_var("HERMES_HOME", &bad_home);
    assert_eq!(pet_settings_path(), bad_home.join("pet.json"));
    let err = persist_pet_settings(&PetSettings::default()).expect_err("must fail");
    assert!(
        matches!(err, AgentError::Io(ref m) if m.contains("Failed to create pet settings directory")),
        "{err:?}"
    );

    // Write failure: pet.json is a directory.
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::create_dir_all(dir.path().join("pet.json")).expect("create pet.json dir");
    std::env::set_var("HERMES_HOME", dir.path());
    assert_eq!(pet_settings_path(), dir.path().join("pet.json"));
    let err = persist_pet_settings(&PetSettings::default()).expect_err("must fail");
    assert!(
        matches!(err, AgentError::Io(ref m) if m.contains("Failed to persist pet settings")),
        "{err:?}"
    );
}

/// Runs `test` of this module alone in a child test process; see
/// [`crate::test_env_lock::run_isolated`].
fn run_isolated(test: &str) -> bool {
    crate::test_env_lock::run_isolated(module_path!(), test)
}
