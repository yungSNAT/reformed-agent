use super::{finalizer_task_focus_requires_retry, Message, ToolCall};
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
    let start = messages
        .iter()
        .rposition(|m| m.role == hermes_core::MessageRole::User)
        .unwrap();
    let turn = &messages[start..];
    let reads = turn
        .windows(2)
        .filter_map(|pair| super::completed_file(pair[0].tool_calls.as_deref()?, &pair[1]))
        .collect::<Vec<_>>();
    finalizer_task_focus_requires_retry(&turn[..1], &reads, reply, 0)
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

#[test]
fn a_completed_edit_does_not_replace_requested_verification() {
    use super::{completed_requested_edit, CompletedFile};

    let prompt = [Message::user("Fix the heading in src/lib.rs.")];
    let patch = [CompletedFile::Patch("src/lib.rs".into())];
    assert!(completed_requested_edit(&prompt, &patch));
    assert!(!completed_requested_edit(&[], &patch));
    assert!(!completed_requested_edit(&prompt, &[]));
    assert!(!completed_requested_edit(
        &prompt,
        &[CompletedFile::Read("src/lib.rs".into())],
    ));
    assert!(!completed_requested_edit(
        &prompt,
        &[CompletedFile::Patch("lib.rs".into())],
    ));
    let evidence = [Message::user(
        "Fix the heading in src/lib.rs with evidence.",
    )];
    assert!(!completed_requested_edit(&evidence, &patch));
}

#[test]
fn completed_work_must_belong_to_the_requested_file() {
    let mut messages = turn();
    messages[0] = Message::user("Read /tmp/note.txt and add 2 to the number.");
    let args = json!({"path": "/tmp/note.txt"}).to_string();
    messages[1].tool_calls.as_mut().unwrap()[0]
        .function
        .arguments = args;
    assert!(!retry(&messages, "The answer is 4."));
    messages[0] = Message::user("Read /tmp/note.txt.bak and add 2 to the number.");
    assert!(retry(&messages, "The answer is 4."));
    messages[0] = Message::user("Fix the heading in /tmp/note.txt.");
    assert!(retry(&messages, "Fixed the heading."));
    messages[1].tool_calls.as_mut().unwrap()[0].function.name = "patch".to_owned();
    for (id, body, expected) in [
        ("read1", r#"{"status":"ok","replacements":1}"#, false),
        ("other", r#"{"status":"ok"}"#, true),
        ("read1", r#"{"status":"ok","error":"failed"}"#, true),
        ("read1", r#"{"result":"ok"}"#, true),
        ("read1", r#"{"status":"failed"}"#, true),
    ] {
        messages[2] = Message::tool_result_with_name(id, "patch", body);
        assert_eq!(
            retry(&messages, "Fixed the heading."),
            expected,
            "{id}, {body}"
        );
    }
    messages[0] = Message::user("Fix the heading in /tmp/other.txt.");
    messages[2] = Message::tool_result_with_name("read1", "patch", r#"{"status":"ok"}"#);
    assert!(retry(&messages, "Fixed the heading."));
}

#[test]
fn a_rewrite_keeps_only_reads_from_the_opening_request() {
    let mut messages = turn();
    let first = crate::steer::TurnSteers::new(&messages);
    let path =
        super::completed_file(messages[1].tool_calls.as_deref().unwrap(), &messages[2]).unwrap();
    messages.push(Message::user("Re-issue the final response now."));
    messages.push(Message::user(PROMPT));
    let second = crate::steer::TurnSteers::new(&messages);
    let retry = |turn: &crate::steer::TurnSteers, reads: &[super::CompletedFile]| {
        finalizer_task_focus_requires_retry(turn.turn_user.as_slice(), reads, ANSWER, 0)
    };
    messages.clear();
    assert!(!retry(&first, std::slice::from_ref(&path)));
    assert!(retry(&second, &[]));
    assert!(!retry(&second, &[path]));
    assert!(!retry(&crate::steer::TurnSteers::new(&[]), &[]));
}
