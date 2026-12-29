// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use hermes_core::{FunctionCall, Message, ToolCall};

use super::*;

fn call(id: &str) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        function: FunctionCall {
            name: "read_file".to_string(),
            arguments: r#"{"path":"notes.txt"}"#.to_string(),
        },
        extra_content: None,
    }
}

#[tokio::test]
async fn a_reloaded_tool_result_is_not_taken_for_a_reply() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::reload_contract::a_reloaded_tool_result_is_not_taken_for_a_reply",
    ) {
        return;
    }
    let mut app = build_test_app_with_stream(&hermes_config::hermes_home()).await;
    // `/load` and `/resume` look in the profile.
    app.state_root = hermes_config::hermes_home();
    // As when the user stops a turn after its tool ran.
    let messages = vec![
        Message::user("Hello"),
        Message::assistant("The last reply"),
        Message::user("Read my notes"),
        Message::assistant_with_tool_calls(None, vec![call("call-1")]),
        Message::tool_result("call-1", "What the notes say"),
    ];
    app.messages = messages.clone();
    handle_slash_command(&mut app, "/save", &["stopped"])
        .await
        .unwrap();

    for command in ["/load", "/resume"] {
        app.messages.clear();
        handle_slash_command(&mut app, command, &["stopped"])
            .await
            .unwrap();
        assert_eq!(app.messages, messages, "{command}");

        let mut copied = String::new();
        handle_copy_command_with(&mut app, |text| {
            copied = text.to_string();
            Ok(crate::terminal_clipboard::Copied::Clipboard)
        })
        .unwrap();
        assert_eq!(copied, "The last reply", "{command}");
    }
}

#[tokio::test]
async fn merged_branches_keep_the_tool_calls_of_both() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::reload_contract::merged_branches_keep_the_tool_calls_of_both",
    ) {
        return;
    }
    let mut app = build_test_app_with_stream(&hermes_config::hermes_home()).await;
    app.state_root = hermes_config::hermes_home();
    let shared = Message::user("Read my notes");
    let turn = |id: &str, reply: &str| {
        [
            Message::assistant_with_tool_calls(None, vec![call(id)]),
            Message::tool_result(id, "ok"),
            Message::assistant(reply),
        ]
    };
    for (name, id, reply) in [("one", "call-1", "First"), ("two", "call-2", "Second")] {
        app.messages = [vec![shared.clone()], turn(id, reply).to_vec()].concat();
        command_output(&mut app, "/save", &[name]).await;
    }

    app.ui_messages.clear();
    for insert_at in [7, 8] {
        app.push_ui_user("on-screen note");
        app.ui_messages.last_mut().unwrap().insert_at = insert_at;
    }

    // Not `command_output`, which clears the notes first.
    let merge = handle_slash_command(&mut app, "/branch", &["merge", "two", "one"]).await;
    assert_eq!(merge.unwrap(), CommandResult::Handled);
    let merged = latest_ui_assistant_text(&app);

    assert!(merged.contains("appended_unique_messages: 3"), "{merged}");
    assert!(merged.contains("merged_total_messages: 7"), "{merged}");
    let expected = [
        vec![shared],
        turn("call-1", "First").to_vec(),
        turn("call-2", "Second").to_vec(),
    ];
    assert_eq!(app.messages, expected.concat());
    // Only the note past the end of the merged conversation goes.
    let notes = app.ui_messages.iter();
    let kept = notes.filter(|note| note.message.content.as_deref() == Some("on-screen note"));
    assert_eq!(kept.map(|note| note.insert_at).collect::<Vec<_>>(), [7]);
}
