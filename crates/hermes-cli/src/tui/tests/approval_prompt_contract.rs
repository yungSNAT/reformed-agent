// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use crossterm::event::{KeyModifiers, MouseEventKind};
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::{json, Value};
use tokio::sync::oneshot::{error::TryRecvError, Receiver};

use super::*;

const COMMAND: &str = "chmod 777 no-such-fixture";
const MILLI: Duration = Duration::from_millis(1);

/// An interface with a clock that the test moves.
struct Screen {
    state: TuiState,
    terminal: Terminal<TestBackend>,
    now: Instant,
}

impl Screen {
    fn new(width: u16, height: u16) -> Self {
        Self {
            state: TuiState::default(),
            terminal: Terminal::new(TestBackend::new(width, height)).unwrap(),
            now: Instant::now(),
        }
    }

    fn ask(&mut self, params: Value) -> Receiver<bool> {
        let (request, answered) = ApprovalRequest::new(params, "/srv/\u{7}data".to_string());
        self.state.approvals.push(request);
        answered
    }

    fn ask_command(&mut self, command: &str) -> Receiver<bool> {
        self.ask(json!({ "command": command }))
    }

    /// Draws a frame, which reaches the screen at once, and returns its rows.
    fn draw(&mut self) -> Vec<String> {
        let state = &mut self.state;
        self.terminal
            .draw(|frame| render(frame, state, &Theme::default_theme()))
            .unwrap();
        state.approvals.shown(self.now);
        let buffer = self.terminal.backend().buffer();
        buffer
            .content()
            .chunks(usize::from(buffer.area.width).max(1))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    fn shows(&mut self, text: &str) -> bool {
        self.draw().iter().any(|row| row.contains(text))
    }

    fn send(&mut self, event: TerminalEvent) -> Option<TerminalEvent> {
        intercept(event, &mut self.state, self.now)
    }

    /// Presses `code` once `pause` has passed.
    fn press_after(&mut self, pause: Duration, code: KeyCode) {
        self.now += pause;
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        assert!(self.send(TerminalEvent::Key(key)).is_none());
    }

    fn press(&mut self, code: KeyCode) {
        self.press_after(REST, code);
    }

    fn view(&self) -> &View {
        &self.state.approvals.queue[0].view
    }
}

fn outcome(answered: &mut Receiver<bool>) -> &'static str {
    match answered.try_recv() {
        Ok(true) => "allowed",
        Ok(false) => "answered no",
        Err(TryRecvError::Empty) => "waiting",
        Err(TryRecvError::Closed) => "refused",
    }
}

#[test]
fn enter_refuses_unless_the_user_chooses_to_allow() {
    use KeyCode::{BackTab, Enter, Esc, Left, Right, Tab};
    let cases: [(&[KeyCode], &str); 9] = [
        (&[Enter], "refused"),
        (&[Esc], "refused"),
        (&[Tab, Esc], "refused"),
        (&[Tab, Tab, Enter], "refused"),
        (&[Tab, Enter], "allowed"),
        (&[BackTab, Enter], "allowed"),
        (&[Left, Enter], "allowed"),
        (&[Right, Enter], "allowed"),
        (&[KeyCode::Char('y')], "waiting"),
    ];
    for (keys, expected) in cases {
        let mut screen = Screen::new(80, 24);
        let mut answered = screen.ask_command(COMMAND);
        assert!(screen.shows("▶ Refuse    Allow once"));
        assert!(screen.shows("Tab choose • Enter confirm • Esc refuse"));
        for key in keys {
            assert_eq!(outcome(&mut answered), "waiting", "{keys:?}");
            screen.press(*key);
            screen.draw();
        }
        assert_eq!(outcome(&mut answered), expected, "{keys:?}");
        assert_eq!(screen.shows("Refuse"), expected == "waiting", "{keys:?}");
    }
}

#[test]
fn the_prompt_marks_its_choice_and_takes_the_cursor() {
    let mut screen = Screen::new(80, 24);
    let _answered = screen.ask_command(COMMAND);
    screen.draw();
    screen.press(KeyCode::Tab);
    let rows = screen.draw();
    let choices = rows
        .iter()
        .position(|row| row.contains("  Refuse  ▶ Allow once"))
        .expect("the choices are drawn");
    let cursor = screen.terminal.get_cursor_position().unwrap();
    assert_eq!(cursor, Position::new(1, u16::try_from(choices).unwrap()));
}

