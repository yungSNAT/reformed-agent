use std::borrow::Cow;

use egui_kittest::Harness;
use reformed_desktop::terminal_pane::{
    show_terminal_pane, strip_osc52_sequences, TerminalPaneAction, TerminalPaneState,
    TERMINAL_PANE_MAX_OUTPUT_BYTES,
};

#[test]
fn strip_osc52_removes_bel_st_and_unterminated_sequences() {
    let bel = "before\x1b]52;c;SGVsbG8=\x07after";
    assert_eq!(strip_osc52_sequences(bel), "beforeafter");

    let st = "one\x1b]52;p;?\x1b\\two";
    assert_eq!(strip_osc52_sequences(st), "onetwo");

    let unterminated = "safe\x1b]52;c;poisoned_clipboard_payload";
    assert_eq!(strip_osc52_sequences(unterminated), "safe");

    let plain = "plain text without osc52";
    let fast = strip_osc52_sequences(plain);
    assert!(matches!(fast, Cow::Borrowed(_)));
    assert_eq!(fast, plain);
}

#[test]
fn append_output_bounds_retained_text_to_max_bytes() {
    let mut state = TerminalPaneState::default();
    let chunk = "a".repeat(TERMINAL_PANE_MAX_OUTPUT_BYTES + 128);
    state.append_output(&chunk);
    assert!(state.truncated);
    assert_eq!(state.output().len(), TERMINAL_PANE_MAX_OUTPUT_BYTES);
    state.clear_output();
    assert!(!state.truncated);
    assert!(state.output().is_empty());
}

#[test]
fn terminal_pane_renders_unsupported_and_truncated_states() {
    let mut unsupported = TerminalPaneState::default();
    unsupported.unsupported_reason = Some("Windows PTY not supported yet".into());
    let mut harness = Harness::builder().allow_missing_glyphs().build_ui_state(
        |ui, state: &mut TerminalPaneState| {
            let act = show_terminal_pane(ui, state);
            assert!(act.is_none());
        },
        unsupported.clone(),
    );
    harness.run();

    unsupported.unsupported_reason = None;
    unsupported.truncated = true;
    unsupported.append_output("hello\x1b]52;c;SECRET\x07 world");
    unsupported.input_line = "pwd".into();
    let mut harness = Harness::builder().allow_missing_glyphs().build_ui_state(
        |ui, state: &mut TerminalPaneState| {
            let _ = show_terminal_pane(ui, state);
        },
        unsupported,
    );
    harness.run();
    let _ = TerminalPaneAction::Detach;
    let _ = TerminalPaneAction::Close;
    let _ = TerminalPaneAction::SendInput("pwd\n".into());
}
