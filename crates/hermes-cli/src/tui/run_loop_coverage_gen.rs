// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::{forward_terminal_events, next_events, tui_event, TerminalEvent, PASTED_KEY_GAP};
use crossterm::event::{
    Event as CrosstermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent,
    MouseEventKind,
};
use std::time::{Duration, Instant};

/// The press and release of each key, as Windows reports typed and pasted text.
fn windows_keys(text: &str) -> Vec<CrosstermEvent> {
    text.chars()
        .flat_map(|c| {
            let (code, modifiers) = match c {
                '\r' => (KeyCode::Enter, KeyModifiers::NONE),
                '\n' => (KeyCode::Enter, KeyModifiers::CONTROL),
                '\t' => (KeyCode::Tab, KeyModifiers::NONE),
                '@' => (KeyCode::Char(c), KeyModifiers::CONTROL | KeyModifiers::ALT),
                c if c.is_uppercase() => (KeyCode::Char(c), KeyModifiers::SHIFT),
                c => (KeyCode::Char(c), KeyModifiers::NONE),
            };
            [KeyEventKind::Press, KeyEventKind::Release]
                .map(|kind| CrosstermEvent::Key(KeyEvent::new_with_kind(code, modifiers, kind)))
        })
        .collect()
}

/// What [`next_events`] gives when `events` are ready, and how many of them it leaves.
fn read_from(events: &[CrosstermEvent], gap: Option<Duration>) -> (Vec<CrosstermEvent>, usize) {
    let mut ready = events.iter().cloned();
    let read = next_events(|_| ready.next(), gap);
    (read, ready.len())
}

#[test]
fn lines_pasted_as_keys_become_one_paste() {
    let gap = Some(PASTED_KEY_GAP);
    let paste = |text: &str| CrosstermEvent::Paste(text.to_string());
    for text in ["one\ntwo", "\n\tif A@b:\n\n", "a\nb"] {
        for line_break in ["\r", "\n", "\r\n"] {
            let keys = windows_keys(&text.replace('\n', line_break));
            assert_eq!(
                read_from(&keys, gap),
                (vec![paste(text)], 0),
                "{line_break:?}"
            );
        }
    }
    // Raw CR, LF and CRLF characters from a PTY normalise to LF without doubling.
    let key = |c| CrosstermEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    for seq in [
        vec![key('a'), key('\r'), key('b')],
        vec![key('a'), key('\n'), key('b')],
        vec![key('a'), key('\r'), key('\n'), key('b')],
    ] {
        assert_eq!(read_from(&seq, gap), (vec![paste("a\nb")], 0));
    }
    let shutdown = std::sync::atomic::AtomicBool::new(false);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut seq = vec![key('x'), key('y')].into_iter();
    let mut next_event = |_| seq.next();
    let started = Instant::now();
    assert!(forward_terminal_events(
        &shutdown,
        &mut next_event,
        None,
        &tx
    ));
    assert!(matches!(
        rx.try_recv(),
        Ok((TerminalEvent::Key(_), read_at)) if (started..=Instant::now()).contains(&read_at)
    ));
    shutdown.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(forward_terminal_events(
        &shutdown,
        &mut next_event,
        None,
        &tx
    ));
    assert!(rx.try_recv().is_err());
    assert_eq!(seq.next(), Some(key('y')));
    shutdown.store(false, std::sync::atomic::Ordering::Relaxed);
    drop(rx);
    assert!(!forward_terminal_events(
        &shutdown,
        |_| Some(key('z')),
        None,
        &tx
    ));
    // What ends the paste comes after it, and later events wait.
    let mut events = windows_keys("a\nb");
    events.extend([CrosstermEvent::Resize(80, 24), CrosstermEvent::FocusLost]);
    assert_eq!(
        read_from(&events, gap),
        (vec![paste("a\nb"), CrosstermEvent::Resize(80, 24)], 1)
    );
}

