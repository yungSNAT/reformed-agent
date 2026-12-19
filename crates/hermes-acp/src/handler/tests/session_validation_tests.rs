#[test]
fn test_session_profile_validation_rejects_traversal_and_oversized() {
    assert!(valid_session_profile("work"));
    assert!(valid_session_profile("team-1_v2.0"));
    assert!(valid_session_profile(&"a".repeat(MAX_SESSION_PROFILE_LEN)));
    for bad in [
        "",
        ".",
        "..",
        "...",
        ".ssh",
        "a..b",
        "../bad",
        "-bad",
        "_bad",
        "work/sub",
        r"work\sub",
    ] {
        assert!(!valid_session_profile(bad), "expected reject for {bad:?}");
    }
    assert!(!valid_session_profile(
        &"a".repeat(MAX_SESSION_PROFILE_LEN + 1)
    ));
}

#[test]
fn test_session_meta_accepts_valid_metadata_and_windows_home() {
    let valid_params = json!({
        "model": "gpt-4o",
        "provider": "openrouter",
        "apiMode": "responses",
        "baseUrl": "https://router.example/v1",
        "profile": "team-1.v2",
        "home": "/profiles/work",
        "title": "Workspace",
        "reasoningEffort": "high",
        "serviceTier": "auto"
    });
    let meta =
        session_meta_from_params(valid_params.as_object().expect("object")).expect("valid meta");
    assert_eq!(meta.base_url.as_deref(), Some("https://router.example/v1"));
    assert_eq!(meta.home.as_deref(), Some("/profiles/work"));
    assert_eq!(
        meta.config_options
            .get("reasoning_effort")
            .map(String::as_str),
        Some("high")
    );
    let win_home = json!({"home": r"C:\profiles\work"});
    assert!(session_meta_from_params(win_home.as_object().expect("object")).is_ok());
}

#[test]
fn test_session_meta_rejects_invalid_home_and_profile() {
    let overlong_home = "a".repeat(MAX_SESSION_HOME_LEN + 1);
    for bad_home in [
        "/profiles/../etc",
        r"C:\profiles\..\etc",
        "//server/share",
        r"\\server\share",
        "/profiles/bad\0name",
        overlong_home.as_str(),
    ] {
        let params = json!({"home": bad_home});
        assert!(
            session_meta_from_params(params.as_object().expect("object")).is_err(),
            "expected home reject for {bad_home:?}"
        );
    }
    let bad_profile = json!({"profile": ".hidden"});
    assert!(session_meta_from_params(bad_profile.as_object().expect("object")).is_err());
    assert!(!valid_session_profile(""));
}

#[test]
fn test_session_meta_rejects_invalid_base_url() {
    let with_creds = format!("https://{}:{}@example.com/v1", "user", "pass");
    let overlong_url = format!(
        "https://example.com/{}",
        "a".repeat(MAX_SESSION_BASE_URL_LEN)
    );
    for bad_url in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        with_creds.as_str(),
        "https://@example.com/v1",
        "https://example.com/bad path",
        "https://example.com/\nheader",
        "not-a-url",
        overlong_url.as_str(),
    ] {
        let params = json!({"baseUrl": bad_url});
        assert!(
            session_meta_from_params(params.as_object().expect("object")).is_err(),
            "expected baseUrl reject for {bad_url:?}"
        );
    }
}

#[test]
fn test_session_meta_rejects_control_and_overlong_fields() {
    for bad_key in [
        "model",
        "provider",
        "apiMode",
        "title",
        "reasoningEffort",
        "serviceTier",
    ] {
        let mut ctrl = serde_json::Map::new();
        ctrl.insert(bad_key.to_string(), json!("bad\u{0007}val"));
        assert!(session_meta_from_params(&ctrl).is_err(), "{bad_key} ctrl");

        let mut long = serde_json::Map::new();
        long.insert(
            bad_key.to_string(),
            json!("x".repeat(MAX_SESSION_FIELD_LEN + 1)),
        );
        assert!(session_meta_from_params(&long).is_err(), "{bad_key} long");
    }
}

#[test]
fn test_compact_preserves_system_messages_after_summary_cap() {
    let handler = make_handler();
    let state = handler.session_manager.create_session("/workspace");
    let session_id = state.session_id;
    let mut history: Vec<Value> = (0..12)
        .map(|i| json!({"role": "user", "content": format!("older message {i}")}))
        .collect();
    history.push(json!({"role": "system", "content": "CRITICAL INVARIANT"}));
    for i in 0..6 {
        history.push(json!({"role": "assistant", "content": format!("recent {i}")}));
    }
    handler.session_manager.set_history(&session_id, history);

    let msg = handler
        .compact_session_history(&session_id)
        .expect("compaction summary");
    assert!(msg.contains("Context compacted:"));
    let compacted = handler
        .session_manager
        .get_session(&session_id)
        .expect("session exists")
        .history;
    assert!(compacted.iter().any(|entry| {
        entry.get("role").and_then(Value::as_str) == Some("system")
            && entry.get("content").and_then(Value::as_str) == Some("CRITICAL INVARIANT")
    }));
}

#[test]
fn test_context_usage_percent_guards_zero_size() {
    assert_eq!(context_usage_percent(500, 0), 0.0);
    assert_eq!(context_usage_percent(50, 200), 25.0);
}
