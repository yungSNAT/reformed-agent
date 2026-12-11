use super::{is_forceable_subprocess_env, should_strip_subprocess_env};
use hermes_core::subprocess_env::parse_subprocess_env_passthrough;

#[test]
fn forceable_guard_blocks_onepassword_and_tier1_while_keeping_tier2() {
    for blocked in [
        "",
        "OP_SESSION",
        "OP_SESSION_my",
        "OP_CONNECT_TOKEN",
        "OP_CONNECT_HOST",
        "OP_SERVICE_ACCOUNT_TOKEN",
        "TELEGRAM_BOT_TOKEN",
        "HERMES_KANBAN_TASK",
        "OP_SESSIONX",
    ] {
        assert!(
            !is_forceable_subprocess_env(blocked),
            "{blocked} must not be forceable"
        );
    }
    assert!(should_strip_subprocess_env("OP_SESSION_my"));
    assert!(should_strip_subprocess_env("OP_CONNECT_TOKEN"));
    assert!(!should_strip_subprocess_env("OP_SESSIONX"));
    assert!(is_forceable_subprocess_env("OPENAI_API_KEY"));

    let passthrough = parse_subprocess_env_passthrough("OP_SESSION_my,OP_CONNECT_TOKEN,OP_SESSIONX");
    assert!(!passthrough.contains("OP_SESSION_my"));
    assert!(!passthrough.contains("OP_CONNECT_TOKEN"));
    assert!(passthrough.contains("OP_SESSIONX"));
}
