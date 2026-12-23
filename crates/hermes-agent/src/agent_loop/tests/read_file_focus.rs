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
fn a_word_in_a_longer_path_does_not_count_as_a_second_file() {
    use super::{completed_requested_edit, CompletedFile};
    let user = [Message::user("Fix `first page.rs` and page.rs.")];
    let partial = [CompletedFile::Patch("first page.rs".into())];
    assert!(!completed_requested_edit(&user, &partial));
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
    use super::{completed_requested_edit, CompletedFile};
    for (verb, kind) in [
        ("Read", CompletedFile::Read as fn(String) -> CompletedFile),
        ("Fix", CompletedFile::Patch),
    ] {
        let user = [Message::user(format!("{verb} src/a.rs and src/b.rs."))];
        let files = [kind("src/a.rs".into()), kind("src/b.rs".into())];
        let retry =
            |files: &[CompletedFile]| finalizer_task_focus_requires_retry(&user, files, "Done.", 0);
        assert!(retry(&files[..1]));
        assert!(!retry(&files));
        assert!(!completed_requested_edit(&user, &files[..1]));
        assert_eq!(completed_requested_edit(&user, &files), verb == "Fix");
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
fn direct_steering_updates_the_task_and_rollback_restores_it() {
    use super::{completed_requested_edit, finalizer_task, CompletedFile};
    let mut turn = crate::steer::TurnSteers::new(&[Message::user("Fix first.rs.")]);
    let history = [Message::user("Retry the final answer.")];
    let complete = |turn: &crate::steer::TurnSteers, path: &str| {
        completed_requested_edit(
            &finalizer_task(turn, &history),
            &[CompletedFile::Patch(path.into())],
        )
    };
    turn.delivered("Fix second.rs instead.".into());
    assert!(!complete(&turn, "first.rs"));
    assert!(complete(&turn, "second.rs"));
    turn.checkpoint();
    turn.delivered("Also fix third.rs.".into());
    assert!(!complete(&turn, "second.rs"));
    assert!(!complete(&turn, "third.rs"));
    let interrupt = crate::interrupt::InterruptController::new();
    turn.rolled_back(&interrupt);
    assert!(complete(&turn, "second.rs"));
    assert_eq!(
        interrupt.take_steer().as_deref(),
        Some("Also fix third.rs.")
    );
    let mut checked =
        crate::steer::TurnSteers::new(&[Message::user("Fix first.rs and run tests.")]);
    checked.delivered("Fix second.rs instead.".into());
    assert!(!complete(&checked, "second.rs"));
    turn.delivered("Keep the reply short.".into());
    assert!(complete(&turn, "second.rs"));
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
fn typed_read_and_append_replies_count_only_for_their_own_actions() {
    let mut messages = turn();
    messages[0] = Message::user("Read src/a.rs");
    let function = &mut messages[1].tool_calls.as_mut().unwrap()[0].function;
    function.arguments = json!({"path": "src/a.rs"}).to_string();
    for (reply, expected) in [
        (
            json!({"addressing": "hashline", "content": "1:abc|sample"}),
            false,
        ),
        (json!({"addressing": "hashline", "content": false}), true),
        (json!({"content": "irrelevant"}), true),
    ] {
        messages[2] = Message::tool_result_with_name("read1", "read_file", reply.to_string());
        assert_eq!(retry(&messages, "Sample."), expected, "{reply}");
    }
    let function = &mut messages[1].tool_calls.as_mut().unwrap()[0].function;
    function.name = "patch".into();
    function.arguments =
        json!({"path":"src/a.rs","old_string":"","new_string":"append"}).to_string();
    messages[2] = Message::tool_result_with_name(
        "read1",
        "patch",
        r#"{"status":"ok","message":"Content appended"}"#,
    );
    assert!(retry(&messages, "Done."));
    messages[0] = Message::user("Append the line to src/a.rs");
    assert!(!retry(&messages, "Done."));
}

#[test]
fn read_and_edit_requests_keep_each_files_role() {
    use super::CompletedFile::{Patch, Read};
    let retry = |prompt: &str, files: &[super::CompletedFile]| {
        finalizer_task_focus_requires_retry(&[Message::user(prompt)], files, "Done.", 0)
    };
    let mixed = "Read src/a.rs and update src/b.rs";
    assert!(!retry(
        mixed,
        &[Read("src/a.rs".into()), Patch("src/b.rs".into())]
    ));
    assert!(retry(
        mixed,
        &[Patch("src/a.rs".into()), Read("src/b.rs".into())]
    ));
    assert!(retry("Read src/a.rs", &[Patch("src/a.rs".into())]));
    assert!(retry("Update src/a.rs", &[Read("src/a.rs".into())]));
    for prompt in [
        "Fix the bug where read fails in src/a.rs",
        "Fix the bug in src/a.rs, e.g. on empty input",
        "Fix the bug, e.g. read failure, in src/a.rs",
    ] {
        assert!(retry(prompt, &[Read("src/a.rs".into())]), "{prompt}");
        assert!(!retry(prompt, &[Patch("src/a.rs".into())]), "{prompt}");
    }
    assert!(!retry(
        "Fix src/a.rs after reading docs/readme.md",
        &[Patch("src/a.rs".into()), Read("docs/readme.md".into())]
    ));
    assert!(!retry(
        "Fix src/a.rs (read docs/b.md)",
        &[Patch("src/a.rs".into()), Read("docs/b.md".into())]
    ));
    assert!(retry(
        "Read src/a.rs then fix src/a.rs",
        &[Read("src/a.rs".into())]
    ));
}

#[test]
fn trusted_read_results_and_prose_tokens_match_real_requests() {
    use super::{
        claims_verification, completed_files_with_status, completed_requested_edit, CompletedFile,
    };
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
    let mut ws_call = turn();
    ws_call[1].tool_calls.as_mut().unwrap()[0]
        .function
        .arguments = json!({"path": "/ws/src/a.rs"}).to_string();
    ws_call[2] = Message::tool_result_with_name("read1", "read_file", r#"{"ok":true}"#);
    let ws_files = completed_files_with_status(
        ws_call[1].tool_calls.as_deref().unwrap(),
        &ws_call[2],
        true,
        Some(std::path::Path::new("/ws")),
    )
    .unwrap();
    assert!(ws_files
        .iter()
        .any(|f| matches!(f, CompletedFile::Read(p) if p == "src/a.rs")));
    for reply in [
        "Fixed src/lib.rs; all specs pass.",
        "Fixed src/lib.rs. CI is green.",
        "Fixed src/lib.rs (verified).",
        "Fixed src/lib.rs **tested**.",
        "No issues found, all tests passed.",
        "No errors, cargo test passed.",
        "Verified the fix, no regressions.",
        "All tests passed, skipped 2 ignored tests.",
        "Tests passed without errors.",
        "Not tested in prod! Build succeeded!",
        "Previously it never passed, now CI is green.",
        "Fixed src/a.rs, status:passed",
        "Not verified, but passes.",
        "Never built, yet compiled.",
        "Not verified, now passes.",
    ] {
        assert!(claims_verification(reply), "{reply}");
    }
    for reply in [
        "Fixed src/lib.rs. No tests run.",
        "Fixed src/lib.rs; not verified.",
        "Fixed src/lib.rs. Did not run checks.",
        "Tests don't pass.",
        "Tests didn\u{2019}t pass.",
        "Nothing was tested.",
        "The patch isn't verified.",
        "Fixed the green button in src/ui.rs.",
        "Passed the flag through in src/a.rs.",
        "Fixed the test file src/lib.rs.",
        "Not clippy clean.",
        "Did not run tests: 0 failures.",
        "No tests run, 0 failures.",
        "Not verified, tested, or checked.",
        "Never built, tested, or verified.",
        "CI is not green, passing, or verified.",
        "0 tests passed.",
        "Tests weren't passing.",
        "Tests can't pass.",
        "Cannot confirm tests passed.",
        "Build wouldn't pass.",
        "Not clippy clean, or verified.",
    ] {
        assert!(!claims_verification(reply), "{reply}");
    }
    // Check updated requested_edit and has_unfinished_path edge cases.
    assert_eq!(
        super::requested_edit("Fix src/a.rs (e.g. read "),
        Some(super::RequestedAction::Read)
    );
    assert_eq!(
        super::requested_edit("Fix src/a.rs, then e.g. open "),
        Some(super::RequestedAction::Read)
    );
    assert_eq!(
        super::requested_edit("Fix the bug (read src/a.rs) in "),
        Some(super::RequestedAction::Edit)
    );
    assert_eq!(
        super::requested_edit("Fix the bug, where read fails, in "),
        Some(super::RequestedAction::Edit)
    );
    assert_eq!(
        super::requested_edit("Fix the bug, where read, fails, in "),
        Some(super::RequestedAction::Edit)
    );
    assert_eq!(
        super::requested_edit("Fix src/a.rs, e.g. read, in "),
        Some(super::RequestedAction::Edit)
    );
    assert_eq!(
        super::requested_edit("Fix, read, "),
        Some(super::RequestedAction::Read)
    );
    assert_eq!(
        super::requested_edit("Read, fix, "),
        Some(super::RequestedAction::Edit)
    );
    assert!(super::has_unfinished_path(
        "in https://example.com scripts/deploy"
    ));
    assert!(super::has_unfinished_path("in src/Makefile"));
    assert!(!super::has_unfinished_path("Fix it for 1.2.3 instead."));
    assert!(!super::has_unfinished_path(
        "See [guide](https://example.com/guide)."
    ));
    assert!(!completed_requested_edit(
        &[Message::user("Fix src/a.rs in src/Makefile.")],
        &[CompletedFile::Patch("src/a.rs".into())]
    ));
    let patch = [CompletedFile::Patch("src/a.rs".into())];
    for tail in [
        "for Node.js",
        "at example.com",
        "using docs.rs",
        "for v1.2",
        "in CI/CD",
        "with yes/no or read/write flags",
        "see https://example.com/guide",
    ] {
        let task = [Message::user(format!("Fix src/a.rs {tail}."))];
        assert!(completed_requested_edit(&task, &patch), "{tail}");
    }
}

#[test]
fn reading_a_path_only_satisfies_the_read_part_of_a_request() {
    use super::{completed_requested_edit, CompletedFile};
    let files = [
        CompletedFile::Read("src/a.rs".into()),
        CompletedFile::Patch("src/a.rs".into()),
    ];
    for prompt in [
        "Read src/a.rs and fix it",
        "Inspect src/a.rs and update it.",
    ] {
        let task = [Message::user(prompt)];
        let retry = |evidence| finalizer_task_focus_requires_retry(&task, evidence, "Done.", 0);
        assert!(retry(&files[..1]), "{prompt}");
        assert!(retry(&files[1..]), "{prompt}");
        assert!(!retry(&files), "{prompt}");
        assert!(!completed_requested_edit(&task, &files[..1]));
        assert!(completed_requested_edit(&task, &files));
    }
}

#[test]
fn a_directory_can_locate_a_file_without_being_another_requested_edit() {
    use super::{completed_requested_edit, CompletedFile};
    let files = [CompletedFile::Patch("src/lib.rs".into())];
    for tail in ["in `crates/hermes-agent`", "under modules/core/"] {
        let task = [Message::user(format!("Fix `src/lib.rs` {tail}."))];
        assert!(completed_requested_edit(&task, &files), "{tail}");
        assert!(!finalizer_task_focus_requires_retry(
            &task, &files, "Done.", 0
        ));
    }
    for tail in [
        "and scripts/deploy",
        "and modules/core.rs",
        "in src/other.rs",
    ] {
        let task = [Message::user(format!("Fix src/lib.rs {tail}."))];
        assert!(!completed_requested_edit(&task, &files), "{tail}");
    }
}

#[test]
fn an_edit_cannot_satisfy_another_file_or_a_test_run() {
    use super::{completed_requested_edit, CompletedFile::Patch};
    let edit = [Patch("src/a.rs".into())];
    for tail in [
        "and run tests",
        "then verify it",
        "and README",
        "and Makefile",
        "and .gitignore",
    ] {
        let user = [Message::user(format!("Fix src/a.rs {tail}."))];
        assert!(!completed_requested_edit(&user, &edit), "{tail}");
    }
    let files = [Patch("README".into()), Patch("Makefile".into())];
    let task = [Message::user("Edit README and Makefile.")];
    assert!(completed_requested_edit(&task, &files));
    assert!(!completed_requested_edit(&task, &files[..1]));
}

#[test]
fn a_completed_edit_must_also_cover_named_objective_files() {
    use super::{completed_requested_edit, CompletedFile::Patch, SESSION_OBJECTIVE_PREFIX};

    let task = [
        Message::system(format!("{SESSION_OBJECTIVE_PREFIX}Fix src/a.rs.")),
        Message::user("Fix src/b.rs."),
    ];
    let files = [Patch("src/b.rs".into()), Patch("src/a.rs".into())];
    assert!(!completed_requested_edit(&task, &files[..1]));
    assert!(finalizer_task_focus_requires_retry(
        &task,
        &files[..1],
        "Done.",
        0
    ));
    assert!(completed_requested_edit(&task, &files));
    assert!(!finalizer_task_focus_requires_retry(
        &task, &files, "Done.", 0
    ));
}

#[test]
fn absolute_tool_paths_and_dot_relative_requests_share_the_same_file() {
    if super::tests::run_isolated_agent_test(
        "agent_loop::read_file_focus::absolute_tool_paths_and_dot_relative_requests_share_the_same_file",
    ) {
        return;
    }
    let base = std::env::current_dir().unwrap();
    for (tool, verb, body) in [
        ("read_file", "Read", json!({"result":"ok"})),
        ("patch", "Fix", json!({"status":"ok", "replacements":1})),
    ] {
        let mut task = turn();
        let call = &mut task[1].tool_calls.as_mut().unwrap()[0];
        call.function.name = tool.into();
        call.function.arguments = json!({"path":base.join("src/score.rs")}).to_string();
        task[2] = Message::tool_result_with_name("read1", tool, body.to_string());
        for (path, expected) in [
            ("src/score.rs", false),
            ("./src/score.rs", false),
            ("../src/score.rs", true),
            ("other/score.rs", true),
            ("score.rs", true),
        ] {
            task[0] = Message::user(format!("{verb} `{path}`."));
            assert_eq!(retry(&task, "Done."), expected, "{verb} {path}");
        }
    }
}

#[test]
fn opening_request_keeps_its_objective_across_a_rewrite() {
    use super::{
        completed_requested_edit, finalizer_task, CompletedFile, SESSION_OBJECTIVE_PREFIX,
    };
    let context = [
        Message::system(format!(
            "{SESSION_OBJECTIVE_PREFIX}Fix the repository and run tests."
        )),
        Message::user("Reissue the answer."),
    ];
    let read = crate::steer::TurnSteers::new(&[Message::user("Read src/a.rs")]);
    let task = finalizer_task(&read, &context);
    let files = [CompletedFile::Read("src/a.rs".into())];
    assert!(finalizer_task_focus_requires_retry(
        &task, &files, "Done.", 0
    ));
    let edit = crate::steer::TurnSteers::new(&[Message::user("Fix src/a.rs")]);
    let patch = [CompletedFile::Patch("src/a.rs".into())];
    assert!(!completed_requested_edit(
        &finalizer_task(&edit, &context),
        &patch
    ));
    assert!(completed_requested_edit(
        &finalizer_task(&edit, &context[1..]),
        &patch
    ));
}
