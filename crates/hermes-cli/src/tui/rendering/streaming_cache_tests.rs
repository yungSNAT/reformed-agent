// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::app::UiTranscriptMessage;
use crate::tui::tests::build_test_app;
use hermes_core::{FunctionCall, ToolCall};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;

fn draw_buffer(app: &App, state: &mut TuiState, width: u16, height: u16) -> Buffer {
    let theme = Theme::default_theme();
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    terminal
        .draw(|frame| render(frame, app, state, &theme))
        .expect("draw frame");
    terminal.backend().buffer().clone()
}

fn clone_cold_state(src: &TuiState) -> TuiState {
    TuiState {
        scroll_offset: src.scroll_offset,
        auto_follow_transcript: src.auto_follow_transcript,
        processing: src.processing,
        stream_buffer: src.stream_buffer.clone(),
        spinner_frame: src.spinner_frame,
        sticky_prompt: src.sticky_prompt.clone(),
        activity_lane_open: src.activity_lane_open,
        activity_lane_mode: src.activity_lane_mode,
        show_timestamps: src.show_timestamps,
        view_density: src.view_density,
        expanded_tool_cards: src.expanded_tool_cards.clone(),
        message_times: src.message_times.clone(),
        labels_day: src.labels_day,
        transcript_cache: TranscriptCache::default(),
        ..TuiState::default()
    }
}

/// Draw with the live cached `state` and compare cell-for-cell against a fresh
/// cold `TranscriptCache::default()` render at the same dimensions.
fn assert_cold_parity(app: &App, state: &mut TuiState, width: u16, height: u16, ctx: &str) {
    let mut cold = clone_cold_state(state);
    let cached_buf = draw_buffer(app, state, width, height);
    // Sync message_times after cached draw in case new messages were stamped
    // during this frame so timestamp labels match identically.
    cold.message_times = state.message_times.clone();
    let cold_buf = draw_buffer(app, &mut cold, width, height);
    assert_eq!(cached_buf, cold_buf, "buffer mismatch at {ctx}");
    assert_eq!(
        state.scroll_offset, cold.scroll_offset,
        "scroll_offset mismatch at {ctx}"
    );
}

fn make_rich_history(app: &mut App, turns: usize) {
    app.messages.clear();
    app.ui_messages.clear();
    app.messages.push(Message::system("internal system note"));
    for i in 0..turns {
        app.messages.push(Message::user(format!(
            "Question #{i}: explain `fn step_{i}()` and summarize."
        )));
        let mut assistant = Message::assistant_with_tool_calls(
            Some(format!(
                "## Step {i}\nHere is **bold** and `code_{i}`.\n\
                 - item {i}a\n- item {i}b\n\n\
                 ```rust\nlet x = {i} + 1;\n```\n\n\
                 | Col | Val |\n| --- | --- |\n| row | {i} |\n"
            )),
            vec![ToolCall {
                id: format!("call_{i}"),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: format!("{{\"path\":\"src/file_{i}.rs\"}}"),
                },
                extra_content: None,
            }],
        );
        assistant.reasoning_content = Some(format!("Checking step {i} invariants."));
        app.messages.push(assistant);
        let mut tool = Message::tool_result(
            format!("call_{i}"),
            format!("line1_{i}\nline2_{i}\nline3_{i}\nline4_{i}\nline5_{i}\nline6_{i}\nline7_{i}"),
        );
        tool.name = Some("read_file".into());
        app.messages.push(tool);
    }
    // Interleaved UI notices at start, middle, and end.
    app.ui_messages.push(UiTranscriptMessage {
        insert_at: 0,
        message: Message::assistant("Leading UI notice"),
    });
    let mid = app.messages.len() / 2;
    app.ui_messages.push(UiTranscriptMessage {
        insert_at: mid,
        message: Message::user("Mid UI prompt"),
    });
    app.push_ui_assistant("Trailing UI notice");
}

