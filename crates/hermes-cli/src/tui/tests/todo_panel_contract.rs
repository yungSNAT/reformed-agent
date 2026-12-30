// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use serde_json::json;

use super::*;
use crate::tui::tests::build_test_app;

fn started(todos: &mut TodoList, args: Value) {
    todos.on_event(&json!({"ui_event": "tool_start", "todo": args}));
}

fn finished(todos: &mut TodoList, result: Value) {
    todos.on_event(&json!({"ui_event": "tool_complete", "todo": result}));
}

fn created(todos: &mut TodoList, id: &str, title: &str) {
    finished(todos, json!({"status": "ok", "id": id, "title": title}));
}

fn updated(todos: &mut TodoList, id: &str) {
    finished(
        todos,
        json!({"status": "ok", "id": id, "action": "updated"}),
    );
}

/// The model has answered. The calls of that answer follow.
fn step(todos: &mut TodoList) {
    todos.on_event(&json!({"ui_event": "step"}));
}

/// A list of `(title, status)` that this chat created, whose IDs are their places.
fn list(items: &[(&str, &str)]) -> TodoList {
    let mut todos = TodoList::default();
    for (id, (title, status)) in items.iter().enumerate() {
        let id = id.to_string();
        created(&mut todos, &id, title);
        started(
            &mut todos,
            json!({"action": "update", "id": id, "status": status}),
        );
        updated(&mut todos, &id);
    }
    todos
}

#[test]
fn items_created_together_keep_the_order_the_agent_gave_them() {
    let mut todos = TodoList::default();
    created(&mut todos, "first", "Open the ledger");
    step(&mut todos);
    let asked = ["Match", "Lost", "Check", "Check", "Draft"];
    for title in asked {
        started(&mut todos, json!({"action": "create", "title": title}));
    }
    // They end in any order, and 1 fails.
    finished(&mut todos, json!({"error": "no room"}));
    for (id, title) in [
        ("e", "Draft"),
        ("c", "Check"),
        ("a", "Match"),
        ("d", "Check"),
    ] {
        created(&mut todos, id, title);
    }
    step(&mut todos);
    created(&mut todos, "last", "Lost");
    let titles: Vec<_> = todos.shown().map(|item| item.title.as_str()).collect();
    let expected = [
        "Open the ledger",
        "Match",
        "Check",
        "Check",
        "Draft",
        "Lost",
    ];
    assert_eq!(titles, expected);
}

#[test]
fn the_list_follows_the_calls_of_the_tool() {
    let mut todos = TodoList::default();
    assert!(todos.lines(true, 9).is_empty());
    assert!(todos.lines(false, 9).is_empty());
    for (id, title) in [
        ("a", "Rake\nleaves"),
        ("b", "\u{1b}[31mWater\u{1b}[0m  pots"),
        ("c", "Rest"),
        ("d", " \u{200b}\n"),
    ] {
        created(&mut todos, id, title);
    }
    assert_eq!(
        todos.lines(true, 9),
        [
            " ▾ To-do (0/3)",
            "   [ ] Rake leaves",
            "   [ ] Water pots",
            "   [ ] Rest"
        ]
    );

    // 2 updates run at once and finish in the other order. The third does not finish.
    started(
        &mut todos,
        json!({"action": "update", "id": "a", "status": "completed"}),
    );
    started(
        &mut todos,
        json!({"action": "update", "id": "b", "status": "in_progress"}),
    );
    started(
        &mut todos,
        json!({"action": "update", "id": "c", "title": "Never"}),
    );
    started(&mut todos, json!({"action": "list", "id": "c"}));
    assert_eq!(todos.batch.updates.len(), 3);
    for id in ["b", "a", "unknown"] {
        updated(&mut todos, id);
    }
    // A failed call, and an update of an item that the list has not shown.
    finished(&mut todos, Value::Null);
    finished(&mut todos, json!({"status": "completed", "id": "untitled"}));
    assert_eq!(
        todos.lines(true, 9),
        [
            " ▾ To-do (1/3)",
            "   [x] Rake leaves",
            "   [>] Water pots",
            "   [ ] Rest"
        ]
    );
    assert_eq!(todos.lines(false, 9), [" ▸ To-do (1/3) · 2 still pending"]);

    todos.turn_started();
    finished(
        &mut todos,
        json!({"todos": [
            {"id": "b", "title": "Water all pots", "status": "completed"},
            {"id": "c", "title": "", "status": "cancelled"},
        ]}),
    );
    assert_eq!(
        todos.lines(true, 9),
        [
            " ▾ To-do (3/3)",
            "   [x] Rake leaves",
            "   [x] Water all pots",
            "   [-] Rest"
        ]
    );
    assert_eq!(todos.lines(false, 9), [" ▸ To-do (3/3)"]);
}

