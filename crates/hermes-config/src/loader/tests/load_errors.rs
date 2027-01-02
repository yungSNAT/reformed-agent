// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::i18n::tests::with_logs;

/// Holds the words that serde puts before the type it expected.
const VALUE: &str = "made-up, expected value-77";

#[test]
fn a_single_platform_user_id_needs_a_list_without_echoing_the_input() {
    for (field, value) in [
        ("allowed_users", "987654321"),
        ("allowed_users", "'987654321'"),
        ("admin_users", VALUE),
    ] {
        let text = format!("platforms:\n  telegram:\n    {field}: {value}\n");
        let error = user_config_from_text(&text).unwrap_err().to_string();
        assert_eq!(
            error,
            format!(
                r#"Parse error: platforms.telegram.{field}: expected a list of user IDs (even one ID needs brackets, e.g. ["<your ID>"])"#
            )
        );
    }

    let (_, config) = user_config_from_text(
        "platforms:\n  telegram:\n    allowed_users: [\"123456789\"]\n    admin_users: []\n",
    )
    .unwrap();
    let telegram = &config.platforms["telegram"];
    assert_eq!(telegram.allowed_users, ["123456789"]);
    assert!(telegram.admin_users.is_empty());

    let json = tempfile::tempdir().unwrap();
    let path = json.path().join("gateway.json");
    std::fs::write(
        &path,
        r#"{"platforms":{"telegram":{"allowed_users":987654321}}}"#,
    )
    .unwrap();
    let error = load_from_json(&path).unwrap_err().to_string();
    assert!(error.contains("platforms.telegram.allowed_users: expected a list of user IDs"));
    assert!(error.contains("at line 1 column"));
    assert!(!error.contains("987654321"));
}