#[test]
fn streaming_50_deltas_and_multi_turn_completion_match_cold_render_bit_for_bit() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::message_window::streaming_cache_tests::streaming_50_deltas_and_multi_turn_completion_match_cold_render_bit_for_bit",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    make_rich_history(&mut app, 4);
    let mut state = TuiState {
        processing: true,
        ..TuiState::default()
    };

    assert_cold_parity(&app, &mut state, 100, 32, "warm initial");
    let hist_ptr = state.transcript_cache.lines.as_ptr();
    let hist_len = state.transcript_cache.lines.len();
    assert!(hist_len > 0);
    assert!(state.transcript_cache.stream_lines.is_empty());

    // Stream 50 deltas including markdown, code fences, newlines, and split ANSI escapes.
    for d in 0..50usize {
        match d {
            10 => state.stream_buffer.push_str("\x1b[3"),
            11 => state.stream_buffer.push_str("1malert\x1b[0m"),
            20 => state
                .stream_buffer
                .push_str("\n```rust\nlet v = 42;\n```\n"),
            _ => {
                state
                    .stream_buffer
                    .push_str(&format!(" delta_{d} `k{d}` **b{d}**."));
                if d % 9 == 8 {
                    state.stream_buffer.push('\n');
                }
            }
        }
        assert_cold_parity(&app, &mut state, 100, 32, &format!("stream delta {d}"));
        // History cache buffer must remain completely untouched across all 50 deltas.
        assert_eq!(
            state.transcript_cache.lines.as_ptr(),
            hist_ptr,
            "history rebuilt on delta {d}"
        );
        assert_eq!(state.transcript_cache.lines.len(), hist_len);
        assert!(!state.transcript_cache.stream_lines.is_empty());
    }

    // Complete turn 1: clear stream and append final message -> incremental append + O(1) stream clear.
    let committed = std::mem::take(&mut state.stream_buffer);
    state.processing = false;
    app.messages.push(Message::assistant(committed));
    assert_cold_parity(&app, &mut state, 100, 32, "turn 1 committed");
    assert!(state.transcript_cache.stream_lines.is_empty());
    assert!(state.transcript_cache.lines.len() > hist_len);

    // Start turn 2 streaming, verify history stays pinned again, then commit turn 2.
    let hist_ptr_t2 = state.transcript_cache.lines.as_ptr();
    let hist_len_t2 = state.transcript_cache.lines.len();
    state.processing = true;
    for chunk in ["Turn ", "two ", "**markdown** ", "reply!"] {
        state.stream_buffer.push_str(chunk);
        assert_cold_parity(&app, &mut state, 100, 32, "turn 2 stream");
        assert_eq!(state.transcript_cache.lines.as_ptr(), hist_ptr_t2);
        assert_eq!(state.transcript_cache.lines.len(), hist_len_t2);
    }
    let committed_t2 = std::mem::take(&mut state.stream_buffer);
    state.processing = false;
    app.messages.push(Message::assistant(committed_t2));
    assert_cold_parity(&app, &mut state, 100, 32, "turn 2 committed");
    assert!(state.transcript_cache.stream_lines.is_empty());
}

#[test]
fn mid_stream_resize_scroll_density_timestamps_and_tool_cards_match_cold_render() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::message_window::streaming_cache_tests::mid_stream_resize_scroll_density_timestamps_and_tool_cards_match_cold_render",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    make_rich_history(&mut app, 3);
    let mut state = TuiState {
        processing: true,
        stream_buffer: "Live **streaming** answer\nline two\nline three".into(),
        ..TuiState::default()
    };

    assert_cold_parity(&app, &mut state, 110, 28, "initial streaming");

    // Scroll up mid-stream so viewport spans history + stream boundary and pure history.
    state.auto_follow_transcript = false;
    for offset in [2usize, 6, 15, 40] {
        state.scroll_offset = offset;
        state.refresh_sticky_prompt(&app);
        assert!(!state.sticky_prompt.is_empty());
        assert_cold_parity(&app, &mut state, 110, 28, &format!("scroll {offset}"));
    }

    // Resize mid-stream while scrolled up (verify scroll anchor preservation).
    state.scroll_offset = 8;
    let mut cold_before_resize = clone_cold_state(&state);
    let _ = draw_buffer(&app, &mut cold_before_resize, 110, 28);
    // Both states now have width=110 cached; resize both to 64x22, then 40x16.
    for (w, h, label) in [
        (64, 22, "mid-stream resize 110->64"),
        (40, 16, "mid-stream resize 64->40"),
    ] {
        let cached_resized = draw_buffer(&app, &mut state, w, h);
        let cold_resized = draw_buffer(&app, &mut cold_before_resize, w, h);
        assert_eq!(cached_resized, cold_resized, "{label}");
        assert_eq!(state.scroll_offset, cold_before_resize.scroll_offset);
    }

    // Settle at 96x28 before toggling timestamps, view density, and tool cards mid-stream.
    let _ = draw_buffer(&app, &mut state, 96, 28);
    assert_cold_parity(&app, &mut state, 96, 28, "settled 96x28 mid-stream");

    // Toggle timestamps mid-stream.
    state.show_timestamps = true;
    assert_cold_parity(&app, &mut state, 96, 28, "timestamps on mid-stream");
    state.show_timestamps = false;
    assert_cold_parity(&app, &mut state, 96, 28, "timestamps off mid-stream");

    // Toggle view density mid-stream.
    state.view_density = ViewDensity::Compact;
    assert_cold_parity(&app, &mut state, 96, 28, "compact mid-stream");
    state.view_density = ViewDensity::Detailed;
    assert_cold_parity(&app, &mut state, 96, 28, "detailed mid-stream");

    // Expand 1 tool card, then 2 tool cards (exercising sorted multi-key hash), then collapse.
    state.expanded_tool_cards.insert("tool:4".into());
    assert_cold_parity(&app, &mut state, 96, 28, "1 tool card expanded");
    state.expanded_tool_cards.insert("tool:8".into());
    assert_cold_parity(&app, &mut state, 96, 28, "2 tool cards expanded");
    state.expanded_tool_cards.clear();
    assert_cold_parity(&app, &mut state, 96, 28, "tool cards collapsed");
}

