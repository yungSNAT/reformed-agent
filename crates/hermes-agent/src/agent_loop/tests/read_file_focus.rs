use super::{
    finalizer_task_focus_requires_retry, Message, ToolCall, TurnSteers, CODEX_CONTINUE_USER_MESSAGE,
};
use crate::steer::AUTH_BLOCKER_USER_MESSAGE;
use hermes_core::FunctionCall;
use serde_json::json;

const PROMPT: &str = "Use read_file to read sample.txt and return the verification code.";
const ANSWER: &str = "The verification code read from sample.txt is VERIFIED 0123.";

fn turn() -> Vec<Message> {
    vec![
        Message::user(PROMPT),
        Message::assistant_with_tool_calls(
            None,
            vec![ToolCall {
                id: "read1".into(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: json!({"path": "sample.txt"}).to_string(),
                },
                extra_content: None,
            }],
        ),
        Message::tool_result_with_name(
            "read1",
            "read_file",
            json!({"result": "Verification code 0123"}).to_string(),
        ),
    ]
}

fn retry(messages: &[Message], reply: &str) -> bool {
    finalizer_task_focus_requires_retry(messages, reply, 0)
}

#[test]
fn a_completed_read_can_anchor_the_reply_by_its_requested_filename() {
    let messages = turn();
    assert!(!retry(&messages, ANSWER));
    assert!(!retry(&messages, "0123 (from 'sample.txt')."));
    assert!(retry(&messages, "The code is in other_sample.txt."));
    assert!(retry(&messages, "The code is in sample.txt.bak."));
    assert!(retry(&messages, "The code is in .sample.txt."));
    assert!(retry(&messages, "Here is a generic analysis."));
}

#[test]
fn quoted_paths_preserve_leading_dots_and_spaces() {
    for path in [".sample.txt", "sample copy.txt"] {
        let mut messages = turn();
        messages[0] = Message::user(format!("Use read_file on `{path}`."));
        let call = &mut messages[1].tool_calls.as_mut().unwrap()[0];
        call.function.arguments = json!({"path": path}).to_string();
        assert!(!retry(&messages, &format!("0123 (from '{path}').")));
        assert!(retry(&messages, "0123 (from 'sample.txt')."));
    }
}

#[test]
fn a_read_must_match_the_current_request() {
    let mut messages = turn();
    messages[0] = Message::user("Use read_file on another.txt.");
    assert!(retry(&messages, ANSWER));
    messages[0] = Message::user("Use read_file to cross-check sample.txt against my_flag.");
    assert!(retry(&messages, ANSWER));
    messages.push(Message::user(PROMPT));
    assert!(retry(&messages, ANSWER));
}

