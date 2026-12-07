use super::*;

#[test]
fn unknown_reasoning_effort_is_rejected_with_the_choices() {
    let err = parse_reasoning_effort("turbo").expect_err("unknown effort");
    assert!(
        err.to_string().contains("Unknown reasoning effort 'turbo'"),
        "{err}"
    );
}

#[test]
fn effort_mappers_fall_back_to_medium_for_unknown_levels() {
    assert_eq!(gemini_thinking_level_for_effort("turbo"), "medium");
    assert_eq!(openai_reasoning_effort_for_level("turbo"), "medium");
    assert_eq!(gemini_thinking_level_for_effort("xhigh"), "high");
    assert_eq!(openai_reasoning_effort_for_level("minimal"), "low");
}