#[test]
fn fragmented_1char_stream_abort_empty_and_in_place_mutations_leave_zero_stale_lines() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::message_window::streaming_cache_tests::fragmented_1char_stream_abort_empty_and_in_place_mutations_leave_zero_stale_lines",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.messages.clear();
    app.ui_messages.clear();

    // 1. Empty history + processing=true shows placeholder, then 1-char UTF-8 stream starts
    // without a leading blank line, then aborts back to placeholder cleanly.
    let mut state = TuiState {
        processing: true,
        ..TuiState::default()
    };
    assert_cold_parity(&app, &mut state, 80, 22, "empty processing placeholder");
    assert!(state.transcript_cache.lines.is_empty());
    assert!(!state.transcript_cache.stream_lines.is_empty());

    for ch in "Café — ok! `x`\n- bullet".chars() {
        state.stream_buffer.push(ch);
        assert_cold_parity(&app, &mut state, 80, 22, "1-char stream from empty");
    }

    // Same-length in-place replacement in stream_buffer must invalidate stream cache.
    let len_before = state.stream_buffer.len();
    state.stream_buffer = "X".repeat(len_before);
    assert_cold_parity(&app, &mut state, 80, 22, "same-len stream mutation");

    // Push a history message while STILL streaming -> leading separator line must appear.
    app.messages.push(Message::user("Prompt arrived"));
    assert_cold_parity(&app, &mut state, 80, 22, "history arrived mid-stream");

    // Mid-stream abort/Stop: stream_buffer clears without adding a committed message.
    state.stream_buffer.clear();
    state.processing = false;
    assert_cold_parity(&app, &mut state, 80, 22, "mid-stream abort");
    assert!(state.transcript_cache.stream_lines.is_empty());

    // In-place mutation of existing message content must invalidate history cache.
    app.messages[0].content = Some("Prompt edited!".into());
    assert_cold_parity(&app, &mut state, 80, 22, "in-place history mutation");

    // Session clear while idle resets cache cleanly when cross art fits; small pane falls back to placeholder.
    app.messages.clear();
    app.ui_messages.clear();
    assert_cold_parity(&app, &mut state, 80, 26, "session clear banner");
    assert!(state.transcript_cache.lines.is_empty());
    assert!(state.transcript_cache.stream_lines.is_empty());
    assert_cold_parity(
        &app,
        &mut state,
        20,
        8,
        "session clear tiny pane placeholder",
    );
    assert!(!state.transcript_cache.stream_lines.is_empty());

    // System-only history -> placeholder shown -> User appended incrementally -> placeholder clears.
    app.messages.push(Message::system("hidden system"));
    assert_cold_parity(&app, &mut state, 80, 22, "system-only placeholder");
    assert!(state.transcript_cache.lines.is_empty());
    assert!(!state.transcript_cache.stream_lines.is_empty());
    app.messages.push(Message::user("first visible"));
    assert_cold_parity(&app, &mut state, 80, 22, "system-only then user append");
    assert!(!state.transcript_cache.lines.is_empty());
    assert!(state.transcript_cache.stream_lines.is_empty());
}

