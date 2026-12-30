// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use clap::Parser;
use crossterm::event::KeyModifiers;
use jiff::SignedDuration;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::{json, Value};

use super::*;
use crate::app::sub_agents::tests::{save_sub_agent, sub_agent_record};
use crate::app::ApprovalRequest;

async fn new_app() -> App {
    let cli = crate::cli::Cli::try_parse_from(["hermes"]).unwrap();
    App::new(cli).await.unwrap()
}

/// An app with 1 running sub-agent, whose reply runs.
async fn app_in_a_reply() -> (App, TuiState) {
    let app = new_app().await;
    let record = sub_agent_record(&app.session_id, "started", Timestamp::now());
    save_sub_agent(&app, "one.json", &record);
    let mut state = TuiState::default();
    state.begin_processing_cycle("fixture");
    (app, state)
}

async fn wait_for_rows(state: &mut TuiState) -> Vec<String> {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !show(state).await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the records are read");
    let modal = state.modal.as_ref().unwrap();
    assert!(matches!(modal.kind, PickerKind::SubAgents));
    assert_eq!(modal.filtered_indices.len(), modal.items.len());
    modal.items.iter().map(|item| item.label.clone()).collect()
}

async fn press(app: &mut App, state: &mut TuiState, code: KeyCode) {
    let action = state.handle_modal_key(KeyEvent::new(code, KeyModifiers::NONE));
    dispatch_modal_action(action, app, state).await.unwrap();
}

