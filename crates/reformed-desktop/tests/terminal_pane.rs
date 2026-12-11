use egui_kittest::Harness;
use reformed_desktop::terminal_pane::{
    show_terminal_pane, strip_osc52_sequences, TerminalPaneAction, TerminalPaneState,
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
    assert_eq!(strip_osc52_sequences(plain), plain);
}

#[test]
fn terminal_pane_renders_unsupported_and_truncated_states() {
    let mut unsupported = TerminalPaneState {
        unsupported_reason: Some("Windows PTY not supported yet".into()),
        ..Default::default()
    };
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
    unsupported.output = "hello\x1b]52;c;SECRET\x07 world".into();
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