#[test]
fn keys_from_before_the_prompt_or_in_a_burst_do_not_answer() {
    let mut screen = Screen::new(80, 24);
    let mut answered = screen.ask_command(COMMAND);
    // Not drawn yet, however long ago it was asked.
    screen.press(KeyCode::Esc);
    screen.press(KeyCode::Esc);
    assert_eq!(outcome(&mut answered), "waiting");

    screen.draw();
    screen.press_after(REST - MILLI, KeyCode::Esc);
    screen.press_after(REST - MILLI, KeyCode::Esc);
    assert_eq!(outcome(&mut answered), "waiting", "still typing");

    // The keyboard has rested: this Tab counts. The Enter right behind it does not.
    screen.press_after(REST, KeyCode::Tab);
    assert!(screen.shows("▶ Allow once"));
    screen.press_after(KEY_GAP - MILLI, KeyCode::Enter);
    screen.press_after(KEY_GAP, KeyCode::Enter);
    screen.press_after(REST - MILLI, KeyCode::Enter);
    assert_eq!(outcome(&mut answered), "waiting", "a burst must rest again");

    screen.press_after(REST, KeyCode::Tab);
    screen.press_after(KEY_GAP, KeyCode::Tab);
    assert!(screen.shows("▶ Allow once"));
    screen.press_after(REST - MILLI, KeyCode::Enter);
    assert_eq!(outcome(&mut answered), "waiting", "allowed without a rest");
    screen.press_after(REST, KeyCode::Enter);
    assert_eq!(outcome(&mut answered), "allowed");
}

#[test]
fn typing_that_goes_on_after_a_pause_does_not_answer() {
    use KeyCode::{Backspace, Char, Enter, Left, Tab};
    let typing = Duration::from_millis(150);
    let cases: [&[KeyCode]; 4] = [
        &[Char('/'), Char('m'), Char('o'), Tab, Enter],
        &[Left, Left, Left, Enter],
        &[Tab, Enter, Enter, Enter],
        &[Tab, Backspace, Enter],
    ];
    for keys in cases {
        let mut screen = Screen::new(80, 24);
        let mut answered = screen.ask_command(COMMAND);
        screen.draw();
        screen.now += REST;
        for key in keys {
            screen.press_after(typing, *key);
            screen.draw();
        }
        assert_eq!(outcome(&mut answered), "waiting", "{keys:?}");
    }

    // Another key takes the choice back, so a later Enter refuses.
    let mut screen = Screen::new(80, 24);
    let mut answered = screen.ask_command(COMMAND);
    screen.draw();
    screen.press(Tab);
    assert!(screen.shows("▶ Allow once"));
    screen.press(Char('x'));
    assert!(screen.shows("▶ Refuse"));
    screen.press(Enter);
    assert_eq!(outcome(&mut answered), "refused");
}

#[test]
fn a_key_counts_from_when_it_was_read_not_handled() {
    // The interface stands still whilst Tab and Enter are pressed close together. It draws and
    // handles them seconds later, with a pause between.
    let mut screen = Screen::new(80, 24);
    let mut answered = screen.ask_command(COMMAND);
    screen.draw();
    let shown = screen.now;
    let read_after = |screen: &mut Screen, pause, code| {
        screen.now = shown;
        screen.press_after(pause, code);
    };
    read_after(&mut screen, REST, KeyCode::Tab);
    screen.now = shown + 4 * REST;
    assert!(screen.shows("▶ Allow once"));
    read_after(&mut screen, REST + KEY_GAP, KeyCode::Enter);
    assert_eq!(outcome(&mut answered), "waiting", "pressed close together");
    // Even a rest between them does not help: the screen still said Refuse when Enter was pressed.
    read_after(&mut screen, 3 * REST, KeyCode::Enter);
    assert_eq!(outcome(&mut answered), "waiting", "pressed unseen");
    assert!(screen.shows("▶ Allow once"));

    // The rest runs from the frame that showed the choice, whatever was read before it.
    read_after(&mut screen, 5 * REST - MILLI, KeyCode::Enter);
    assert_eq!(outcome(&mut answered), "waiting", "too soon");
    read_after(&mut screen, 6 * REST, KeyCode::Enter);
    assert_eq!(outcome(&mut answered), "allowed");
}