#[test]
fn incomplete_or_failed_calls_keep_the_existing_focus_check() {
    let mut messages = turn();
    assert!(retry(&messages[..2], ANSWER));
    for (id, name, body) in [
        ("read2", "read_file", r#"{"result":"0123"}"#),
        ("read1", "other", r#"{"result":"0123"}"#),
        ("read1", "read_file", r#"{"error":"Missing file"}"#),
        (
            "read1",
            "read_file",
            r#"{"error":"Truncated","result":"0123"}"#,
        ),
        ("read1", "read_file", "bad result"),
    ] {
        messages[2] = Message::tool_result_with_name(id, name, body);
        assert!(retry(&messages, ANSWER), "{id}, {name}, {body}");
    }
}

#[test]
fn unrelated_or_invalid_tool_arguments_do_not_count() {
    for (name, arguments) in [
        ("other", r#"{"path":"sample.txt"}"#),
        ("read_file", r#"{"path":"wrong.txt"}"#),
        ("read_file", "{}"),
        ("read_file", "invalid"),
    ] {
        let mut messages = turn();
        let call = &mut messages[1].tool_calls.as_mut().unwrap()[0];
        call.function.name = name.into();
        call.function.arguments = arguments.into();
        assert!(retry(&messages, ANSWER), "{name}, {arguments}");
    }
}

#[test]
fn asterisk_emphasis_around_the_filename_is_seen_through() {
    let messages = turn();
    assert!(!retry(&messages, "The code is in **sample.txt**."));
    assert!(!retry(&messages, "The code is in *sample.txt*."));
    // An underscore can begin or end a different file's name.
    for other in [
        "_sample.txt",
        "sample.txt_",
        "_sample.txt_",
        "my_sample.txt",
    ] {
        let answer = format!("The code is in {other}.");
        assert!(retry(&messages, &answer), "{other}");
    }
}

#[test]
fn a_read_result_without_call_id_or_content_does_not_count() {
    let mut messages = turn();
    messages[2].tool_call_id = None;
    assert!(retry(&messages, ANSWER));
    let mut messages = turn();
    messages[2].content = None;
    assert!(retry(&messages, ANSWER));
}

const REWRITE: &str =
    "Re-issue the final response now, anchored to the explicit user task and verified evidence.";

#[test]
fn a_rewrite_is_judged_by_the_request_that_opened_the_turn() {
    let mut messages = turn();
    let steers = TurnSteers::new(&messages);
    for request in [REWRITE, CODEX_CONTINUE_USER_MESSAGE] {
        messages.push(Message::user(request));
        let judged = steers.messages_to_judge(&messages);
        // The read came before the rewrite request and still counts.
        assert!(!retry(&judged, ANSWER), "{request}");
        assert!(retry(&judged, REWRITE), "{request}");
        assert!(retry(&judged, "Here is a generic analysis."), "{request}");
    }
}

#[test]
fn an_answer_about_a_sign_in_blocker_need_not_name_the_request() {
    let answer = "GOOGLE_WORKSPACE_USED: no\nNOT_AUTHENTICATED: No token at google_token.json";
    let mut messages = vec![Message::user("Summarise mail from billing@acme.com.")];
    let steers = TurnSteers::new(&messages);
    assert!(retry(&steers.messages_to_judge(&messages), answer));
    messages.push(Message::user(AUTH_BLOCKER_USER_MESSAGE));
    assert!(!retry(&steers.messages_to_judge(&messages), answer));
}

#[test]
fn a_read_from_before_the_turn_does_not_count_after_a_rewrite_request() {
    let mut messages = turn();
    messages.push(Message::user(PROMPT));
    let steers = TurnSteers::new(&messages);
    messages.push(Message::user(REWRITE));
    assert!(retry(&steers.messages_to_judge(&messages), ANSWER));
}

#[test]
fn a_first_answer_is_judged_as_the_whole_history_would_judge_it() {
    let earlier_turn = [turn(), vec![Message::user(PROMPT)]].concat();
    for (messages, answer_needs_retry) in [(turn(), false), (earlier_turn, true)] {
        let judged = TurnSteers::new(&messages).messages_to_judge(&messages);
        for (reply, expected) in [(ANSWER, answer_needs_retry), (REWRITE, true)] {
            assert_eq!(retry(&messages, reply), expected, "{reply}");
            assert_eq!(retry(&judged, reply), expected, "{reply}");
        }
    }
}

#[test]
fn the_whole_history_is_judged_once_the_opening_message_is_gone() {
    let steers = TurnSteers::new(&turn());
    let messages = [Message::system("Summary"), Message::user(REWRITE)];
    assert_eq!(steers.messages_to_judge(&messages), messages);
}

#[test]
fn an_answer_that_follows_a_steer_is_not_held_to_the_opening_request() {
    let answer = "Fixed src/second.rs.";
    let messages = [
        Message::user("Fix src/first.rs."),
        Message::user(CODEX_CONTINUE_USER_MESSAGE),
    ];
    let mut steers = TurnSteers::new(&messages[..1]);
    assert!(retry(&steers.messages_to_judge(&messages), answer));
    steers.delivered("Fix src/second.rs instead.".into());
    // A later checkpoint does not make the turn unsteered.
    steers.checkpoint();
    assert!(!retry(&steers.messages_to_judge(&messages), answer));
}