fn screen(app: &App, state: &mut TuiState, width: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
    let theme = Theme::default_theme();
    terminal
        .draw(|frame| {
            render(frame, app, state, &theme);
            approval_prompt::render(frame, state, &theme);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows = buffer.content().chunks(width.into());
    rows.map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_list_opens_during_a_reply_and_when_idle() {
    if !crate::isolated_test_profile::enter(
        "tui::sub_agent_list::tests::the_list_opens_during_a_reply_and_when_idle",
    ) {
        return;
    }
    let (mut app, mut state) = app_in_a_reply().await;
    for input in ["/agents", " /agents list ", "/Agents LIST"] {
        state.input = input.to_string();
        assert!(!can_submit_input(&mut app, &mut state), "{input}");
        assert_eq!(state.modal.as_ref().unwrap().title, "Sub-agents (loading)");
        assert_eq!(state.input, "", "{input}");
        assert_eq!(queued_messages::summary(&state), None, "{input}");
        let rows = wait_for_rows(&mut state).await;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].starts_with("running for "), "{rows:?}");
        assert!(!show(&mut state).await, "the list is there already");

        // The reply goes on behind the list, and Esc closes only the list.
        state.stream_buffer.clear();
        process_stream_lane_event(&mut app, &mut state, Event::StreamDelta("more".into()));
        assert_eq!(state.stream_buffer, "more");
        assert!(state.modal_active());
        press(&mut app, &mut state, KeyCode::Esc).await;
        assert!(!state.modal_active() && state.processing);
        assert!(app.messages.is_empty());
    }

    let refused = [
        "/agents status",
        "/agents pause",
        "/agents resume",
        "/agents doctor",
        "/agents list all",
        "/help list",
        "/help",
    ];
    for input in refused {
        state.input = input.to_string();
        state.status_message.clear();
        assert!(!can_submit_input(&mut app, &mut state), "{input}");
        assert!(!state.modal_active(), "{input}");
        assert_eq!(state.input, input);
        assert!(state.status_message.starts_with("Still processing"));
    }
    state.input = "agents".to_string();
    assert!(!can_submit_input(&mut app, &mut state));
    assert!(!state.modal_active(), "a message is not the command");

    let mut state = TuiState::default();
    for input in ["/agents", "/agents list"] {
        assert!(try_handle_tui_slash_command(&mut app, &mut state, input).await);
        assert_eq!(wait_for_rows(&mut state).await.len(), 1, "{input}");
        press(&mut app, &mut state, KeyCode::Esc).await;
    }
    for input in refused {
        assert!(!try_handle_tui_slash_command(&mut app, &mut state, input).await);
        assert!(!state.modal_active(), "{input}");
    }
    let (events, _lane) = mpsc::unbounded_channel();
    app.set_stream_handle(Some(StreamHandle::from(events)));
    let other = commands::handle_slash_command(&mut app, "/agents", &["other"]).await;
    other.unwrap();
    let said = app.ui_messages.last().unwrap().message.content.as_deref();
    let usage = "Usage: /agents [list|status|pause|resume|doctor]";
    assert_eq!(said, Some(usage));
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_are_running_first_then_the_last_that_ended_and_at_most_20() {
    if !crate::isolated_test_profile::enter(
        "tui::sub_agent_list::tests::rows_are_running_first_then_the_last_that_ended_and_at_most_20",
    ) {
        return;
    }
    let mut app = new_app().await;
    let now = Timestamp::now();
    let ago = |seconds: i64| now - SignedDuration::from_secs(seconds);
    app.process_started_at = ago(400);
    let chat = app.session_id.clone();
    let save = |name: &str, status: &str, started: i64, ended: Option<i64>, rest: Value| {
        let mut record = sub_agent_record(&chat, status, ago(started));
        let fields = record.as_object_mut().unwrap();
        fields.extend(rest.as_object().unwrap().clone());
        if let Some(ended) = ended {
            fields.insert("ended_at".into(), json!(ago(ended).to_string()));
        }
        save_sub_agent(&app, name, &record);
    };
    let task = "\u{1b}[31mRed\u{1b}[0m\n\tline\u{7} \u{202e}two\r\n";
    save(
        "a.json",
        "started",
        90,
        None,
        json!({"task": task, "model": "small\u{1b}[2J:1"}),
    );
    save(
        "b.json",
        "started",
        30,
        None,
        json!({"task": "x".repeat(5_000)}),
    );
    save("c.json", "started", -30, None, json!({}));
    save("d.json", "completed", 7_300, Some(100), json!({}));
    save("e.json", "failed", 60, Some(50), json!({}));
    save("f.json", "cancelled", 6_000, Some(5_955), json!({}));
    save("g.json", "timeout", 900, Some(300), json!({}));
    save("h.json", "started", 500, None, json!({}));
    let mut other = sub_agent_record("other", "started", now);
    other["task"] = json!("Another chat");
    save_sub_agent(&app, "other.json", &other);

    let records = SubAgentRecords::of(&app);
    let labels = || -> Vec<String> {
        let rows = rows(&records, now);
        rows.into_iter()
            .map(|row| format!("{} • {}", row.label, row.detail))
            .collect()
    };
    let long = format!("running for 30s • {}", "x".repeat(200));
    assert_eq!(
        labels(),
        [
            "running for 0s • Check the fixtures • chat model",
            &format!("{} • chat model", truncate_chars(&long, 200)),
            "running for 2m • Red line two • small:1",
            "failed after 10s • Check the fixtures • chat model",
            "finished after 2h • Check the fixtures • chat model",
            "timed out after 10m • Check the fixtures • chat model",
            "interrupted after ? • Check the fixtures • chat model",
            "cancelled after 45s • Check the fixtures • chat model",
        ]
    );

    for index in 0..13 {
        save(
            &format!("more-{index}.json"),
            "completed",
            5,
            Some(1),
            json!({}),
        );
    }
    let labels = labels();
    assert_eq!(labels.len(), 20);
    assert!(labels[2].starts_with("running for 2m"));
    assert!(labels[3].starts_with("finished after 4s"));
    assert!(labels[19].starts_with("interrupted"), "{labels:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_only_move_through_the_list_and_each_row_is_one_line() {
    if !crate::isolated_test_profile::enter(
        "tui::sub_agent_list::tests::keys_only_move_through_the_list_and_each_row_is_one_line",
    ) {
        return;
    }
    let (mut app, mut state) = app_in_a_reply().await;
    let mut wide = sub_agent_record(&app.session_id, "started", app.process_started_at);
    wide["task"] = json!(format!("Wide {}", "\u{8868} ".repeat(120)));
    save_sub_agent(&app, "wide.json", &wide);
    state.input = "/agents".to_string();
    assert!(!can_submit_input(&mut app, &mut state));
    assert_eq!(wait_for_rows(&mut state).await.len(), 2);

    let rows = screen(&app, &mut state, 100);
    let first = rows
        .iter()
        .position(|row| row.contains("1. running for") && row.contains("Check the fixtures"))
        .expect("the newest one is first");
    assert!(rows[first + 1].contains("2. running for") && rows[first + 1].contains("Wide"));
    assert!(!rows[first + 2].contains('\u{8868}'), "{rows:#?}");
    let footer = "↑↓ move • PgUp/PgDn page • Esc close";
    assert!(rows.iter().any(|row| row.contains(footer)));
    assert!(rows
        .iter()
        .any(|row| row.contains("Sub-agents of this chat")));

    state.status_message = "as before".to_string();
    let shown = app.ui_messages.len();
    for code in [
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::Char('1'),
        KeyCode::Char(' '),
    ] {
        press(&mut app, &mut state, code).await;
        assert!(state.modal_active() && state.processing, "{code:?}");
    }
    assert_eq!(state.status_message, "as before");
    assert_eq!((state.input.as_str(), app.ui_messages.len()), ("", shown));
    assert!(!app.interrupt_controller.is_interrupted());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_shows_status_time_task_and_model_at_80_columns() {
    if !crate::isolated_test_profile::enter(
        "tui::sub_agent_list::tests::a_row_shows_status_time_task_and_model_at_80_columns",
    ) {
        return;
    }
    let app = new_app().await;
    let now = Timestamp::now();
    let ago = |seconds: i64| now - SignedDuration::from_secs(seconds);
    let long_model = "anthropic/claude-opus-5.6-with-a-long-name".repeat(9);
    let wide_task = "\u{8868}".repeat(120);
    for (name, status, started, ended, task, model) in [
        (
            "a.json",
            "timeout",
            900,
            Some(300),
            "Compare the retry limits of both clients",
            "google/gemini-3-flash-preview",
        ),
        ("b.json", "started", 500, None, &wide_task, &long_model),
        (
            "c.json",
            "completed",
            700,
            Some(690),
            "Check the fixtures",
            "small:1",
        ),
    ] {
        let mut record = sub_agent_record(&app.session_id, status, ago(started));
        record["ended_at"] = json!(ended.map(|ended| ago(ended).to_string()));
        record["task"] = json!(task);
        record["model"] = json!(model);
        save_sub_agent(&app, name, &record);
    }
    let mut state = TuiState::default();
    open(&mut state, &app);
    wait_for_rows(&mut state).await;

    let rows = screen(&app, &mut state, 80);
    let shown = |text: &str| rows.iter().filter(|row| row.contains(text)).count();
    for text in [
        "▶   1. timed out after 10m • Compare the re… • google/gemini-3-flash-…  │",
        "    2. interrupted after ? • \u{8868}",
        "\u{8868} … • anthropic/claude-opus-…  │",
        "    3. finished after 10s • Check the fixtures • small:1  ",
    ] {
        assert_eq!(shown(text), 1, "{text}: {rows:#?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_without_sub_agents_says_so_and_a_closed_list_stays_closed() {
    if !crate::isolated_test_profile::enter(
        "tui::sub_agent_list::tests::a_chat_without_sub_agents_says_so_and_a_closed_list_stays_closed",
    ) {
        return;
    }
    let mut app = new_app().await;
    let mut state = TuiState::default();
    open(&mut state, &app);
    assert!(wait_for_rows(&mut state).await.is_empty());
    let rows = screen(&app, &mut state, 100);
    let empty = "This chat has not started any sub-agents";
    assert!(rows.iter().any(|row| row.contains(empty)), "{rows:#?}");

    open(&mut state, &app);
    press(&mut app, &mut state, KeyCode::Esc).await;
    assert!(state.sub_agent_rows.is_none());
    assert!(!show(&mut state).await && !state.modal_active());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approval_prompt_comes_before_the_list() {
    if !crate::isolated_test_profile::enter(
        "tui::sub_agent_list::tests::an_approval_prompt_comes_before_the_list",
    ) {
        return;
    }
    let (app, mut state) = app_in_a_reply().await;
    open(&mut state, &app);
    wait_for_rows(&mut state).await;
    let params = json!({"command": "chmod 777 no-such-fixture"});
    let (request, mut answered) = ApprovalRequest::new(params, "/srv".to_string());
    state.approvals.push(request);
    let rows = screen(&app, &mut state, 100);
    assert!(rows
        .iter()
        .any(|row| row.contains("▶ Refuse    Allow once")));

    let shown = Instant::now();
    state.approvals.shown(shown);
    for (seconds, code) in [(5, KeyCode::Tab), (10, KeyCode::Enter)] {
        let key = TerminalEvent::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let read_at = shown + Duration::from_secs(seconds);
        assert!(approval_prompt::intercept(key, &mut state, read_at).is_none());
        screen(&app, &mut state, 100);
        state.approvals.shown(read_at);
    }
    assert_eq!(answered.try_recv(), Ok(true));
    assert!(state.modal_active() && state.processing);
}

#[test]
fn help_and_completions_offer_the_list() {
    let help = commands::help_for("/agents").unwrap();
    assert_eq!(
        help,
        "List this chat's sub-agents (`list|status|pause|resume|doctor`)"
    );
    let offered = commands::autocomplete_contextual("/agents l");
    assert!(
        offered.iter().any(|entry| entry.contains("list")),
        "{offered:?}"
    );
}
