// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::env::VarError;
use std::path::Path;

use serde_json::json;

use super::{
    cloud_allowed, env_rule_allows_cloud, is_ollama_cloud_model, SafetyConfig, CLOUD_ESCALATION_ENV,
};
use crate::loader::tests::settings_files::clear_env;
use crate::managed_gateway::test_lock::ENV_LOCK;
use crate::{load_user_config_file, save_config_yaml, GatewayConfig};

/// Loading writes environment variables: hold [`ENV_LOCK`] to call this.
fn load(home: &Path) -> Result<bool, String> {
    clear_env();
    let config = crate::load_config_keeping_env(home.to_str()).unwrap();
    clear_env();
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
        (json!({"cloud_escalation": "bogus"}), None),
        (json!({"cloud_escalation": 7}), None),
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
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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

#[test]
fn a_call_may_leave_only_when_the_environment_and_every_file_allow_it() {
    const NEVER: &str = "safety: {cloud_escalation: never}\n";
    const ALLOW: &str = "safety: {cloud_escalation: allow}\n";
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (home, managed) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let keys = ["HERMES_HOME", "HERMES_MANAGED_DIR", CLOUD_ESCALATION_ENV];
    let saved = keys.map(|key| (key, std::env::var_os(key)));
    std::env::set_var("HERMES_HOME", home.path());
    std::env::set_var("HERMES_MANAGED_DIR", managed.path());
    let ask = |env: &str, user: &str, admin: &str| {
        std::env::set_var(CLOUD_ESCALATION_ENV, env);
        std::fs::write(home.path().join("config.yaml"), user).unwrap();
        std::fs::write(managed.path().join("config.yaml"), admin).unwrap();
        cloud_allowed()
    };
    let answers = [
        ask("", "", ""),
        ask("allow", ALLOW, ALLOW),
        ask("never", ALLOW, ALLOW),
        ask("", NEVER, ALLOW),
        ask("", ALLOW, NEVER),
        // The limit of the environment holds without the files.
        ask("never", "safety: {", ""),
    ];
    let unreadable = ask("allow", "safety: {", "");
    for (key, value) in saved {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    let expected = [true, true, false, false, false, false].map(Ok);
    assert_eq!(answers, expected);
    let reason = unreadable.unwrap_err();
    assert!(reason.contains("config.yaml"), "{reason}");
}

#[test]
fn an_unknown_word_in_the_environment_forbids_the_cloud() {
    for word in ["", " ", "allow", " ALLOW "] {
        assert!(env_rule_allows_cloud(Ok(word.to_string())), "{word:?}");
    }
    for word in ["never", "ask", "off", "disabled", "false", "0", "sometimes"] {
        assert!(!env_rule_allows_cloud(Ok(word.to_string())), "{word:?}");
    }
    assert!(env_rule_allows_cloud(Err(VarError::NotPresent)));
    let unreadable = VarError::NotUnicode("never".into());
    assert!(!env_rule_allows_cloud(Err(unreadable)));
}

#[test]
fn the_tag_tells_a_model_that_ollama_runs_in_its_cloud() {
    for model in [
        "gemma4:cloud",
        "gpt-oss:120b-cloud",
        "gemma4:CLOUD ",
        "ollama:gpt-oss:20b-cloud",
    ] {
        assert!(is_ollama_cloud_model(model), "{model}");
    }
    for model in [
        "",
        "gemma4",
        "cloud:7b",
        "my-cloud",
        "cloud-coder:7b-cloudy",
        "localhost:5000/team/my-cloud",
    ] {
        assert!(!is_ollama_cloud_model(model), "{model}");
    }
}