#[test]
fn a_value_of_the_wrong_type_is_named_by_key_and_expected_type() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = dir.path().join("config.yaml");
    for (text, expected) in [
        (format!("max_turns: '{VALUE}'\n"), "max_turns: expected u32"),
        (
            "auxiliary:\n  title:\n    api_key: 77001\n".to_string(),
            "auxiliary.title.api_key: expected string or null",
        ),
        (
            "auxiliary:\n  title:\n    provider: 77001\n".to_string(),
            "auxiliary.title.provider: expected provider string or null",
        ),
        (
            "long: 184467440737095516160\n".to_string(),
            "long: expected any YAML value at line 1 column 7",
        ),
        (
            "a: *missing\n".to_string(),
            "a: unknown anchor at line 1 column 4",
        ),
        (
            format!("model_switch:\n  persist_switch_by_default: '{VALUE}'\n"),
            "model_switch.persist_switch_by_default: expected a bool or a bool-like string",
        ),
        (
            "mcp_servers: [{}]\n".to_string(),
            "mcp_servers[0]: missing field `name`",
        ),
        (VALUE.to_string(), "expected struct GatewayConfig"),
    ] {
        std::fs::write(&yaml, text).unwrap();
        let error = load_from_yaml(&yaml).unwrap_err().to_string();
        assert_eq!(error, format!("Parse error: {expected}"));
    }
    assert_eq!(
        safe_parse_fault(&format!("unknown variant `{VALUE}`, there are no variants")).as_deref(),
        None
    );
    assert_eq!(
        safe_parse_fault(&format!("unknown field `{VALUE}`, there are no fields")).as_deref(),
        None
    );
    assert_eq!(
        safe_parse_fault(&format!("unknown field `{VALUE}`, expected `max_turns`")).as_deref(),
        Some("expected `max_turns`")
    );
    assert_eq!(
        safe_parse_fault("invalid length 1, expected a sequence").as_deref(),
        Some("expected a sequence")
    );
    assert_eq!(
        safe_parse_fault(&format!("custom error quoting {VALUE}")).as_deref(),
        None
    );
    assert_eq!(
        safe_parse_fault("duplicate field `max_turns`").as_deref(),
        Some("duplicate field `max_turns`")
    );
    assert_eq!(
        safe_parse_fault("trailing characters at line 1 column 18").as_deref(),
        Some("trailing characters at line 1 column 18")
    );

    std::fs::write(&yaml, format!("api_key: [{VALUE}\n")).unwrap();
    let error = load_from_yaml(&yaml).unwrap_err().to_string();
    assert!(
        error.contains("did not find expected ',' or ']'"),
        "{error}"
    );
    assert!(error.contains("at line 2 column 1"), "{error}");
    assert!(!error.contains("value-77"), "{error}");

    std::fs::write(&yaml, format!("{VALUE}: 1\n{VALUE}: 2\n")).unwrap();
    let error = load_from_yaml(&yaml).unwrap_err().to_string();
    assert_eq!(error, "Parse error: invalid value");

    let json = dir.path().join("gateway.json");
    for (text, expected) in [
        (
            format!(r#"{{"max_turns": "{VALUE}"}}"#),
            "max_turns: expected u32 at line 1 column 42",
        ),
        (
            r#"{"max_turns": 7} 8"#.to_string(),
            "trailing characters at line 1 column 18",
        ),
    ] {
        std::fs::write(&json, text).unwrap();
        let error = load_from_json(&json).unwrap_err().to_string();
        assert_eq!(error, format!("Parse error: {expected}"));
    }

    for (text, expected) in [
        (
            format!(r#"{{"api_key": "{VALUE}", "a": [1,}}"#),
            "expected value at line 1 column ",
        ),
        (
            format!(r#"{{"api_key": "{VALUE}", "a": [1"#),
            "EOF while parsing a list at line 1 column ",
        ),
    ] {
        std::fs::write(&json, text).unwrap();
        let error = load_from_json(&json).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("value-77"), "{error}");
    }
}

#[test]
fn a_config_yaml_behind_a_byte_order_mark_loads_and_saves() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(&path, "\u{feff}model: custom:mock\nmax_turns: 12\n").unwrap();
    assert_eq!(load_from_yaml(&path).unwrap().max_turns, 12);
    let (keys, values) = read_config_views(&path).unwrap().unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(values["model"], "custom:mock");

    set_user_config_value(dir.path(), "max_turns", "9").unwrap();
    let saved = load_from_yaml(&path).unwrap();
    assert_eq!(saved.model.as_deref(), Some("custom:mock"));
    assert_eq!(saved.max_turns, 9);

    std::fs::write(&path, "\u{feff}").unwrap();
    assert!(read_config_views(&path).unwrap().is_none());
}

#[test]
fn the_warning_for_a_skipped_file_leaves_the_value_out() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_managed_scope_test_env();
    let home = tempfile::tempdir().unwrap();
    let managed = tempfile::tempdir().unwrap();
    let config = home.path().join("config.yaml");
    for dir in [&home, &managed] {
        std::fs::write(
            dir.path().join("config.yaml"),
            format!("max_turns: '{VALUE}'\n"),
        )
        .unwrap();
    }
    set_test_env("HERMES_MANAGED_DIR", managed.path());
    let (loaded, logs) = with_logs(|| load_config(home.path().to_str()));
    clear_managed_scope_test_env();

    loaded.unwrap();
    for expected in [
        format!(
            "Failed to load {}: Parse error: max_turns: expected u32",
            config.display()
        ),
        "Failed to load the managed scope config overlay: failed to apply config overlay: \
         Parse error: max_turns: expected u32"
            .to_string(),
    ] {
        assert!(logs.contains(&expected), "{logs}");
    }
    assert!(!logs.contains("value-77"), "{logs}");
}

#[test]
fn the_warning_for_unusable_prefill_messages_leaves_the_value_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prefill.json");
    let messages = serde_json::json!([{"role": VALUE, "content": "x"}]);
    std::fs::write(&path, messages.to_string()).unwrap();
    let (loaded, logs) = with_logs(|| load_prefill_messages_file(&path));
    assert!(loaded.is_empty());
    assert!(
        logs.contains("[0].role: expected one of `system`"),
        "{logs}"
    );
    assert!(!logs.contains("value-77"), "{logs}");
}
