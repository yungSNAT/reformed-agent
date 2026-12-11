use super::*;

#[test]
fn parses_llama_server_supported_levels_and_rejects_unsupported_prefix() {
    let err = r#"reasoning_effort "medium" is not supported by the chat template, supported levels: low, high, xhigh"#;
    assert_eq!(
        parse_rejection_supported_efforts(err),
        vec!["low", "high", "xhigh"]
    );
    let unsupported = "unsupported levels: low, high";
    assert!(parse_rejection_supported_efforts(unsupported).is_empty());
    let singular = "Supported Level: minimal, high, high";
    assert_eq!(
        parse_rejection_supported_efforts(singular),
        vec!["minimal", "high"]
    );
}

#[test]
fn parses_vllm_quoted_supported_array_and_rejects_prose_or_hyphen_tokens() {
    let vllm =
        r#"{"error":{"message":"invalid effort","supported":["none","low","high","low-latency"]}}"#;
    assert_eq!(
        parse_rejection_supported_efforts(vllm),
        vec!["none", "low", "high"]
    );
    let escaped = r#"nested: \"supported\": [\"minimal\", \"xhigh\"]"#;
    assert_eq!(
        parse_rejection_supported_efforts(escaped),
        vec!["minimal", "xhigh"]
    );
    let single_quoted = "{'supported': ['low', 'max']}";
    assert_eq!(
        parse_rejection_supported_efforts(single_quoted),
        vec!["low", "max"]
    );
    let unquoted_prose = "values not supported: ['max', 'high']";
    assert!(parse_rejection_supported_efforts(unquoted_prose).is_empty());
    let unclosed = r#"{"supported": ["low""#;
    assert!(parse_rejection_supported_efforts(unclosed).is_empty());
    let bad_after_quote = r#""supported" = ["low"]"#;
    assert!(parse_rejection_supported_efforts(bad_after_quote).is_empty());
    let leading_word = "supported: [\"low\"]";
    assert!(parse_rejection_supported_efforts(leading_word).is_empty());
    let non_colon_level = "supported levels are low, high";
    assert!(parse_rejection_supported_efforts(non_colon_level).is_empty());
}

#[test]
fn clamps_to_nearest_wire_permitted_level_with_lower_tie_break() {
    let permitted = &["low", "medium", "high"];
    // medium (3) equidistant from low (2) and high (4) -> breaks toward lower ("low").
    assert_eq!(
        clamp_effort_to_supported("medium", &["low", "high"], permitted),
        Some("low")
    );
    // xhigh (5) -> nearest in permitted intersection is high (4).
    assert_eq!(
        clamp_effort_to_supported("xhigh", &["high", "max"], permitted),
        Some("high")
    );
    // Unchanged effort returns None so caller does not retry identically.
    assert_eq!(
        clamp_effort_to_supported("high", &["high", "low"], permitted),
        None
    );
    // Unknown requested effort or empty intersection returns None.
    assert_eq!(
        clamp_effort_to_supported("ultra", &["high"], permitted),
        None
    );
    assert_eq!(
        clamp_effort_to_supported("high", &["unknown", "max"], permitted),
        None
    );
}

#[test]
fn budget_caps_at_three_sends_and_zero_retries_on_malformed_or_unchanged() {
    let permitted = &["low", "medium", "high"];

    // Malformed error -> 0 retries (sends stays 1).
    let mut b_bad = ReasoningRejectionBudget::default();
    assert_eq!(
        b_bad.on_effort_rejected("xhigh", "bad request 400", permitted, true),
        ReasoningRecoveryAction::GiveUp
    );
    assert_eq!(b_bad.sends(), 1);

    // Unchanged effort -> 0 retries.
    let mut b_same = ReasoningRejectionBudget::new();
    assert_eq!(
        b_same.on_effort_rejected("high", r#"{"supported":["high"]}"#, permitted, true),
        ReasoningRecoveryAction::GiveUp
    );
    assert_eq!(b_same.sends(), 1);

    // Repeated refusal with optional reasoning -> clamp (send 2) -> omit (send 3) -> GiveUp.
    let mut b_opt = ReasoningRejectionBudget::new();
    let vllm_err = r#"{"supported":["low","high"]}"#;
    assert_eq!(
        b_opt.on_effort_rejected("xhigh", vllm_err, permitted, true),
        ReasoningRecoveryAction::RetryEffort("high")
    );
    assert_eq!(b_opt.sends(), 2);
    assert_eq!(
        b_opt.on_effort_rejected("high", vllm_err, permitted, true),
        ReasoningRecoveryAction::OmitReasoning
    );
    assert_eq!(b_opt.sends(), 3);
    assert_eq!(
        b_opt.on_effort_rejected("high", vllm_err, permitted, true),
        ReasoningRecoveryAction::GiveUp
    );
    assert_eq!(b_opt.sends(), 3);

    // Mandatory reasoning -> clamp (send 2) -> GiveUp (no omit).
    let mut b_req = ReasoningRejectionBudget::new();
    assert_eq!(
        b_req.on_effort_rejected("xhigh", vllm_err, permitted, false),
        ReasoningRecoveryAction::RetryEffort("high")
    );
    assert_eq!(
        b_req.on_effort_rejected("high", vllm_err, permitted, false),
        ReasoningRecoveryAction::GiveUp
    );
    assert_eq!(b_req.sends(), 2);

    // Rejected disable -> OmitDisable once, then GiveUp.
    let mut b_dis = ReasoningRejectionBudget::new();
    assert_eq!(
        b_dis.on_disable_rejected(),
        ReasoningRecoveryAction::OmitDisable
    );
    assert_eq!(b_dis.sends(), 2);
    assert_eq!(b_dis.on_disable_rejected(), ReasoningRecoveryAction::GiveUp);
}
