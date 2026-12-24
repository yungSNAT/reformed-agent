use super::http_guard::{execute_response_limit, validate_sandbox_toolbox};
use hermes_core::AgentError;

#[test]
fn huge_max_output_sizes_get_the_execute_response_ceiling() {
    let ceiling = 128 * 1024 * 1024;
    assert_eq!(execute_response_limit(16 << 20), (96 * 1024 + 64) * 1024);
    for max_output_size in [32 << 20, usize::MAX / 6, usize::MAX] {
        assert_eq!(
            execute_response_limit(max_output_size),
            ceiling,
            "{max_output_size}"
        );
    }
}

#[test]
fn empty_bracketed_or_percent_encoded_hosts_fail_the_raw_authority_check() {
    for raw in [
        "https://[]/toolbox",
        "http://[]:8080/toolbox",
        "https://[[::1]/toolbox",
        "https://?q",
        "https://exa%6Dple.com/toolbox",
    ] {
        // `Url::parse` rejects all but the percent-encoded host, with
        // "Invalid Daytona Toolbox URL", and decodes that one to example.com.
        let err = validate_sandbox_toolbox(raw, Some("sb1")).err();
        let policy_prefix = "Daytona Toolbox URL must be HTTPS";
        let raw_check =
            matches!(err, Some(AgentError::Config(msg)) if msg.starts_with(policy_prefix));
        assert!(raw_check, "{raw}");
    }
}
