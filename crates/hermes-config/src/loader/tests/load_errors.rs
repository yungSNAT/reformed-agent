use super::*;
use crate::i18n::tests::with_logs;

/// Holds the words that serde puts before the type it expected.
const VALUE: &str = "made-up, expected value-77";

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
        safe_parse_fault(&format!("unknown variant `{VALUE}`, there are no variants")),
        "invalid value"
    );
    assert_eq!(
        safe_parse_fault(&format!("unknown field `{VALUE}`, there are no fields")),
        "invalid value"
    );
    assert_eq!(
        safe_parse_fault(&format!("unknown field `{VALUE}`, expected `max_turns`")),
        "expected `max_turns`"
    );
    assert_eq!(
        safe_parse_fault("invalid length 1, expected a sequence"),
        "expected a sequence"
    );
    assert_eq!(
        safe_parse_fault(&format!("custom error quoting {VALUE}")),
        "invalid value"
    );
    assert_eq!(
        safe_parse_fault("duplicate field `max_turns`"),
        "duplicate field `max_turns`"
    );
    assert_eq!(
        safe_parse_fault("trailing characters at line 1 column 18"),
        "trailing characters at line 1 column 18"
    );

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