#[test]
fn transcript_message_refs_and_sticky_prompt_match_naive_merge_across_all_ui_orderings() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::message_window::streaming_cache_tests::transcript_message_refs_and_sticky_prompt_match_naive_merge_across_all_ui_orderings",
    ) {
        return;
    }
    let naive_merge = |app: &App| -> Vec<Message> {
        let mut merged = Vec::new();
        for idx in 0..=app.messages.len() {
            for ui in app.ui_messages.iter().filter(|m| m.insert_at == idx) {
                merged.push(ui.message.clone());
            }
            if idx < app.messages.len() {
                merged.push(app.messages[idx].clone());
            }
        }
        merged
    };

    let mut app = build_test_app(&hermes_config::hermes_home());
    app.messages.clear();
    app.ui_messages.clear();
    assert!(app.transcript_is_empty());
    assert!(app.transcript_message_refs().is_empty());
    assert!(app.last_user_transcript_message().is_none());

    // Beyond-end ui_message with empty messages is omitted.
    app.ui_messages.push(UiTranscriptMessage {
        insert_at: 5,
        message: Message::user("out-of-bounds"),
    });
    assert!(app.transcript_is_empty());
    assert!(app.transcript_message_refs().is_empty());
    assert!(app.last_user_transcript_message().is_none());

    // Sorted UI messages with ties at 0, middle, end, and beyond-end.
    app.messages = vec![
        Message::user("m0-user"),
        Message::assistant("m1-assistant"),
        Message::user("m2-user"),
    ];
    app.ui_messages = vec![
        UiTranscriptMessage {
            insert_at: 0,
            message: Message::assistant("u0-a"),
        },
        UiTranscriptMessage {
            insert_at: 0,
            message: Message::user("u0-b"),
        },
        UiTranscriptMessage {
            insert_at: 2,
            message: Message::user("u2-before-m2"),
        },
        UiTranscriptMessage {
            insert_at: 3,
            message: Message::assistant("u3-a"),
        },
        UiTranscriptMessage {
            insert_at: 3,
            message: Message::user("u3-b"),
        },
        UiTranscriptMessage {
            insert_at: 99,
            message: Message::user("u99-omitted"),
        },
    ];
    assert!(!app.transcript_is_empty());
    let expected_sorted = naive_merge(&app);
    let cloned_sorted = app.transcript_messages();
    let refs_sorted: Vec<Message> = app.transcript_message_refs().into_iter().cloned().collect();
    assert_eq!(cloned_sorted, expected_sorted);
    assert_eq!(refs_sorted, expected_sorted);
    assert_eq!(
        app.last_user_transcript_message()
            .and_then(|m| m.content.as_deref()),
        Some("u3-b")
    );

    // Unsorted UI messages with ties and beyond-end entries.
    app.ui_messages = vec![
        UiTranscriptMessage {
            insert_at: 3,
            message: Message::assistant("end-1"),
        },
        UiTranscriptMessage {
            insert_at: 9,
            message: Message::user("omitted-late"),
        },
        UiTranscriptMessage {
            insert_at: 0,
            message: Message::user("start-1"),
        },
        UiTranscriptMessage {
            insert_at: 2,
            message: Message::user("mid-1"),
        },
        UiTranscriptMessage {
            insert_at: 2,
            message: Message::assistant("mid-2"),
        },
        UiTranscriptMessage {
            insert_at: 0,
            message: Message::assistant("start-2"),
        },
        UiTranscriptMessage {
            insert_at: 3,
            message: Message::assistant("end-2"),
        },
    ];
    let expected_unsorted = naive_merge(&app);
    let refs_unsorted: Vec<Message> = app.transcript_message_refs().into_iter().cloned().collect();
    assert_eq!(app.transcript_messages(), expected_unsorted);
    assert_eq!(refs_unsorted, expected_unsorted);
    // m2-user comes after mid-1 (insert_at=2) and before end-1/end-2 (assistants).
    assert_eq!(
        app.last_user_transcript_message()
            .and_then(|m| m.content.as_deref()),
        Some("m2-user")
    );

    let mut state = TuiState {
        scroll_offset: 4,
        ..TuiState::default()
    };
    state.refresh_sticky_prompt(&app);
    assert_eq!(state.sticky_prompt, "m2-user");
    state.scroll_offset = 0;
    state.refresh_sticky_prompt(&app);
    assert!(state.sticky_prompt.is_empty());

    // Messages without User, only UI User messages.
    app.messages = vec![Message::assistant("only-assistant")];
    app.ui_messages = vec![
        UiTranscriptMessage {
            insert_at: 0,
            message: Message::user("ui-first"),
        },
        UiTranscriptMessage {
            insert_at: 0,
            message: Message::user("ui-second"),
        },
    ];
    assert_eq!(
        app.last_user_transcript_message()
            .and_then(|m| m.content.as_deref()),
        Some("ui-second")
    );
}