#[test]
fn a_list_result_adds_no_item_of_another_chat() {
    let mut todos = TodoList::default();
    let old = |n: usize, status: &str| json!({"id": format!("old{n}"), "title": format!("Old {n}"), "status": status});
    let listed = |status| json!({"todos": (0..8).map(|n| old(n, status)).collect::<Vec<_>>()});
    finished(&mut todos, listed("pending"));
    assert!(todos.lines(true, 9).is_empty());
    created(&mut todos, "new", "Fix the parser");
    finished(&mut todos, listed("pending"));
    started(
        &mut todos,
        json!({"action": "update", "id": "new", "status": "in_progress"}),
    );
    updated(&mut todos, "new");
    let new = "   [>] Fix the parser";
    assert_eq!(todos.lines(true, 9), [" ▾ To-do (0/1)", new]);

    // This chat takes on 2 older items. One of them was never listed, so it has no title yet.
    for id in ["old3", "older"] {
        started(
            &mut todos,
            json!({"action": "update", "id": id, "status": "completed"}),
        );
        updated(&mut todos, id);
    }
    let old = "   [x] Old 3";
    assert_eq!(todos.lines(true, 9), [" ▾ To-do (1/2)", old, new]);
    finished(
        &mut todos,
        json!({"todos": [{"id": "older", "title": "Older", "status": "completed"}]}),
    );
    let older = "   [x] Older";
    assert_eq!(todos.lines(true, 9), [" ▾ To-do (2/3)", old, new, older]);
}

#[test]
fn an_open_item_with_no_title_yet_shows_in_the_turn_that_lists_it() {
    let mut todos = TodoList::default();
    let item = json!({"action": "update", "id": "x", "status": "in_progress"});
    started(&mut todos, item);
    updated(&mut todos, "x");
    assert!(todos.lines(true, 9).is_empty());
    todos.turn_started();
    let listed = json!({"id": "x", "title": "Prune", "status": "in_progress"});
    finished(&mut todos, json!({"todos": [listed]}));
    assert_eq!(todos.lines(true, 9), [" ▾ To-do (0/1)", "   [>] Prune"]);
}

#[test]
fn the_arguments_of_a_failed_update_never_show() {
    let status = json!({"action": "update", "id": "0", "status": "completed"});
    let title = json!({"action": "update", "id": "0", "title": "Rake it all"});
    let both = [" ▾ To-do (1/1)", "   [x] Rake it all"];
    let neither = [" ▾ To-do (0/1)", "   [ ] Rake"];
    let retried = [" ▾ To-do (0/1)", "   [ ] Rake it all"];

    // The failed call came first.
    let mut todos = list(&[("Rake", "pending")]);
    step(&mut todos);
    started(&mut todos, status.clone());
    finished(&mut todos, Value::Null);
    step(&mut todos);
    started(&mut todos, title.clone());
    updated(&mut todos, "0");
    assert_eq!(todos.lines(true, 9), retried);

    // The agent rolled the first call back, which sends no result.
    let mut todos = list(&[("Rake", "pending")]);
    for _ in 0..2 {
        step(&mut todos);
        started(&mut todos, title.clone());
    }
    updated(&mut todos, "0");
    assert_eq!(todos.lines(true, 9), retried);

    // A stop kept its result away.
    let mut todos = list(&[("Rake", "pending")]);
    started(&mut todos, status.clone());
    todos.turn_started();
    started(&mut todos, title.clone());
    updated(&mut todos, "0");
    assert_eq!(todos.lines(true, 9), retried);

    // 2 calls ran at once. One result does not say which of them it is for.
    for (succeeds, shown) in [(false, neither), (true, both)] {
        let mut todos = list(&[("Rake", "pending")]);
        step(&mut todos);
        started(&mut todos, status.clone());
        started(&mut todos, title.clone());
        updated(&mut todos, "0");
        assert_eq!(todos.lines(true, 9), neither);
        // Other events change nothing.
        todos.on_event(&json!({"ui_event": "status", "message": "Working"}));
        if succeeds {
            updated(&mut todos, "0");
        } else {
            finished(&mut todos, Value::Null);
        }
        assert_eq!(todos.lines(true, 9), shown);
    }
}