#[test]
fn a_key_read_before_the_prompt_was_shown_does_not_start_the_rest() {
    let mut screen = Screen::new(80, 24);
    let mut answered = screen.ask_command(COMMAND);
    let asked = screen.now;
    screen.now = asked + 2 * REST;
    screen.draw();
    for (read_at, allowed) in [
        (asked, false),
        (asked + 3 * REST - MILLI, false),
        (asked + 4 * REST, true),
    ] {
        screen.now = read_at;
        screen.press_after(Duration::ZERO, KeyCode::Tab);
        let allow = screen.state.approvals.queue[0].allow;
        assert_eq!(allow, allowed, "{:?}", read_at - asked);
    }
    assert_eq!(outcome(&mut answered), "waiting");
}

#[test]
fn a_key_read_before_the_frame_that_allows_a_choice_does_not_choose() {
    // Each key is read whilst the interface stands still, a rest before the frame below.
    let tab_from_before = |screen: &mut Screen| {
        let drawn = screen.now;
        screen.now -= REST;
        screen.press_after(Duration::ZERO, KeyCode::Tab);
        assert!(screen.shows("▶ Refuse"));
        screen.now = drawn;
        screen.press(KeyCode::Tab);
    };

    // The last rows were not on the screen yet.
    let mut screen = Screen::new(48, 12);
    let _answered = screen.ask_command(&["chmod 777 x"; 10].join("\n"));
    assert!(screen.shows("Read 8 of 15"));
    screen.press(KeyCode::PageDown);
    screen.now += 4 * REST;
    assert!(screen.shows("Tab choose"));
    tab_from_before(&mut screen);
    assert!(screen.shows("▶ Allow once"));

    // The screen still said Allow once, so this Tab was meant to refuse.
    screen.now += 4 * REST;
    screen.terminal.backend_mut().resize(80, 24);
    assert!(screen.shows("▶ Refuse"));
    tab_from_before(&mut screen);
    assert!(screen.shows("▶ Allow once"));
}

#[test]
fn a_key_with_a_modifier_does_not_answer() {
    let mut screen = Screen::new(80, 24);
    let mut answered = screen.ask_command(COMMAND);
    screen.draw();
    let mut press = |code, modifiers| {
        screen.now += REST;
        let key = TerminalEvent::Key(KeyEvent::new(code, modifiers));
        assert!(screen.send(key).is_none());
        (
            screen.shows("▶ Allow once"),
            outcome(&mut answered).to_string(),
        )
    };
    let waiting = |allow| (allow, "waiting".to_string());
    assert_eq!(press(KeyCode::Left, KeyModifiers::ALT), waiting(false));
    assert_eq!(press(KeyCode::Tab, KeyModifiers::CONTROL), waiting(false));
    assert_eq!(press(KeyCode::Esc, KeyModifiers::ALT), waiting(false));
    // Terminals report Shift+Tab with its modifier.
    assert_eq!(press(KeyCode::BackTab, KeyModifiers::SHIFT), waiting(true));
    assert_eq!(press(KeyCode::Enter, KeyModifiers::SHIFT), waiting(true));
    let (_, answer) = press(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(answer, "allowed");
}

#[test]
fn a_held_key_and_a_paste_do_not_answer() {
    let mut screen = Screen::new(80, 24);
    let mut answered = screen.ask_command(COMMAND);
    screen.draw();
    for code in [KeyCode::Tab, KeyCode::Enter, KeyCode::Esc] {
        screen.now += REST;
        let held = KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat);
        assert!(screen.send(TerminalEvent::Key(held)).is_none());
    }
    assert!(screen.shows("▶ Refuse"));
    screen.now += REST;
    assert!(screen
        .send(TerminalEvent::Paste("\t\n".to_string()))
        .is_none());
    assert_eq!(screen.state.status_message, PASTE_IGNORED);
    assert!(screen.shows("▶ Refuse"));
    assert_eq!(outcome(&mut answered), "waiting");
}