#[test]
fn typed_keys_stay_keys() {
    let gap = Some(PASTED_KEY_GAP);
    for text in ["", "a", "\r", "\n", "ab\r", "ab\r\r", "ab\n\r", "one line"] {
        let keys = windows_keys(text);
        assert_eq!(read_from(&keys, gap), (keys.clone(), 0), "{text:?}");
    }
    // Only the press of the line feed after a carriage return goes.
    let mut line = windows_keys("ab\r\n");
    assert_eq!(line.len(), 8);
    let read = read_from(&line, gap);
    line.remove(6);
    assert_eq!(read, (line, 0));
    // A line break or tab with a modifier, or raw Ctrl+C, is not pasted text.
    for stopper in [
        KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
        KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT),
        KeyEvent::new(KeyCode::Char('\n'), KeyModifiers::ALT),
        KeyEvent::new(KeyCode::Char('\u{3}'), KeyModifiers::NONE),
    ] {
        let mut keys = windows_keys("a");
        keys.push(CrosstermEvent::Key(stopper));
        keys.extend(windows_keys("b"));
        assert_eq!(
            read_from(&keys, gap),
            (keys[..3].to_vec(), 2),
            "{stopper:?}"
        );
    }
    // A runaway burst stops at MAX_PASTED_KEY_EVENTS.
    let mut emitted = 0usize;
    let bounded = next_events(
        |_| {
            emitted += 1;
            Some(CrosstermEvent::Key(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::NONE,
            )))
        },
        gap,
    );
    assert_eq!(bounded.len(), super::MAX_PASTED_KEY_EVENTS);
    assert_eq!(emitted, super::MAX_PASTED_KEY_EVENTS);
    // Without a gap, one event is read at a time.
    let keys = windows_keys("a\nb");
    assert_eq!(read_from(&keys, None), (keys[..1].to_vec(), 5));
}

#[test]
fn keys_are_awaited_for_the_gap_only() {
    let mut waits = Vec::new();
    let mut ready = windows_keys("a").into_iter();
    next_events(
        |wait| {
            waits.push(wait);
            ready.next()
        },
        Some(PASTED_KEY_GAP),
    );
    assert_eq!(waits[0], Duration::from_millis(16));
    assert_eq!(waits[1..3], [PASTED_KEY_GAP, PASTED_KEY_GAP]);
    assert_eq!(waits[3..], [Duration::ZERO; 3]);
}

#[test]
fn keys_that_are_ready_after_the_gap_belong_to_the_paste() {
    // The Ctrl of each line feed uses up the gap.
    let mut ready = windows_keys("a\nb").into_iter().peekable();
    let line_feed = windows_keys("\n").remove(0);
    let events = next_events(
        |wait| {
            let used_up = !wait.is_zero() && ready.peek() == Some(&line_feed);
            (!used_up).then(|| ready.next()).flatten()
        },
        Some(PASTED_KEY_GAP),
    );
    assert_eq!(events, [CrosstermEvent::Paste("a\nb".to_string())]);
}

#[test]
fn focus_changes_do_not_schedule_terminal_input() {
    assert!(tui_event(CrosstermEvent::FocusGained).is_none());
    assert!(tui_event(CrosstermEvent::FocusLost).is_none());
}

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

#[tokio::test]
async fn tui_shutdown_waits_for_an_os_signal() {
    // Dropping the signal stream does not restore the process's original handlers.
    if !crate::isolated_test_profile::enter(
        "tui::coverage_gen_tui_run_loop::tui_shutdown_waits_for_an_os_signal",
    ) {
        return;
    }
    let mut event = std::pin::pin!(super::shutdown_event(|| {}));
    assert!(futures::poll!(&mut event).is_pending());
}

#[cfg(unix)]
#[tokio::test]
async fn signal_registration_failure_ends_the_wait_immediately() {
    let unavailable = || Err(std::io::Error::other("signal unavailable"));
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        super::wait_for_unix_signal(unavailable(), unavailable(), unavailable(), || {}),
    )
    .await
    .expect("registration failure must not wait for a signal");
}