#[test]
fn huge_history_2000_messages_200_ui_50_stream_deltas_and_100_cache_hits() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::message_window::streaming_cache_tests::huge_history_2000_messages_200_ui_50_stream_deltas_and_100_cache_hits",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.messages.clear();
    app.ui_messages.clear();
    for i in 0..2000usize {
        match i % 3 {
            0 => app.messages.push(Message::user(format!("Prompt #{i}"))),
            1 => app.messages.push(Message::assistant(format!(
                "Answer #{i} with **bold** and `code_{i}`."
            ))),
            _ => app.messages.push(Message::tool_result(
                format!("call_{}", i - 1),
                format!("ok line {i}"),
            )),
        }
    }
    for u in 0..200usize {
        app.ui_messages.push(UiTranscriptMessage {
            insert_at: (u * 10).min(2000),
            message: Message::assistant(format!("Notice #{u}")),
        });
    }

    let mut state = TuiState {
        processing: true,
        ..TuiState::default()
    };
    let _ = draw_buffer(&app, &mut state, 120, 40);
    let hist_ptr = state.transcript_cache.lines.as_ptr();
    let hist_len = state.transcript_cache.lines.len();
    assert_eq!(state.transcript_cache.total_messages, 2200);

    // 50 streamed token deltas must NEVER rebuild history_lines.
    for d in 0..50usize {
        state
            .stream_buffer
            .push_str(&format!(" tok_{d} `v{d}` **s{d}**."));
        if d % 10 == 9 {
            state.stream_buffer.push('\n');
        }
        let _ = draw_buffer(&app, &mut state, 120, 40);
        assert_eq!(state.transcript_cache.lines.as_ptr(), hist_ptr);
        assert_eq!(state.transcript_cache.lines.len(), hist_len);
    }
    assert_cold_parity(&app, &mut state, 120, 40, "N=2000 after 50 stream deltas");

    // 100 spinner/scroll cache-hit redraws must reuse BOTH history_lines and stream_lines.
    let stream_ptr = state.transcript_cache.stream_lines.as_ptr();
    let stream_len = state.transcript_cache.stream_lines.len();
    state.auto_follow_transcript = false;
    for frame_idx in 0..100usize {
        state.tick_spinner();
        state.scroll_offset = frame_idx % 12;
        state.refresh_sticky_prompt(&app);
        let _ = draw_buffer(&app, &mut state, 120, 40);
        assert_eq!(state.transcript_cache.lines.as_ptr(), hist_ptr);
        assert_eq!(state.transcript_cache.stream_lines.as_ptr(), stream_ptr);
        assert_eq!(state.transcript_cache.stream_lines.len(), stream_len);
    }

    // Complete stream and commit message -> O(1) stream clear + incremental history append.
    let reply = std::mem::take(&mut state.stream_buffer);
    state.processing = false;
    state.auto_follow_transcript = true;
    app.messages.push(Message::assistant(reply));
    assert_cold_parity(&app, &mut state, 120, 40, "N=2000 after stream commit");
    assert_eq!(state.transcript_cache.total_messages, 2201);
    assert!(state.transcript_cache.stream_lines.is_empty());
}

#[test]
fn fast_fingerprints_distinguish_fields_lengths_and_domain_boundaries() {
    let mut a = Message::assistant("ab");
    a.tool_call_id = Some("c".into());
    let mut b = Message::assistant("a");
    b.tool_call_id = Some("bc".into());
    assert_ne!(message_fingerprint(&a), message_fingerprint(&b));

    let mut none_content = Message::assistant("");
    none_content.content = None;
    let empty_content = Message::assistant("");
    assert_ne!(
        message_fingerprint(&none_content),
        message_fingerprint(&empty_content)
    );

    // Exercise exact 8-byte multiples and non-multiples for stream_buffer_fingerprint.
    let mut seen = HashSet::new();
    for len in [0usize, 1, 7, 8, 9, 15, 16, 17] {
        let s = "x".repeat(len);
        assert!(seen.insert(stream_buffer_fingerprint(&s)), "len {len}");
    }
    assert_ne!(
        stream_buffer_fingerprint("abcdefgh"),
        stream_buffer_fingerprint("abcdefgi")
    );
}
