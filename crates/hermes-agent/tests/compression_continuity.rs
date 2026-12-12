use hermes_agent::context::{ContextCompressor, ContextManager};
use hermes_core::{BudgetConfig, FunctionCall, Message, MessageRole, ToolCall};

fn step(id: &str, text: &str) -> Message {
    Message::assistant_with_tool_calls(
        Some(text.into()),
        vec![ToolCall {
            id: id.into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: "{}".into(),
            },
            extra_content: None,
        }],
    )
}

fn history() -> Vec<Message> {
    vec![
        Message::system("Instructions"),
        Message::user("Old question"),
        Message::assistant("Old answer"),
        Message::user("Check both notes"),
        step("first", "The first note says"),
        Message::tool_result("first", "One"),
        step("second", "The other note says"),
        Message::tool_result("second", "Two"),
        Message::assistant("They agree."),
        Message::user("Why?"),
    ]
}

#[test]
fn keeps_the_entire_latest_reply_and_follow_up_in_order() {
    let messages = history();
    for keep in 1..=6 {
        let result = ContextCompressor::new(keep).compress(&messages);
        assert_eq!(result[0], messages[0]);
        assert_eq!(result[1].role, MessageRole::System);
        assert_eq!(&result[2..], &messages[3..], "keep {keep}");
    }
}

#[test]
fn falls_back_to_the_required_window_when_the_longer_reply_would_grow() {
    let mut messages = history();
    messages[4].content = Some("x".repeat(2_000));
    let mut context = ContextManager::with_compressor(50_000, ContextCompressor::new(2));
    context.get_messages_mut().extend(messages.clone());
    let before = context.total_chars();
    context.compress_now();
    assert!(context.total_chars() < before);
    assert_eq!(context.get_messages()[2], messages[3]);
    assert_eq!(&context.get_messages()[3..], &messages[8..]);
    assert_eq!(context.take_compressed_transcripts(), [messages]);
}

#[test]
fn skips_only_the_oversized_prefix_and_archives_the_original() {
    for huge_call in [true, false] {
        let mut messages = history();
        if huge_call {
            messages[4].tool_calls.as_mut().unwrap()[0]
                .function
                .arguments = "x".repeat(50_000);
        } else {
            messages[5].content = Some("x".repeat(50_000));
        }
        let mut context = ContextManager::with_compressor(10_000, ContextCompressor::new(2));
        context.get_messages_mut().extend(messages.clone());
        context.compress_now();
        assert_eq!(context.get_messages()[2], messages[3]);
        assert_eq!(&context.get_messages()[3..], &messages[6..]);
        assert_eq!(context.take_compressed_transcripts(), [messages]);
    }
}

#[test]
fn does_not_join_separate_replies_or_cross_a_summary() {
    for boundary in [
        Message::assistant("Another answer"),
        Message::system("Summary"),
    ] {
        let mut messages = history();
        messages.insert(6, boundary);
        let result = ContextCompressor::new(2).compress(&messages);
        assert_eq!(&result[3..], &messages[7..]);
    }
    let mut messages = history();
    messages.push(Message::user("A separate request"));
    let result = ContextCompressor::new(1).compress(&messages);
    assert_eq!(&result[2..], &messages[10..]);
}

#[test]
fn keeps_structured_assistant_text_but_not_an_empty_tool_round() {
    let mut messages = history();
    messages[4].content = None;
    messages[4].anthropic_content_blocks = Some(vec![
        serde_json::json!({"type":"text", "text":"First note"}),
    ]);
    let compressor = ContextCompressor::new(2);
    assert_eq!(&compressor.compress(&messages)[2..], &messages[3..]);
    messages[4].anthropic_content_blocks = None;
    messages[4].content = Some("  ".into());
    assert_eq!(&compressor.compress(&messages)[3..], &messages[6..]);
}

#[test]
fn zero_retention_keeps_only_the_request_after_the_summary() {
    let mut messages = history();
    messages.pop();
    let result = ContextCompressor::new(0).compress(&messages);
    assert_eq!(&result[2..], &messages[3..4]);
}

#[test]
fn prose_before_a_separate_call_row_belongs_to_the_reply() {
    let mut messages = history();
    messages[4].content = None;
    messages.insert(4, Message::assistant("First note"));
    let result = ContextCompressor::new(2).compress(&messages);
    assert_eq!(&result[2..], &messages[3..]);
}

#[test]
fn truncation_counts_the_prompt_it_must_restore() {
    let mut context = ContextManager::new(110);
    let messages = [
        Message::user("a".repeat(80)),
        Message::assistant("b".repeat(20)),
        Message::user("c".repeat(90)),
        Message::assistant("d".repeat(10)),
        Message::user("e".repeat(10)),
        Message::assistant("f".repeat(10)),
    ];
    context.get_messages_mut().extend(messages.clone());
    context.truncate_to_budget(&BudgetConfig {
        max_result_size_chars: 110,
        max_aggregate_chars: 110,
    });
    assert_eq!(context.get_messages(), &messages[4..]);
}

