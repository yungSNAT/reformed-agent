#[test]
fn acp_mcp_servers_param_that_is_not_an_array_is_ignored() {
    let params = json!({"mcp_servers": {"name": "files", "command": "/bin/mcp"}});
    assert!(acp_mcp_servers_from_params(params.as_object()).is_empty());
    assert!(acp_mcp_servers_from_params(None).is_empty());
}

#[test]
fn acp_mcp_servers_with_blank_name_command_or_url_are_dropped() {
    let params = json!({
        "mcpServers": [
            {"name": "  ", "command": "/bin/mcp", "args": []},
            {"name": "files", "command": "  ", "args": []},
            {"type": "http", "name": "remote", "url": " "}
        ]
    });
    let servers = acp_mcp_servers_from_params(params.as_object());
    assert_eq!(servers.len(), 3);
    for server in &servers {
        assert!(acp_mcp_server_to_hermes_config(server).is_none());
    }
}

#[test]
fn acp_sse_mcp_server_keeps_keepalive_and_non_auth_headers() {
    let params = json!({
        "mcpServers": [{
            "type": "sse",
            "name": "events",
            "url": " https://example.test/sse ",
            "keepalive_interval": 30,
            "headers": [
                {"name": "X-Api-Key", "value": "k"},
                {"name": " ", "value": "ignored"},
                {"name": "authorization", "value": "Bearer "}
            ]
        }]
    });
    let servers = acp_mcp_servers_from_params(params.as_object());
    let (name, config) = acp_mcp_server_to_hermes_config(&servers[0]).expect("sse config");
    assert_eq!(name, "events");
    assert_eq!(config.url.as_deref(), Some("https://example.test/sse"));
    assert_eq!(config.keepalive_interval, Some(30));
    assert_eq!(config.headers.len(), 1);
    assert_eq!(
        config.headers.get("X-Api-Key").map(String::as_str),
        Some("k")
    );
    assert!(config.auth_provider.is_none());
}

#[test]
fn acp_enabled_toolsets_default_and_skip_blank_server_names() {
    let expanded = expand_acp_enabled_toolsets(
        vec!["  ".to_string()],
        vec![" ".to_string(), "srv".to_string(), "srv".to_string()],
    );
    assert_eq!(
        expanded,
        vec!["hermes-acp".to_string(), "mcp-srv".to_string()]
    );
}

#[test]
fn param_value_as_string_any_renders_non_string_values_as_json() {
    let params = json!({"limit": 5, "flag": true, "name": "x"});
    let params = params.as_object().expect("object");
    assert_eq!(
        param_value_as_string_any(params, &["missing", "limit"]).as_deref(),
        Some("5")
    );
    assert_eq!(
        param_value_as_string(params, "flag").as_deref(),
        Some("true")
    );
    assert_eq!(param_value_as_string(params, "name").as_deref(), Some("x"));
    assert!(param_value_as_string_any(params, &["missing"]).is_none());
}

#[test]
fn content_value_to_text_rejects_blank_parts_and_other_types() {
    assert_eq!(content_value_to_text(&json!("hi")).as_deref(), Some("hi"));
    assert_eq!(
        content_value_to_text(&json!([{"text": "a"}, {"image": "x"}, {"text": "b"}])).as_deref(),
        Some("a\nb")
    );
    assert!(content_value_to_text(&json!([{"text": "  "}])).is_none());
    assert!(content_value_to_text(&json!({"text": "a"})).is_none());

    let history = vec![
        json!({"role": "user", "content": "first"}),
        json!({"role": "user", "content": 7}),
    ];
    assert_eq!(latest_user_prompt_text(&history).as_deref(), Some("first"));
}

#[test]
fn history_tool_call_arguments_handle_null_objects_and_raw_text() {
    assert!(history_tool_call_arguments(&json!({"arguments": null})).is_none());
    assert!(history_tool_call_arguments(&json!({"name": "t"})).is_none());
    assert_eq!(
        history_tool_call_arguments(&json!({"function": {"arguments": {"a": 1}}})),
        Some(json!({"a": 1}))
    );
    assert_eq!(
        history_tool_call_arguments(&json!({"arguments": "{\"b\":2}"})),
        Some(json!({"b": 2}))
    );
    assert_eq!(
        history_tool_call_arguments(&json!({"arguments": "not json"})),
        Some(json!("not json"))
    );
}

#[test]
fn session_title_from_history_skips_non_text_content() {
    let history = vec![
        json!({"role": "assistant", "content": "ignored"}),
        json!({"role": "user", "content": {"kind": "image"}}),
        json!({"role": "user", "content": [{"text": "second"}, {"text": "prompt"}]}),
    ];
    assert_eq!(
        session_title_from_history(&history).as_deref(),
        Some("second prompt")
    );
    assert!(session_title_from_history(&[json!({"role": "user", "content": 3})]).is_none());
}

#[test]
fn prompt_executor_default_steer_declines_guidance() {
    let session = SessionManager::new().create_session("/tmp");
    assert_eq!(
        EchoPromptExecutor.steer_prompt(&session, "go left"),
        Ok(false)
    );
}
