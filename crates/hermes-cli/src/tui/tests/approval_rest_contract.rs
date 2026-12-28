// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// How a prompt closes.
#[derive(Clone, Copy, Debug)]
enum Close {
    Answer(KeyCode),
    WithdrawBeforeAKey,
    WithdrawBeforeAFrame,
    Shrink,
}

/// An interface whose last prompt left the screen just now, with half a message in the composer.
fn closed(how: Close) -> Screen {
    let mut screen = Screen::new(80, 24);
    screen.state.input = "delete the old".to_string();
    let mut answered = screen.ask_command(COMMAND);
    screen.draw();
    match how {
        Close::Answer(code) => screen.press(code),
        Close::WithdrawBeforeAKey => {
            drop(answered);
            screen.press(KeyCode::Enter);
            screen.draw();
            return screen;
        }
        Close::WithdrawBeforeAFrame => {
            drop(answered);
            screen.now += REST;
            screen.draw();
            return screen;
        }
        Close::Shrink => {
            screen.now += REST;
            screen.terminal.backend_mut().resize(47, 12);
        }
    }
    screen.draw();
    assert_eq!(outcome(&mut answered), "refused", "{how:?}");
    screen
}

#[test]
fn the_key_that_closed_a_prompt_does_not_reach_the_composer() {
    for how in [
        Close::Answer(KeyCode::Enter),
        Close::Answer(KeyCode::Esc),
        Close::WithdrawBeforeAKey,
        Close::WithdrawBeforeAFrame,
        Close::Shrink,
    ] {
        // Twice at once, held or as other terminals report Enter. Each one starts the rest again.
        let mut screen = closed(how);
        screen.press_after(Duration::ZERO, KeyCode::Enter);
        for code in [
            KeyCode::Esc,
            KeyCode::Enter,
            KeyCode::Char('\r'),
            KeyCode::Esc,
        ] {
            screen.press_after(REST - MILLI, code);
        }
        screen.now += REST;
        for code in [KeyCode::Enter, KeyCode::Esc] {
            let key = TerminalEvent::Key(KeyEvent::new(code, KeyModifiers::NONE));
            assert!(screen.send(key).is_some(), "{how:?} {code:?}");
        }
    }
}

#[test]
fn a_key_read_before_the_prompt_left_the_screen_does_not_reach_the_composer() {
    let mut screen = Screen::new(80, 24);
    let mut answered = screen.ask_command(COMMAND);
    screen.draw();
    screen.press(KeyCode::Enter);
    assert_eq!(outcome(&mut answered), "refused");
    // The interface stands still with the prompt in view, so Enter is pressed again.
    let pressed_again = screen.now + 2 * REST;
    screen.now += 4 * REST;
    screen.draw();
    let left = screen.now;
    for (read_at, passes) in [
        (pressed_again, false),
        (left + REST - MILLI, false),
        (left + 2 * REST, true),
    ] {
        screen.now = read_at;
        let enter = TerminalEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(screen.send(enter).is_some(), passes, "{read_at:?}");
    }
}

#[test]
fn typing_and_stopping_work_as_soon_as_a_prompt_closes() {
    let mut screen = closed(Close::Answer(KeyCode::Enter));
    screen.now += REST - MILLI;
    for (code, modifiers) in [
        (KeyCode::Char('x'), KeyModifiers::NONE),
        (KeyCode::Backspace, KeyModifiers::NONE),
        (KeyCode::Enter, KeyModifiers::SHIFT),
        (KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        let key = TerminalEvent::Key(KeyEvent::new(code, modifiers));
        assert!(screen.send(key).is_some(), "{code:?}");
    }
    let paste = TerminalEvent::Paste("text".to_string());
    assert!(screen.send(paste).is_some());
    assert!(screen.send(TerminalEvent::Shutdown).is_some());

    // None of them put the end of the rest off.
    screen.now += MILLI;
    let enter = TerminalEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(screen.send(enter).is_some());
}
