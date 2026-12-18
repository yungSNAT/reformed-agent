use super::{DETAILS_BLOCK_RE, DETAILS_MATH_RE, DETAILS_SUMMARY_TAG_RE, TASK_LIST_RE};
use crate::platforms::telegram::{TelegramAdapter, TelegramConfig, TelegramMessage};

fn adapter_with_mention_patterns(patterns: &[&str]) -> TelegramAdapter {
    let config: TelegramConfig = serde_json::from_value(serde_json::json!({
        "token": "fixture-telegram-token",
        "require_mention": true,
        "mention_patterns": patterns,
    }))
    .expect("valid telegram fixture config");
    TelegramAdapter::new(config).expect("construct telegram adapter")
}

fn group_message(text: Option<&str>, caption: Option<&str>) -> TelegramMessage {
    serde_json::from_value(serde_json::json!({
        "message_id": 101,
        "chat": { "id": -100123456, "type": "supergroup" },
        "from": { "id": 7, "username": "alice", "is_bot": false },
        "text": text,
        "caption": caption,
    }))
    .expect("valid telegram fixture message")
}

#[test]
fn rich_text_lazy_regex_statics_initialize_once_and_reuse_instances() {
    let details_a = DETAILS_BLOCK_RE.as_ref().expect("details regex") as *const regex::Regex;
    let details_b = DETAILS_BLOCK_RE.as_ref().expect("details regex") as *const regex::Regex;
    assert_eq!(details_a, details_b);

    let math_a = DETAILS_MATH_RE.as_ref().expect("math regex") as *const regex::Regex;
    let math_b = DETAILS_MATH_RE.as_ref().expect("math regex") as *const regex::Regex;
    assert_eq!(math_a, math_b);

    let task_a = TASK_LIST_RE.as_ref().expect("task list regex") as *const regex::Regex;
    let task_b = TASK_LIST_RE.as_ref().expect("task list regex") as *const regex::Regex;
    assert_eq!(task_a, task_b);

    let tag_a = DETAILS_SUMMARY_TAG_RE.as_ref().expect("tag regex") as *const regex::Regex;
    let tag_b = DETAILS_SUMMARY_TAG_RE.as_ref().expect("tag regex") as *const regex::Regex;
    assert_eq!(tag_a, tag_b);
}

#[test]
fn rich_text_cached_regexes_detect_details_math_tasks_and_tables() {
    assert!(!TelegramAdapter::has_telegram_desktop_details_math_crash_shape("   "));
    assert!(
        !TelegramAdapter::has_telegram_desktop_details_math_crash_shape(
            "plain $$x^2$$ without details"
        )
    );
    assert!(
        TelegramAdapter::has_telegram_desktop_details_math_crash_shape(
            "<DETAILS><summary>Formula</summary>\n\\frac{a}{b}\n</DETAILS>"
        )
    );
    assert!(
        !TelegramAdapter::has_telegram_desktop_details_math_crash_shape(
            "<details><summary>Info</summary>plain body</details>"
        )
    );

    assert!(TelegramAdapter::needs_rich_rendering(
        "- [x] completed item"
    ));
    assert!(TelegramAdapter::needs_rich_rendering(
        "  * [ ] pending item"
    ));
    assert!(TelegramAdapter::needs_rich_rendering(
        "<SUMMARY>Fold</SUMMARY>"
    ));
    assert!(TelegramAdapter::needs_rich_rendering(
        "inline $$e^{i\\pi}$$"
    ));
    assert!(!TelegramAdapter::needs_rich_rendering("ordinary message"));

    assert!(TelegramAdapter::content_is_pipe_table_primary(
        "| Col1 | Col2 |\n| --- | --- |\n| a | b |"
    ));
    assert!(!TelegramAdapter::content_is_pipe_table_primary(
        "plain text"
    ));
    assert!(!TelegramAdapter::content_is_pipe_table_primary(
        "| Col1 | Col2 |\n| --- | --- |\n- [X] task"
    ));
    assert!(!TelegramAdapter::content_is_pipe_table_primary(
        "| Col1 | Col2 |\n| --- | --- |\n<summary>fold</summary>"
    ));
    assert!(!TelegramAdapter::content_is_pipe_table_primary(
        "| Col1 | Col2 |\n| --- | --- |\n$$x$$"
    ));
}

#[test]
fn message_routing_mention_patterns_use_bounded_regex_cache_safely() {
    let adapter = adapter_with_mention_patterns(&["[invalid-regex", r"(?i)\bhermes\b"]);

    let matching_text = group_message(Some("Hey Hermes, check status"), None);
    assert!(adapter.matches_mention_pattern(&matching_text));
    assert!(adapter.should_process_message(&matching_text, false));

    let matching_caption = group_message(None, Some("photo for HERMES"));
    assert!(adapter.matches_mention_pattern(&matching_caption));

    let non_matching = group_message(Some("unrelated group chatter"), None);
    assert!(!adapter.matches_mention_pattern(&non_matching));
    assert!(!adapter.should_process_message(&non_matching, false));

    let invalid_only = adapter_with_mention_patterns(&["(unclosed"]);
    assert!(!invalid_only.matches_mention_pattern(&matching_text));
}
