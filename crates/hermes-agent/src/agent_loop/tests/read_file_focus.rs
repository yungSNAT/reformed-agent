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
        .filter_map(|pair| super::completed_files(pair[0].tool_calls.as_deref()?, &pair[1]))
        .flatten()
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
fn completed_work_must_belong_to_the_requested_file() {
    let mut messages = turn();
    messages[0] = Message::user("Read /tmp/note.txt and add 2 to the number.");
    let args = json!({"path": "/tmp/note.txt"}).to_string();
    messages[1].tool_calls.as_mut().unwrap()[0]
        .function
        .arguments = args;
    assert!(retry(&messages, "The answer is 4."));
    assert!(!retry(
        &messages,
        "The number in /tmp/note.txt plus 2 is 4."
    ));
    messages[0] = Message::user("Read /tmp/note.txt.bak and add 2 to the number.");
    assert!(retry(&messages, "The number in /tmp/note.txt plus 2 is 4."));
    messages[0] = Message::user("Fix the heading in /tmp/note.txt.");
    assert!(retry(&messages, "Fixed the heading."));
    messages[1].tool_calls.as_mut().unwrap()[0].function.name = "patch".to_owned();
    for (id, body, expected) in [
        ("read1", r#"{"status":"ok","replacements":1}"#, false),
        ("read1", r#"{"status":"ok"}"#, true),
        ("read1", r#"{"status":"ok","replacements":0}"#, true),
        ("read1", r#"{"status":"ok","files_modified":false}"#, true),
        ("read1", r#"{"status":"ok","addressing":"hashline"}"#, false),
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
    let paths =
        super::completed_files(messages[1].tool_calls.as_deref().unwrap(), &messages[2]).unwrap();
    messages.push(Message::user("Re-issue the final response now."));
    messages.push(Message::user(PROMPT));
    let second = crate::steer::TurnSteers::new(&messages);
    let retry = |turn: &crate::steer::TurnSteers, reads: &[super::CompletedFile]| {
        finalizer_task_focus_requires_retry(turn.turn_user.as_slice(), reads, ANSWER, 0)
    };
    messages.clear();
    assert!(!retry(&first, &paths));
    assert!(retry(&second, &[]));
    assert!(!retry(&second, &paths));
    assert!(!retry(&crate::steer::TurnSteers::new(&[]), &[]));
}

#[test]
fn a_partial_result_cannot_stand_in_for_a_multifile_request() {
    use super::{completed_requested_edit, CompletedFile::Patch};
    let user = [Message::user("Fix src/a.rs and src/b.rs.")];
    let files = [Patch("src/a.rs".into()), Patch("src/b.rs".into())];
    for (done, expected) in [(&files[..1], false), (&files[..], true)] {
        let retry = finalizer_task_focus_requires_retry(&user, done, "Done.", 0);
        assert_eq!(!retry, expected);
        assert_eq!(completed_requested_edit(&user, done), expected);
    }
}

#[test]
fn patch_evidence_survives_a_warning_but_not_a_failed_or_malformed_reply() {
    let mut messages = turn();
    messages[0] = Message::user("Fix src/a.rs.");
    let call = &mut messages[1].tool_calls.as_mut().unwrap()[0];
    call.function.name = "patch".into();
    call.function.arguments = json!({"path":"src/a.rs"}).to_string();
    let ok = r#"{"status":"ok","replacements":1}"#;
    for (tail, expected) in [
        (
            "\n\nWarning: src/a.rs was modified since you last read it.",
            false,
        ),
        ("\n\nnot a warning", true),
        (" garbage", true),
    ] {
        messages[2] = Message::tool_result_with_name("read1", "patch", format!("{ok}{tail}"));
        assert_eq!(retry(&messages, "Done."), expected, "{tail}");
    }
    messages[2] = Message::tool_result_with_name("read1", "patch", ok);
    messages[2].role = hermes_core::MessageRole::Assistant;
    assert!(retry(&messages, "Done."));
}

#[test]
fn a_written_file_counts_as_an_edit_only_when_the_write_succeeded() {
    let mut messages = turn();
    messages[0] = Message::user("Fix src/a.rs.");
    for (path, reply, expected) in [
        ("src/a.rs", "Successfully wrote 2 bytes to src/a.rs", false),
        ("src/b.rs", "Successfully wrote 2 bytes to src/b.rs", true),
        ("src/a.rs", "Error: Write denied", true),
    ] {
        let function = &mut messages[1].tool_calls.as_mut().unwrap()[0].function;
        function.name = "write_file".into();
        function.arguments = json!({"path": path, "content": "ok"}).to_string();
        messages[2] = Message::tool_result_with_name("read1", "write_file", reply);
        assert_eq!(retry(&messages, "Done."), expected, "{path}, {reply}");
    }
}

#[test]
fn a_literal_arrow_in_a_filename_never_grants_credit_for_another_path() {
    let mut messages = turn();
    messages[0] = Message::user("Fix b.rs.");
    let call = &mut messages[1].tool_calls.as_mut().unwrap()[0];
    call.function.name = "patch".into();
    call.function.arguments =
        json!({"patch":"*** Begin Patch\n*** Update File: a -> b.rs\n*** End Patch"}).to_string();
    let result = json!({
        "status":"ok",
        "files_modified":["a -> b.rs"],
        "files_created":[],
        "files_deleted":[],
        "files_written":["a -> b.rs"],
    });
    messages[2] = Message::tool_result_with_name("read1", "patch", result.to_string());
    assert!(retry(&messages, "Done."));
    messages[0] = Message::user("Fix `a -> b.rs`.");
    assert!(!retry(&messages, "Done."));
}

#[test]
fn a_multifile_patch_tracks_every_reported_path_and_move() {
    let mut messages = turn();
    messages[0] = Message::user("Fix /src/a.rs, /src/b.rs, /src/c.rs and /src/d.rs.");
    let call = &mut messages[1].tool_calls.as_mut().unwrap()[0];
    call.function.name = "patch".into();
    call.function.arguments =
        json!({"patch": "*** Begin Patch\n*** Move to: /src/b.rs\n*** End Patch"}).to_string();
    let mut result = json!({
        "status":"ok",
        "files_modified":["/src/a.rs -> /src/b.rs"],
        "files_written":["/src/a.rs", "/src/b.rs", "/src/c.rs", "/src/d.rs"],
        "files_created":["/src/c.rs"],
        "files_deleted":["/src/d.rs"],
    });
    messages[2] = Message::tool_result_with_name("read1", "patch", result.to_string());
    assert!(!retry(&messages, "Applied."));
    result["files_deleted"] = json!([]);
    result["files_written"].as_array_mut().unwrap().pop();
    messages[2] = Message::tool_result_with_name("read1", "patch", result.to_string());
    assert!(retry(&messages, "Applied."));
}

#[test]
fn multifile_patch_uses_workspace_relative_paths_without_guessing_a_basename() {
    if super::tests::run_isolated_agent_test(
        "agent_loop::read_file_focus::multifile_patch_uses_workspace_relative_paths_without_guessing_a_basename",
    ) {
        return;
    }
    let base = std::env::current_dir().unwrap();
    let mut messages = turn();
    messages[0] = Message::user("Fix `score.rs` using 3.14.");
    let call = &mut messages[1].tool_calls.as_mut().unwrap()[0];
    call.function.name = "patch".into();
    call.function.arguments =
        json!({"patch": "*** Begin Patch\n*** Add File: score.rs\n+ok\n*** End Patch"}).to_string();
    for (files, expected) in [
        (json!([base.join("score.rs")]), false),
        (json!([base.join("other/score.rs")]), true),
        (json!([base.join("score.rs"), " "]), true),
        (json!([base.join("score.rs"), 5]), true),
    ] {
        let result =
            json!({"status":"ok","files_created":files,"files_deleted":[],"files_modified":[]});
        messages[2] = Message::tool_result_with_name("read1", "patch", result.to_string());
        assert_eq!(retry(&messages, "Done."), expected);
    }
    messages[1].tool_calls.as_mut().unwrap()[0]
        .function
        .arguments = json!({"path":"score.rs","patch":" "}).to_string();
    for key in ["files_modified", "files_created", "files_deleted"] {
        let mut body =
            json!({"status":"ok","files_created":[],"files_deleted":[],"files_modified":[]});
        body[key] = json!(["score.rs"]);
        messages[2] = Message::tool_result_with_name("read1", "patch", body.to_string());
        assert!(retry(&messages, "Done."), "{key}");
    }
}

#[test]
fn typed_read_and_append_replies_are_recorded() {
    let mut messages = turn();
    for (reply, expected) in [
        (
            json!({"addressing": "hashline", "content": "1:abc|sample"}),
            false,
        ),
        (json!({"addressing": "hashline", "content": false}), true),
        (json!({"content": "irrelevant"}), true),
    ] {
        messages[2] = Message::tool_result_with_name("read1", "read_file", reply.to_string());
        assert_eq!(retry(&messages, ANSWER), expected, "{reply}");
    }
    messages[0] = Message::user("Append the line to src/a.rs");
    let function = &mut messages[1].tool_calls.as_mut().unwrap()[0].function;
    function.name = "patch".into();
    function.arguments =
        json!({"path":"src/a.rs","old_string":"","new_string":"append"}).to_string();
    messages[2] = Message::tool_result_with_name(
        "read1",
        "patch",
        r#"{"status":"ok","message":"Content appended"}"#,
    );
    assert!(!retry(&messages, "Done."));
}

#[test]
fn a_short_answer_after_a_read_is_accepted_on_its_wording() {
    use super::CompletedFile::Read;
    let files = ["notes.txt", "src/a.rs", "src/b.rs", "sample.txt"].map(|p| Read(p.into()));
    let retry = |prompt: &str, answer: &str, retries| {
        finalizer_task_focus_requires_retry(&[Message::user(prompt)], &files, answer, retries)
    };
    for (prompt, answer) in [
        // The request holds no name that the wording check looks for.
        ("Read notes.txt and add up the numbers.", "It is 4."),
        ("Read src/a.rs and explain it.", "SRC/A.RS holds 1 loop."),
        ("Read src/a.rs:42.", "The loop ends at src/a.rs:42."),
        // 1 of several names is enough.
        ("Read src/a.rs and src/b.rs.", "src/a.rs calls the other."),
        (
            "Use read_file on notes.txt and sample.txt.",
            "notes.txt holds 4.",
        ),
        (
            "Use read_file to check sample.txt for config.timeout.",
            "sample.txt sets it to 4.",
        ),
        ("Use read_file on sample.txt:42.", "sample.txt ends there."),
        ("Read src/a.rs.", "I am blocked."),
        ("Read src/a.rs.", "That is unproven."),
        ("Read src/a.rs.", "I cannot verify that."),
        ("Read src/a.rs.", "The tool is not authenticated."),
        ("Read src/a.rs.", " "),
    ] {
        assert!(!retry(prompt, answer, 0), "{prompt} {answer}");
    }
    let limit = super::FINALIZER_TASK_FOCUS_MAX_RETRIES;
    assert!(retry("Read src/a.rs.", "It is 4.", limit - 1));
    assert!(!retry("Read src/a.rs.", "It is 4.", limit));
}

#[test]
fn a_file_that_was_only_read_must_be_named_in_the_answer() {
    use super::{
        completed_requested_edit,
        CompletedFile::{Patch, Read},
    };
    let task = [Message::user("Read notes.md and update src/b.rs.")];
    let retry = |files: &[super::CompletedFile], answer: &str| {
        finalizer_task_focus_requires_retry(&task, files, answer, 0)
    };
    let done = [Read("notes.md".into()), Patch("src/b.rs".into())];
    assert!(!retry(&done, "Copied the heading from notes.md."));
    assert!(retry(&done, "Copied the heading."));
    assert!(retry(&done[1..], "Copied the heading from notes.md."));
    // Naming a file does not show that it was edited.
    assert!(!completed_requested_edit(&task, &done));
    let swapped = [Patch("notes.md".into()), Read("src/b.rs".into())];
    assert!(retry(&swapped, "Copied the heading to notes.md."));
    assert!(!completed_requested_edit(&task, &swapped));
}

#[test]
fn absolute_tool_paths_and_dot_relative_requests_share_the_same_file() {
    if super::tests::run_isolated_agent_test(
        "agent_loop::read_file_focus::absolute_tool_paths_and_dot_relative_requests_share_the_same_file",
    ) {
        return;
    }
    let base = std::env::current_dir().unwrap();
    let mut task = turn();
    task[0] = Message::user("Use read_file on `score.txt`.");
    for (path, expected) in [("score.txt", false), ("other/score.txt", true)] {
        task[1].tool_calls.as_mut().unwrap()[0].function.arguments =
            json!({"path":base.join(path)}).to_string();
        assert_eq!(retry(&task, "score.txt holds 4."), expected, "{path}");
    }
    let call = &mut task[1].tool_calls.as_mut().unwrap()[0];
    call.function.name = "patch".into();
    call.function.arguments = json!({"path":base.join("src/score.rs")}).to_string();
    let body = json!({"status":"ok", "replacements":1}).to_string();
    task[2] = Message::tool_result_with_name("read1", "patch", body);
    for (path, expected) in [
        ("src/score.rs", false),
        ("./src/score.rs", false),
        ("../src/score.rs", true),
        ("other/score.rs", true),
        ("score.rs", true),
    ] {
        task[0] = Message::user(format!("Fix `{path}`."));
        assert_eq!(retry(&task, "Done."), expected, "{path}");
    }
}

#[test]
fn a_trusted_read_counts_whatever_the_file_contains() {
    use super::{completed_files_with_status, CompletedFile};
    let mut messages = turn();
    // Helper-level check: production `execute_tool_call_terminal` marks JSON objects
    // with non-null `error` as `is_error = true` before `record_completed_files` runs.
    for raw in [
        r#"{"name":"app"}"#,
        "[1, 2, 3]",
        "[package]\nname = \"demo\"",
        r#"{"error":"schema fixture"}"#,
    ] {
        messages[2] = Message::tool_result_with_name("read1", "read_file", raw);
        let files = completed_files_with_status(
            messages[1].tool_calls.as_deref().unwrap(),
            &messages[2],
            true,
            None,
        )
        .unwrap();
        assert!(
            matches!(&files[0], CompletedFile::Read(p) if p == "sample.txt"),
            "{raw}"
        );
    }
    let (file, base) = if cfg!(windows) {
        ("C:/ws/src/a.rs", "C:/ws")
    } else {
        ("/ws/src/a.rs", "/ws")
    };
    let mut ws_call = turn();
    ws_call[1].tool_calls.as_mut().unwrap()[0]
        .function
        .arguments = json!({"path": file}).to_string();
    ws_call[2] = Message::tool_result_with_name("read1", "read_file", r#"{"ok":true}"#);
    let ws_files = completed_files_with_status(
        ws_call[1].tool_calls.as_deref().unwrap(),
        &ws_call[2],
        true,
        Some(std::path::Path::new(base)),
    )
    .unwrap();
    assert!(ws_files
        .iter()
        .any(|f| matches!(f, CompletedFile::Read(p) if p == "src/a.rs")));
}
