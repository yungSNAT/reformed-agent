use super::*;
use crate::test_env_lock::{lock, EnvGuard};

#[test]
fn force_preflight_explicit_env_overrides_provider() {
    if run_isolated("force_preflight_explicit_env_overrides_provider") {
        return;
    }

    let _l = lock();
    {
        let _g = EnvGuard::set("HERMES_FORCE_RUNTIME_AUTH_REFRESH", "false");
        assert!(!App::should_force_preflight_auth_refresh("nous"));
        assert!(!App::should_force_preflight_auth_refresh("qwen-oauth"));
    }
    {
        let _g = EnvGuard::set("HERMES_FORCE_RUNTIME_AUTH_REFRESH", "true");
        assert!(App::should_force_preflight_auth_refresh("openai"));
        assert!(App::should_force_preflight_auth_refresh("anthropic"));
    }
}

#[test]
fn force_preflight_defaults_by_provider_when_unset() {
    if run_isolated("force_preflight_defaults_by_provider_when_unset") {
        return;
    }

    let _l = lock();
    let _g = EnvGuard::remove("HERMES_FORCE_RUNTIME_AUTH_REFRESH");
    for p in [
        "nous",
        "qwen-oauth",
        "google-gemini-cli",
        "gemini-cli",
        "gemini-oauth",
    ] {
        assert!(App::should_force_preflight_auth_refresh(p), "{p}");
    }
    assert!(!App::should_force_preflight_auth_refresh("openai"));
    assert!(!App::should_force_preflight_auth_refresh(""));
}

#[test]
fn quorum_toolless_provider_fallback_env_toggle() {
    if run_isolated("quorum_toolless_provider_fallback_env_toggle") {
        return;
    }

    let _l = lock();
    {
        let _g = EnvGuard::set("HERMES_QUORUM_TOOLLESS_PROVIDER_FALLBACK", "false");
        assert!(!App::quorum_toolless_provider_fallback_enabled());
    }
    {
        let _g = EnvGuard::set("HERMES_QUORUM_TOOLLESS_PROVIDER_FALLBACK", "true");
        assert!(App::quorum_toolless_provider_fallback_enabled());
    }
    {
        let _g = EnvGuard::remove("HERMES_QUORUM_TOOLLESS_PROVIDER_FALLBACK");
        assert!(App::quorum_toolless_provider_fallback_enabled());
    }
}

#[test]
fn quorum_synthesis_tools_env_toggle() {
    if run_isolated("quorum_synthesis_tools_env_toggle") {
        return;
    }

    let _l = lock();
    {
        let _g = EnvGuard::set("HERMES_QUORUM_SYNTHESIS_TOOLS", "false");
        assert!(!App::quorum_synthesis_tools_enabled());
    }
    {
        let _g = EnvGuard::set("HERMES_QUORUM_SYNTHESIS_TOOLS", "true");
        assert!(App::quorum_synthesis_tools_enabled());
    }
    {
        let _g = EnvGuard::remove("HERMES_QUORUM_SYNTHESIS_TOOLS");
        assert!(App::quorum_synthesis_tools_enabled());
    }
}

#[test]
fn contextlattice_ui_status_env_toggle() {
    if run_isolated("contextlattice_ui_status_env_toggle") {
        return;
    }

    let _l = lock();
    for off in ["0", "false", "OFF", " no "] {
        let _g = EnvGuard::set("HERMES_CONTEXTLATTICE_UI_STATUS", off);
        assert!(!App::contextlattice_ui_status_enabled(), "{off}");
    }
    {
        let _g = EnvGuard::set("HERMES_CONTEXTLATTICE_UI_STATUS", "1");
        assert!(App::contextlattice_ui_status_enabled());
    }
    {
        let _g = EnvGuard::remove("HERMES_CONTEXTLATTICE_UI_STATUS");
        assert!(App::contextlattice_ui_status_enabled());
    }
}

/// Runs `test` of this module alone in a child test process; see
/// [`crate::test_env_lock::run_isolated`].
fn run_isolated(test: &str) -> bool {
    crate::test_env_lock::run_isolated(module_path!(), test)
}