#[test]
fn a_finished_list_goes_with_the_next_turn_and_an_open_one_stays() {
    let mut open = list(&[("Rake", "completed"), ("Rest", "pending")]);
    let mut closed = list(&[("Rake", "completed"), ("Rest", "cancelled")]);
    for todos in [&mut open, &mut closed] {
        todos.turn_started();
    }
    assert_eq!(open.lines(false, 9), [" ▸ To-do (1/2) · 1 still pending"]);
    assert!(closed.lines(false, 9).is_empty());
}

#[test]
fn a_long_list_or_a_short_panel_shows_the_first_open_item() {
    let titles: Vec<_> = (0..10).map(|n| format!("Step {n}")).collect();
    let items = |done: usize| -> Vec<_> {
        let titles = titles.iter().enumerate();
        titles
            .map(|(n, title)| (title.as_str(), if n < done { "completed" } else { "" }))
            .collect()
    };
    let shown = |done, rows| list(&items(done)).lines(true, rows);

    let lines = shown(3, 20);
    assert_eq!(lines.len(), 7);
    assert_eq!(lines[1], "   [x] Step 2");
    assert_eq!(lines[6], "   [ ] Step 7");
    assert_eq!(shown(10, 20)[1], "   [x] Step 4");

    assert_eq!(
        shown(3, 3),
        [" ▾ To-do (3/10)", "   [x] Step 2", "   [ ] Step 3"]
    );
    assert_eq!(shown(3, 2), [" ▾ To-do (3/10)", "   [ ] Step 3"]);
    assert_eq!(shown(3, 1), [" ▾ To-do (3/10)"]);
    assert!(shown(3, 0).is_empty());
    assert!(list(&items(3)).lines(false, 0).is_empty());
}

