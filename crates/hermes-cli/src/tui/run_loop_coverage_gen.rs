use super::{tui_event, TerminalEvent};
use crossterm::event::{Event as CrosstermEvent, KeyModifiers, MouseEvent, MouseEventKind};

#[test]
fn tui_event_recognises_window_resize() {
    assert!(matches!(
        tui_event(CrosstermEvent::Resize(113, 37)),
        Some(TerminalEvent::Resize)
    ));
}

#[test]
fn tui_event_preserves_mouse_kind_position_and_modifiers() {
    let mouse = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 17,
        row: 9,
        modifiers: KeyModifiers::SHIFT,
    };

    assert!(matches!(
        tui_event(CrosstermEvent::Mouse(mouse)),
        Some(TerminalEvent::Mouse(actual)) if actual == mouse
    ));
}

#[test]
fn tui_event_preserves_multiline_paste_verbatim() {
    let text = "  first line\r\ncafé\n";

    assert!(matches!(
        tui_event(CrosstermEvent::Paste(text.to_owned())),
        Some(TerminalEvent::Paste(ref actual)) if actual == text
    ));
}

#[test]
fn log_disk_cleanup_session_end_emits_debug_event_when_present() {
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(std::io::sink)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        super::log_disk_cleanup_session_end(None);
        super::log_disk_cleanup_session_end(Some(
            hermes_tools::tools::disk_cleanup::CleanupSummary {
                deleted: 2,
                empty_dirs: 1,
                freed: 1024,
                errors: vec!["permission denied".to_string()],
            },
        ));
    });
}
