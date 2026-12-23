use std::path::Path;

use serde_json::json;

use super::SafetyConfig;
use crate::{load_user_config_file, save_config_yaml, GatewayConfig};

fn load(home: &Path) -> Result<bool, String> {
    let config = crate::load_config_keeping_env(home.to_str()).unwrap();
    config.safety.allows_cloud()
}

#[test]
fn a_rule_is_allow_or_never_and_anything_else_is_an_error() {
    for (section, expected) in [
        (json!(null), Some(true)),
        (json!({}), Some(true)),
        (json!({"cloud_escalation": " Allow "}), Some(true)),
        (json!({"cloud_escalation": "NEVER"}), Some(false)),
        (json!({"cloud_escalation": "ask"}), Some(false)),
        (json!({"cloud_escalation": ""}), None),
        (json!({"cloud_escalation": null}), None),
        (json!({"cloud_escalation": false}), None),
        (json!("never"), None),
    ] {
        let safety: SafetyConfig = serde_json::from_value(section.clone()).unwrap();
        assert_eq!(safety.allows_cloud().ok(), expected, "{section}");
    }
}

#[test]
fn the_strictest_settings_file_holds() {
    const NEVER: &str = "safety: {cloud_escalation: never}\n";
    const ALLOW: &str = "safety: {cloud_escalation: allow}\n";
    for (user, overlay, expected) in [
        ("", "", Some(true)),
        ("max_turns: 9\n", ALLOW, Some(true)),
        (NEVER, ALLOW, Some(false)),
        (ALLOW, NEVER, Some(false)),
        ("safety:\n", "", None),
        ("", "safety: [unclosed\n", None),
        ("- a list\n", "", None),
        // One setting of the wrong type drops the file's other settings, but not its rule.
        (
            "safety: {cloud_escalation: never}\nmax_turns: many\n",
            "",
            Some(false),
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.yaml"), user).unwrap();
        std::fs::write(home.path().join("cli-config.yaml"), overlay).unwrap();
        assert_eq!(load(home.path()).ok(), expected, "{user:?} {overlay:?}");
    }
    let home = tempfile::tempdir().unwrap();
    let json = "{\n\t\"safety\": {\"cloud_escalation\": \"never\"}\n}";
    std::fs::write(home.path().join("gateway.json"), json).unwrap();
    std::fs::write(home.path().join("config.yaml"), ALLOW).unwrap();
    assert_eq!(load(home.path()), Ok(false), "gateway.json forbids it");
    let home = tempfile::tempdir().unwrap();
    assert_eq!(load(home.path()), Ok(true), "no settings file");
    std::fs::create_dir(home.path().join("config.yaml")).unwrap();
    assert!(load(home.path()).is_err(), "a file that cannot be opened");
}

#[test]
fn saving_the_settings_keeps_the_section() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.yaml");
    std::fs::write(&path, "safety: {cloud_escalation: never, other: 1}\n").unwrap();
    let mut config = load_user_config_file(&path).unwrap();
    config.max_turns = 9;
    save_config_yaml(&path, &config).unwrap();
    let saved: serde_json::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        saved["safety"],
        json!({"cloud_escalation": "never", "other": 1})
    );
    assert_eq!(load(home.path()), Ok(false));

    save_config_yaml(&path, &GatewayConfig::default()).unwrap();
    assert!(
        !std::fs::read_to_string(&path).unwrap().contains("safety"),
        "nothing to keep"
    );
}