#[test]
fn requests_queue_and_each_needs_its_own_answer() {
    let mut screen = Screen::new(80, 24);
    let mut first = screen.ask_command("chmod 777 first");
    let mut second = screen.ask_command("chmod 777 second");
    assert!(screen.shows("Allow this command? 1 of 2"));
    assert!(screen.shows("chmod 777 first"));
    assert!(!screen.shows("chmod 777 second"));
    screen.press(KeyCode::Tab);
    screen.draw();
    screen.press(KeyCode::Enter);
    assert_eq!(outcome(&mut first), "allowed");

    // Neither the choice nor the rest carries over to a prompt nobody has seen.
    screen.press(KeyCode::Enter);
    assert_eq!(outcome(&mut second), "waiting");
    assert!(screen.shows("chmod 777 second"));
    assert!(screen.shows("Allow this command? 1 of 1"));
    assert!(screen.shows("▶ Refuse"));
    screen.press_after(KEY_GAP, KeyCode::Enter);
    assert_eq!(outcome(&mut second), "waiting");
    screen.press(KeyCode::Enter);
    assert_eq!(outcome(&mut second), "refused");
}

#[test]
fn an_answer_to_a_withdrawn_request_does_not_reach_the_next() {
    let mut screen = Screen::new(80, 24);
    let first = screen.ask_command("chmod 777 first");
    let mut second = screen.ask_command("chmod 777 second");
    screen.draw();
    screen.press(KeyCode::Tab);
    drop(first);
    screen.press(KeyCode::Enter);
    assert_eq!(outcome(&mut second), "waiting");

    assert!(screen.shows("chmod 777 second"));
    assert!(screen.shows("▶ Refuse"));
    drop(second);
    assert!(!screen.shows("Refuse"));
}

/// The rows of the body at 48 by 12, without the border.
fn body(screen: &mut Screen) -> Vec<String> {
    screen.draw()[1..9]
        .iter()
        .map(|row| row.chars().skip(1).take(46).collect::<String>())
        .map(|row| row.trim_end().to_string())
        .collect()
}

fn long_command() -> String {
    let files: Vec<_> = (0..200).map(|index| format!("f{index:03}")).collect();
    format!("chmod 777 {}", files.join(","))
}

#[test]
fn a_long_command_is_shown_whole_before_it_can_be_allowed() {
    let command = long_command();
    let mut screen = Screen::new(48, 12);
    let mut answered = screen.ask_command(&command);
    let mut rows = body(&mut screen);
    assert!(screen.shows("Read 8 of "));
    while !screen.view().read_in_full() {
        screen.press(KeyCode::Tab);
        assert!(screen.shows("▶ Refuse"), "allowed unread");
        screen.press(KeyCode::Down);
        rows.push(body(&mut screen).pop().unwrap());
        assert!(rows.len() <= screen.view().rows, "Down does not scroll");
    }
    assert_eq!(rows.len(), screen.view().rows);
    let heading = rows.iter().position(|row| row == "Command").unwrap();
    let shown = &rows[heading + 1..];
    assert!(shown[0].starts_with("  chmod"));
    assert!(shown[1..].iter().all(|row| row.starts_with("↪ ")));
    let text: String = shown.iter().flat_map(|row| row.chars().skip(2)).collect();
    assert_eq!(text, command);

    screen.press(KeyCode::Tab);
    assert!(screen.shows("▶ Allow once"));
    screen.press(KeyCode::Enter);
    assert_eq!(outcome(&mut answered), "allowed");
}

#[test]
fn rows_that_were_scrolled_past_undrawn_stay_unread() {
    let mut screen = Screen::new(48, 12);
    let _answered = screen.ask_command(&long_command());
    screen.draw();
    assert_eq!((screen.view().page, screen.view().read), (8, 8));
    screen.press(KeyCode::PageDown);
    screen.press(KeyCode::PageDown);
    screen.draw();
    assert_eq!((screen.view().top, screen.view().read), (16, 8));
    screen.press(KeyCode::PageUp);
    screen.draw();
    assert_eq!((screen.view().top, screen.view().read), (8, 16));
    screen.press(KeyCode::Up);
    screen.draw();
    assert_eq!((screen.view().top, screen.view().read), (7, 16));

    // Straight to the end, past rows that never were on the screen.
    for _ in 0..20 {
        screen.press(KeyCode::PageDown);
    }
    screen.draw();
    let last = screen.view().rows - 8;
    assert_eq!((screen.view().top, screen.view().read), (last, 16));
    screen.press(KeyCode::Tab);
    assert!(screen.shows("▶ Refuse"));
}