fn screen(app: &App, state: &mut TuiState, width: u16, height: u16) -> Vec<String> {
    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    let theme = Theme::default_theme();
    terminal
        .draw(|frame| {
            crate::tui::render(frame, app, state, &theme);
            approval_prompt::render(frame, state, &theme);
        })
        .unwrap();
    let rows = terminal.backend().buffer().content();
    rows.chunks(usize::from(width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .map(|row| row.trim_end().to_string())
        .collect()
}

fn todo_event(kind: &str, todo: Value) -> Event {
    Event::StreamChunk(StreamChunk {
        delta: Some(hermes_core::StreamDelta {
            content: None,
            tool_calls: None,
            extra: Some(json!({"ui_event": kind, "tool": "todo", "todo": todo})),
        }),
        finish_reason: None,
        usage: None,
    })
}

#[test]
fn the_panel_gives_way_before_the_reply_the_message_box_and_an_approval() {
    if !crate::isolated_test_profile::enter(
        "tui::todo_panel::tests::the_panel_gives_way_before_the_reply_the_message_box_and_an_approval",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    let mut state = TuiState::default();
    screen(&app, &mut state, 60, 18);
    state.begin_processing_cycle("test");
    let long = "Rest ".repeat(100);
    for (kind, todo) in [
        (
            "tool_complete",
            json!({"status": "ok", "id": "a", "title": "Rake"}),
        ),
        (
            "tool_complete",
            json!({"status": "ok", "id": "b", "title": long}),
        ),
        (
            "tool_start",
            json!({"action": "update", "id": "a", "status": "completed"}),
        ),
        (
            "tool_complete",
            json!({"status": "ok", "id": "a", "action": "updated"}),
        ),
    ] {
        process_stream_lane_event(&mut app, &mut state, todo_event(kind, todo));
    }
    assert!(state
        .recent_activity
        .iter()
        .any(|line| line.contains("▶ todo")));
    assert!(state.active_tools.is_empty());
    state.stream_buffer = "Newest words".to_string();
    state.input = "Unsent words".to_string();

    // The header takes 1 row, the conversation 10, the message box 3 and the status bar 1.
    let shown = screen(&app, &mut state, 60, 18);
    assert_eq!(shown[11..13], [" ▾ To-do (1/2)", "   [x] Rake"]);
    assert!(shown[13].starts_with("   [ ] Rest Rest"), "{}", shown[13]);
    assert!(shown[13].ends_with('…'), "{}", shown[13]);
    assert!(shown[10].starts_with('└'), "{}", shown[10]);
    let shown = screen(&app, &mut state, 60, 16);
    assert_eq!(shown[11], " ▾ To-do (1/2)");
    assert!(!shown.concat().contains("[ ] Rest"));
    for height in [18, 16, 15, 12] {
        let shown = screen(&app, &mut state, 60, height).concat();
        assert_eq!(shown.contains("To-do"), height > 15, "{height}");
        assert!(shown.contains("Newest words"), "{height}: {shown}");
        assert!(shown.contains("Unsent words"), "{height}: {shown}");
    }

    let (request, _answered) = crate::app::ApprovalRequest::new(
        json!({"command": "chmod 777 fixture"}),
        "/srv".to_string(),
    );
    state.approvals.push(request);
    let shown = screen(&app, &mut state, 60, 16).concat();
    assert!(shown.contains("Allow this command?"), "{shown}");
    assert!(shown.contains("chmod 777 fixture"), "{shown}");
}

#[test]
fn an_earlier_sessions_list_goes_before_the_first_draw() {
    if !crate::isolated_test_profile::enter(
        "tui::todo_panel::tests::an_earlier_sessions_list_goes_before_the_first_draw",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    let mut state = TuiState::default();
    screen(&app, &mut state, 60, 24);
    let session = std::mem::take(&mut state.todos).session;
    state.todos = list(&[("Rake", "completed"), ("Rest", "pending")]);
    state.todos.session = session;
    let count = " ▸ To-do (1/2) · 1 still pending";
    assert!(screen(&app, &mut state, 60, 24).contains(&count.to_string()));

    // A new ID during a turn keeps the list.
    state.processing = true;
    app.session_id = "continued".to_string();
    screen(&app, &mut state, 60, 24);
    state.processing = false;
    assert!(screen(&app, &mut state, 60, 24).contains(&count.to_string()));

    app.session_id = "another".to_string();
    let shown = screen(&app, &mut state, 60, 24);
    assert!(!shown.concat().contains("To-do"));
    // The list left no gap above the message box.
    assert!(shown[19].starts_with('└'), "{}", shown[19]);
}

#[test]
fn a_command_that_empties_the_conversation_drops_the_list() {
    if !crate::isolated_test_profile::enter(
        "tui::todo_panel::tests::a_command_that_empties_the_conversation_drops_the_list",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    // Without a screen, `/reset` is refused.
    let (events, _lane) = mpsc::unbounded_channel::<Event>();
    app.set_stream_handle(Some(events.into()));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let count = " ▸ To-do (1/2) · 1 still pending".to_string();
    let open = |app: &App| {
        let mut state = TuiState {
            todos: list(&[("Rake", "completed"), ("Rest", "pending")]),
            ..TuiState::default()
        };
        state.todos.enter(&app.session_id, true);
        state
    };
    let settle = |app: &mut App, state: &mut TuiState, earlier: &queued_messages::Conversation| {
        finish_slash_command(app, state, Ok(()), earlier, true, Instant::now());
    };
    for command in ["/reset", "/undo"] {
        app.messages = vec![Message::user("one"), Message::user("two")];
        let earlier = queued_messages::Conversation::of(&app);
        let mut state = open(&app);
        // As after `/compress`, which keeps only the last prompt.
        app.messages = vec![Message::system("summary"), Message::user("two")];
        settle(&mut app, &mut state, &earlier);
        assert!(screen(&app, &mut state, 60, 24).contains(&count));

        runtime.block_on(app.handle_input(command)).unwrap();
        assert_eq!(app.session_id, earlier.session_id);
        settle(&mut app, &mut state, &earlier);
        let shown = screen(&app, &mut state, 60, 24).concat();
        assert!(!shown.contains("To-do"), "{command}: {shown}");
    }

    // An edit of the first prompt starts the conversation again.
    app.session_id = "edited".to_string();
    app.messages = vec![Message::user("one"), Message::assistant("two")];
    hermes_agent::SessionPersistence::new(&app.state_root)
        .persist_session(
            &app.session_id,
            &app.messages,
            None,
            Some("cli"),
            None,
            None,
        )
        .unwrap();
    let mut state = open(&app);
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
    for _ in 0..2 {
        state.handle_key(press(KeyCode::Esc), &mut app);
    }
    state.handle_modal_key(press(KeyCode::Enter));
    runtime
        .block_on(process_modal_confirm(&mut state, &mut app))
        .unwrap();
    assert_eq!(state.todos.lines(false, 9), [count]);
    state.input = "another one".to_string();
    assert!(state.backtrack_settle_submit(&mut app));
    assert!(app.messages.is_empty(), "{}", state.status_message);
    assert!(state.todos.lines(false, 9).is_empty());
}
