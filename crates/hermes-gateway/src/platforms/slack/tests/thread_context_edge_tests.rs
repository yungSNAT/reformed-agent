use super::*;

#[test]
fn thread_context_hardens_bot_spoofing_and_metadata_consistency() {
    let allowlist = SlackSenderAllowlist::from_user_ids(["U_OWNER"]).with_self_bot_id("B_SELF");
    for spoof in [
        serde_json::json!({"ts": "10.001", "user": "U_OWNER", "subtype": "bot_message", "text": "a"}),
        serde_json::json!({"ts": "10.002", "user": "U_OWNER", "subtype": 123, "text": "a"}),
        serde_json::json!({"ts": "10.003", "user": "U_OWNER", "bot_profile": {"id": "B1"}, "text": "b"}),
        serde_json::json!({"ts": "10.004", "user": "U_OWNER", "app_id": "A1", "text": "c"}),
        serde_json::json!({"ts": "10.005", "bot_id": "B_SELF", "bot_profile": {"id": "B_OTHER"}, "text": "d"}),
        serde_json::json!({"ts": "10.006", "bot_id": "B_SELF", "bot_profile": 1, "text": "e"}),
        serde_json::json!({"ts": "10.007", "bot_id": "B_SELF", "app_id": " ", "text": "f"}),
        serde_json::json!({"ts": "10.009", "bot_id": "B_SELF", "subtype": 123, "text": "g"}),
    ] {
        assert!(
            !build_slack_quoted_message(&spoof, &allowlist, usize::MAX)
                .expect("q")
                .verified
        );
    }
    for ok in [
        serde_json::json!({"ts": "10.008", "bot_id": "B_SELF", "bot_profile": {"id": "B_SELF"}, "app_id": "A1", "text": "ok"}),
        serde_json::json!({"ts": "10.010", "user": "U_OWNER", "subtype": "file_share", "text": "ok"}),
    ] {
        assert!(
            build_slack_quoted_message(&ok, &allowlist, usize::MAX)
                .expect("ok")
                .verified
        );
    }
}

#[test]
fn thread_context_clamps_quotes_checks_root_ts_and_zeroes_multibyte_budget() {
    let allowlist = SlackSenderAllowlist::from_user_ids(["U_OWNER"]);
    let opts = SlackThreadContextOptions::default();
    let big = serde_json::json!({"ts": "10.004", "user": "U_OWNER", "text": "x".repeat(MAX_SLACK_CONTEXT_MESSAGE_BYTES + 100)});
    assert_eq!(
        build_slack_quoted_message(&big, &allowlist, usize::MAX)
            .expect("c")
            .text
            .expect("t")
            .len(),
        MAX_SLACK_CONTEXT_MESSAGE_BYTES
    );
    let root_mismatch =
        [serde_json::json!({"ts": "10.000", "thread_ts": "9.000", "user": "U_OWNER", "text": "x"})];
    assert!(
        build_slack_thread_context(&root_mismatch, "10.000", "10.005", &allowlist, &opts).is_err()
    );
    let utf8_msgs = [
        serde_json::json!({"ts": "10.001", "thread_ts": "10.000", "user": "U_OWNER", "text": "old"}),
        serde_json::json!({"ts": "10.002", "thread_ts": "10.000", "user": "U_OWNER", "text": "🦀"}),
    ];
    let tight = SlackThreadContextOptions {
        max_total_bytes: 2,
        max_message_bytes: 2,
        ..opts.clone()
    };
    assert!(
        build_slack_thread_context(&utf8_msgs, "10.000", "10.005", &allowlist, &tight)
            .expect("ctx")
            .messages
            .is_empty()
    );
    let loose = SlackThreadContextOptions {
        max_total_bytes: 10,
        max_message_bytes: 2,
        ..opts
    };
    assert_eq!(
        build_slack_thread_context(&utf8_msgs, "10.000", "10.005", &allowlist, &loose)
            .expect("ctx")
            .messages
            .len(),
        1
    );
}