#[test]
fn optional_reply_rows_share_the_budget_with_prefill_prompt_and_summary() {
    for large_row in [0, 3, 8] {
        let mut messages = history();
        messages[4].content = Some("x".repeat(3_000));
        messages[large_row].content = Some("y".repeat(18_000));
        let mut context = ContextManager::with_compressor(20_000, ContextCompressor::new(2));
        context.get_messages_mut().extend(messages.clone());
        context.protect_prefill(0..1);
        context.compress_now();
        assert!(context.total_chars() <= 20_000, "large row {large_row}");
        assert_eq!(context.get_messages()[0], messages[0]);
        assert_eq!(context.get_messages()[2], messages[3]);
        assert!(context.get_messages().ends_with(&messages[8..]));
        assert_eq!(
            context.compressed_transcripts(),
            std::slice::from_ref(&messages)
        );
        assert_eq!(context.take_compressed_transcripts(), [&messages[1..]]);
    }
}

#[test]
fn mandatory_structured_text_and_call_arguments_limit_optional_history() {
    for text_block in [true, false] {
        let mut messages = history();
        messages[4].content = Some("x".repeat(3_000));
        if text_block {
            messages[8].content = None;
            messages[8].anthropic_content_blocks = Some(vec![
                serde_json::json!({"type": "text", "text": "y".repeat(18_000)}),
            ]);
        } else {
            messages[6].tool_calls.as_mut().unwrap()[0]
                .function
                .arguments = serde_json::json!({"value": "z".repeat(18_000)}).to_string();
        }
        let mut context = ContextManager::with_compressor(20_000, ContextCompressor::new(4));
        context.get_messages_mut().extend(messages.clone());
        context.compress_now();
        assert!(context.get_messages().ends_with(&messages[6..]));
        assert!(!context.get_messages().contains(&messages[4]));
        assert!((18_000..=20_000).contains(&context.total_chars()));
    }
}

#[test]
fn structured_text_counts_once_and_is_released_on_truncation() {
    let mut messages = history();
    messages[2].anthropic_content_blocks = Some(vec![
        serde_json::json!({"type": "text", "text": "Old answer"}),
    ]);
    let mut context = ContextManager::new(100);
    context.get_messages_mut().extend_from_slice(&messages[..4]);
    assert_eq!(context.total_chars(), 50);
    context.get_messages_mut()[2].content = None;
    context.get_messages_mut().push(Message::assistant("OK"));
    context.truncate_to_budget(&BudgetConfig {
        max_result_size_chars: 50,
        max_aggregate_chars: 45,
    });
    assert_eq!(
        context.get_messages(),
        &[
            messages[0].clone(),
            messages[3].clone(),
            Message::assistant("OK")
        ]
    );
}

#[test]
fn truncation_keeps_a_summary_immediately_after_prefill() {
    let mut context = ContextManager::new(1);
    let messages = [
        Message::system("Instructions"),
        Message::user("Prefill"),
        Message::system("Earlier context"),
        Message::user("Old question"),
        Message::assistant("Old answer"),
        Message::user("Explain"),
        Message::assistant("Because"),
        Message::user("Next"),
    ];
    context.get_messages_mut().extend(messages.clone());
    context.protect_prefill(0..2);
    context.truncate_to_budget(&BudgetConfig {
        max_result_size_chars: 50,
        max_aggregate_chars: 1,
    });
    let kept = context.get_messages();
    assert_eq!(&kept[..3], &messages[..3]);
    assert_eq!(&kept[3..], &messages[5..]);
}

#[test]
fn drops_the_whole_optional_tool_round_if_its_call_wont_fit() {
    let mut context = ContextManager::new(9);
    context.get_messages_mut().extend([
        Message::user("Why"),
        step("first", "too long for the remaining budget"),
        Message::tool_result("first", "ok"),
        Message::assistant("Yes"),
        Message::user("Next"),
    ]);
    context.truncate_to_budget(&BudgetConfig {
        max_result_size_chars: 50,
        max_aggregate_chars: 9,
    });
    assert_eq!(
        context.get_messages(),
        &[
            Message::user("Why"),
            Message::assistant("Yes"),
            Message::user("Next")
        ]
    );
}

#[test]
fn truncation_keeps_prefill_the_active_request_and_complete_tool_pairs() {
    let mut messages = history();
    messages.pop();
    let mut context = ContextManager::new(1);
    context.get_messages_mut().extend(messages.clone());
    context.protect_prefill(0..2);
    context.truncate_to_budget(&BudgetConfig {
        max_result_size_chars: 50,
        max_aggregate_chars: 1,
    });
    let kept = context.get_messages();
    assert_eq!(&kept[..2], &messages[..2]);
    assert_eq!(kept[2], messages[3]);
    assert_eq!(&kept[3..], &messages[6..]);
}
