//! C2C-1 thin harness presentation profile and turn_resource_meter config tests.

use hermes_config::{
    DisplayConfig, GatewayConfig, HarnessConfig, HarnessPresentationProfile, PromptProfile,
};

#[test]
fn harness_presentation_profile_resolves_conservatively_and_trims_nothing_by_default() {
    assert!(HarnessConfig::default().is_default());
    assert_eq!(
        HarnessPresentationProfile::Full.resolve_prompt_profile("gpt-6", PromptProfile::Standard),
        PromptProfile::Standard
    );
    assert_eq!(
        HarnessPresentationProfile::Full.resolve_prompt_profile("gpt-6", PromptProfile::Minimal),
        PromptProfile::Minimal
    );
    assert_eq!(
        HarnessPresentationProfile::Thin
            .resolve_prompt_profile("unknown-local-model", PromptProfile::Standard),
        PromptProfile::Minimal
    );
    assert_eq!(
        HarnessPresentationProfile::Auto
            .resolve_prompt_profile("anthropic/claude-opus-4.6", PromptProfile::Standard),
        PromptProfile::Minimal
    );
    assert_eq!(
        HarnessPresentationProfile::Auto
            .resolve_prompt_profile("ollama/qwen2.5-coder:7b", PromptProfile::Standard),
        PromptProfile::Standard
    );

    for p in [
        HarnessPresentationProfile::Full,
        HarnessPresentationProfile::Thin,
        HarnessPresentationProfile::Auto,
    ] {
        assert!(p.trimmed_tool_allowlist().is_empty());
    }
}

#[test]
fn yaml_roundtrip_for_harness_profile_and_turn_resource_meter() {
    let default_cfg = GatewayConfig::default();
    assert_eq!(
        default_cfg.harness.profile,
        HarnessPresentationProfile::Full
    );
    assert!(!default_cfg.display.turn_resource_meter);

    let cfg: GatewayConfig =
        serde_yaml::from_str("harness:\n  profile: thin\ndisplay:\n  turn_resource_meter: true\n")
            .unwrap();
    assert_eq!(cfg.harness.profile, HarnessPresentationProfile::Thin);
    assert!(!cfg.harness.is_default());
    assert!(cfg.display.turn_resource_meter);

    let display: DisplayConfig = serde_yaml::from_str("turn_resource_meter: false\n").unwrap();
    assert!(!display.turn_resource_meter);
}
