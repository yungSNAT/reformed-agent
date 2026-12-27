// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use hermes_core::{FunctionCall, Message, ToolCall};

use super::*;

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
    let call = ToolCall {
        id: "call-1".to_string(),
        function: FunctionCall {
            name: "read_file".to_string(),
            arguments: r#"{"path":"notes.txt"}"#.to_string(),
        },
        extra_content: None,
    };
    // As when the user stops a turn after its tool ran.
    let messages = vec![
        Message::user("Hello"),
        Message::assistant("The last reply"),
        Message::user("Read my notes"),
        Message::assistant_with_tool_calls(None, vec![call]),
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