#[test]
fn text_wrapped_anew_must_be_read_anew() {
    let mut screen = Screen::new(80, 24);
    let mut answered = screen.ask_command(&long_command());
    screen.draw();
    assert!(screen.view().read_in_full());
    screen.press(KeyCode::Tab);

    // The same width keeps the choice.
    screen.terminal.backend_mut().resize(80, 22);
    assert!(screen.shows("▶ Allow once"));
    screen.terminal.backend_mut().resize(48, 12);
    assert!(screen.shows("▶ Refuse"));
    assert_eq!(screen.view().read, 8);
    screen.press(KeyCode::Tab);
    screen.press(KeyCode::Enter);
    assert_eq!(outcome(&mut answered), "refused");
}

#[test]
fn hidden_characters_are_shown_and_every_setting_is_listed() {
    let mut screen = Screen::new(100, 40);
    let _answered = screen.ask(json!({
        "command": "sudo\u{1b}[2J \u{202e}ls\tx\n\nCommand",
        "workdir": "/srv/data",
        "stdin_data": "yes\u{200b}",
        "pty": true,
        "timeout": 30,
    }));
    let rows: Vec<_> = screen
        .draw()
        .iter()
        .map(|row| row.trim_matches(['│', ' ']).to_string())
        .collect();
    let from = |heading: &str| {
        let at = rows.iter().position(|row| row == heading).unwrap();
        &rows[at + 1..]
    };
    assert_eq!(from("Folder")[0], r"/srv/\u{7}data");
    assert_eq!(from("Command")[0], r"sudo\u{1b}[2J \u{202e}ls\tx");
    assert_eq!(from("Command")[1], "");
    assert_eq!(from("Command")[2], "Command");
    assert_eq!(from("Input")[0], r"yes\u{200b}");
    let mut settings = from("Also sent with the call")[..2].to_vec();
    settings.sort();
    assert_eq!(settings, ["pty: true", "timeout: 30"]);
}

#[test]
fn the_reason_comes_from_the_rule_that_matched() {
    let colors = Theme::default_theme().colors.to_ratatui_colors();
    let text = |params: Value| {
        let (request, _answered) = ApprovalRequest::new(params, "/srv".to_string());
        rows(&request, 80, &colors)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    let finding = detect_dangerous_command(COMMAND).unwrap().description;
    assert_eq!(
        text(json!({ "command": COMMAND })),
        [
            "Reason",
            format!("  {finding}").as_str(),
            "Folder",
            "  /srv",
            "Command",
            "  chmod 777 no-such-fixture",
        ]
    );
    assert_eq!(
        text(json!({ "command": "ls" }))[1],
        "  it matches a rule for risky commands"
    );
    // The input can be what matched, alone or as well.
    let input = text(json!({ "command": "bash", "stdin_data": COMMAND }));
    assert_eq!(
        input[..3],
        ["Reason", format!("  {finding}").as_str(), "Folder"]
    );
    let both = text(json!({ "command": COMMAND, "stdin_data": "rm -rf no-such-fixture" }));
    let second = detect_dangerous_command("rm -rf no-such-fixture").unwrap();
    assert_eq!(both[1], format!("  {finding}"));
    assert_eq!(both[2], format!("  {}", second.description));
}

#[test]
fn a_setting_that_the_tool_ignores_does_not_pass_for_the_folder_or_the_input() {
    let colors = Theme::default_theme().colors.to_ratatui_colors();
    let params = json!({ "command": "ls", "workdir": ["/tmp"], "stdin_data": 7 });
    let (request, _answered) = ApprovalRequest::new(params, "/srv".to_string());
    let rows: Vec<_> = rows(&request, 80, &colors)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(rows[2..4], ["Folder", "  /srv"]);
    assert!(!rows.contains(&"Input".to_string()));
    let mut settings = rows[rows.len() - 3..].to_vec();
    settings[1..].sort();
    assert_eq!(
        settings,
        [
            "Also sent with the call",
            "  stdin_data: 7",
            r#"  workdir: ["/tmp"]"#,
        ]
    );
}

#[test]
fn wrapping_keeps_every_character_within_the_width() {
    assert_eq!(wrap("", 4), [""]);
    assert_eq!(wrap("abcd", 4), ["abcd"]);
    assert_eq!(wrap("ab  cde", 4), ["ab  ", "cde"]);
    assert_eq!(wrap("a漢字b", 4), ["a漢", "字b"]);
}

#[test]
fn a_window_too_small_to_read_in_refuses_every_command() {
    for (width, height) in [(47, 12), (48, 11), (0, 12), (48, 0)] {
        let mut screen = Screen::new(width, height);
        let mut first = screen.ask_command(COMMAND);
        let mut second = screen.ask_command(COMMAND);
        screen.draw();
        assert_eq!(outcome(&mut first), "refused", "{width}x{height}");
        assert_eq!(outcome(&mut second), "refused", "{width}x{height}");
        assert_eq!(screen.state.status_message, TOO_SMALL);
    }
    let mut screen = Screen::new(48, 12);
    let mut answered = screen.ask_command(COMMAND);
    assert!(screen.shows(COMMAND));
    assert_eq!(outcome(&mut answered), "waiting");
}

#[test]
fn stopping_or_closing_refuses_every_command() {
    let ctrl_c = || TerminalEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    for (event, processing, passed_on) in [
        // With no turn to stop, a passed-on Ctrl+C would close the app.
        (ctrl_c(), false, false),
        (ctrl_c(), true, true),
        (TerminalEvent::Shutdown, false, true),
        (TerminalEvent::Interrupt, false, true),
    ] {
        // Even before the prompt is drawn.
        let mut screen = Screen::new(80, 24);
        screen.state.processing = processing;
        let mut first = screen.ask_command(COMMAND);
        let mut second = screen.ask_command(COMMAND);
        assert_eq!(screen.send(event).is_some(), passed_on);
        assert_eq!(outcome(&mut first), "refused");
        assert_eq!(outcome(&mut second), "refused");
    }

    let mut screen = Screen::new(80, 24);
    let mut answered = screen.ask_command(COMMAND);
    drop(screen);
    assert_eq!(outcome(&mut answered), "refused");
}

#[test]
fn text_that_comes_together_counts_as_typing() {
    let text = "ab".to_string();
    for event in [
        TerminalEvent::Typed(text.clone()),
        TerminalEvent::Paste(text),
    ] {
        let mut screen = Screen::new(80, 24);
        let mut answered = screen.ask_command(COMMAND);
        screen.draw();
        screen.press(KeyCode::Tab);
        assert!(screen.shows("▶ Allow once"));
        // The text takes the choice back, and an Enter that comes with it or soon after it answers
        // nothing.
        screen.now += REST;
        assert!(screen.send(event).is_none());
        assert!(screen.shows("▶ Refuse"));
        screen.press_after(Duration::ZERO, KeyCode::Enter);
        screen.press_after(REST - MILLI, KeyCode::Enter);
        assert_eq!(outcome(&mut answered), "waiting");
        screen.press(KeyCode::Enter);
        assert_eq!(outcome(&mut answered), "refused");
    }
}

#[test]
fn other_events_reach_the_interface() {
    let mut screen = Screen::new(80, 24);
    let key = || TerminalEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let mouse = || {
        TerminalEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        })
    };
    assert!(matches!(screen.send(key()), Some(TerminalEvent::Key(_))));
    let paste = TerminalEvent::Paste("text".to_string());
    assert!(matches!(screen.send(paste), Some(TerminalEvent::Paste(text)) if text == "text"));

    let mut answered = screen.ask_command(COMMAND);
    assert!(matches!(
        screen.send(TerminalEvent::Resize),
        Some(TerminalEvent::Resize)
    ));
    assert!(matches!(
        screen.send(mouse()),
        Some(TerminalEvent::Mouse(_))
    ));
    assert_eq!(outcome(&mut answered), "waiting");
}

include!("approval_rest_contract.rs");
