use super::{finalizer_task_focus_requires_retry, Message};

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
fn a_word_in_a_longer_path_does_not_count_as_a_second_file() {
    use super::{completed_requested_edit, CompletedFile};
    let user = [Message::user("Fix `first page.rs` and page.rs.")];
    let partial = [CompletedFile::Patch("first page.rs".into())];
    assert!(!completed_requested_edit(&user, &partial));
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
fn an_edit_after_a_read_needs_a_recorded_edit_of_the_same_file() {
    use super::{completed_requested_edit, CompletedFile};
    let files = [
        CompletedFile::Read("src/lib.rs".into()),
        CompletedFile::Read("src/b.rs".into()),
        CompletedFile::Patch("src/lib.rs".into()),
    ];
    for prompt in [
        "Read src/lib.rs and fix the off-by-one error.",
        "Read `src/lib.rs`. Then update the loop bound.",
        "Read src/lib.rs, fix the loop bound, then read src/b.rs.",
    ] {
        let task = [Message::user(prompt)];
        let retry = |evidence| {
            finalizer_task_focus_requires_retry(&task, evidence, "Updated the loop bound.", 0)
        };
        assert!(retry(&files[..2]), "{prompt}");
        assert!(!completed_requested_edit(&task, &files[..2]), "{prompt}");
        assert!(!retry(&files), "{prompt}");
        assert!(completed_requested_edit(&task, &files), "{prompt}");
    }
}

#[test]
fn an_edit_of_the_next_file_is_not_an_edit_of_the_file_read_first() {
    use super::{completed_requested_edit, CompletedFile};
    for (tail, edited) in [
        ("and update src/b.rs", "src/b.rs"),
        ("and update the heading in src/b.rs", "src/b.rs"),
        ("and update CHANGELOG", "CHANGELOG"),
    ] {
        let task = [Message::user(format!("Read src/a.rs {tail}."))];
        let files = [
            CompletedFile::Read("src/a.rs".into()),
            CompletedFile::Patch(edited.into()),
        ];
        assert!(completed_requested_edit(&task, &files), "{tail}");
    }
    for tail in [
        "and write a summary",
        "and change nothing",
        "and update me on the design",
    ] {
        let task = [Message::user(format!("Read src/a.rs {tail}."))];
        let read = [CompletedFile::Read("src/a.rs".into())];
        assert!(
            !finalizer_task_focus_requires_retry(&task, &read, "Done.", 0),
            "{tail}"
        );
    }
}

#[test]
fn a_line_position_after_a_path_names_the_same_file() {
    use super::{completed_requested_edit, CompletedFile};
    let files = [
        CompletedFile::Read("src/lib.rs".into()),
        CompletedFile::Patch("src/lib.rs".into()),
    ];
    for position in [":42", ":42:7", ":42-50"] {
        let fix = [Message::user(format!(
            "Fix the panic at src/lib.rs{position}."
        ))];
        assert!(completed_requested_edit(&fix, &files[1..]), "{position}");
        assert!(!completed_requested_edit(&fix, &files[..1]), "{position}");
        let read = [Message::user(format!(
            "Read src/lib.rs{position} and fix the panic."
        ))];
        let retry = |evidence| finalizer_task_focus_requires_retry(&read, evidence, "Done.", 0);
        assert!(retry(&files[..1]), "{position}");
        assert!(!retry(&files), "{position}");
    }
    for other in ["src/lib.rs:42x", "src/lib.rs-42", "src/lib.rs:4 and b.rs:2"] {
        let task = [Message::user(format!("Fix the panic at {other}."))];
        assert!(!completed_requested_edit(&task, &files), "{other}");
    }
}

#[test]
fn an_absolute_path_in_the_request_matches_a_relative_tool_path() {
    use super::{completed_requested_edit, file_aliases, CompletedFile};
    let (base, named, other): (_, &[&str], _) = if cfg!(windows) {
        (
            r"C:\ws",
            &[r"C:\ws\src\a.rs", "C:/ws/src/a.rs"],
            "C:/other/src/a.rs",
        )
    } else {
        ("/ws", &["/ws/src/a.rs"], "/other/src/a.rs")
    };
    for tool in ["src/a.rs", "./src/a.rs"] {
        let files = file_aliases(tool, Some(std::path::Path::new(base)), CompletedFile::Patch);
        let complete =
            |path: &str| completed_requested_edit(&[Message::user(format!("Fix {path}."))], &files);
        for &path in named {
            assert!(complete(path), "{tool}, {path}");
        }
        assert!(!complete(other), "{tool}");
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

#[test]
fn a_redirect_counts_with_any_closing_punctuation() {
    use super::{completed_requested_edit, finalizer_task, CompletedFile};
    for line in [
        "Fix second.rs instead;",
        "(Fix second.rs instead)",
        "Could you fix second.rs instead?",
    ] {
        let mut turn = crate::steer::TurnSteers::new(&[Message::user("Fix first.rs.")]);
        turn.delivered(line.into());
        let files = [CompletedFile::Patch("second.rs".into())];
        assert!(
            completed_requested_edit(&finalizer_task(&turn, &[]), &files),
            "{line}"
        );
    }
}

#[test]
fn a_workspace_prefix_ignores_case_only_on_windows() {
    use super::{file_aliases, CompletedFile};
    let (file, base) = if cfg!(windows) {
        (r"c:\WS\src\a.rs", r"C:\ws")
    } else {
        ("/WS/src/a.rs", "/ws")
    };
    let files = file_aliases(file, Some(std::path::Path::new(base)), CompletedFile::Read);
    let relative = files
        .iter()
        .any(|f| matches!(f, CompletedFile::Read(p) if p == "src/a.rs"));
    assert_eq!(relative, cfg!(windows));
}

#[test]
#[cfg(windows)]
fn a_request_with_backslashes_matches_the_path_the_tool_used() {
    use super::{completed_requested_edit, file_aliases, CompletedFile};
    let task = [Message::user(r"Fix src\a.rs.")];
    let base = std::path::Path::new(r"C:\ws");
    for file in ["src/a.rs", "C:/ws/src/a.rs"] {
        let files = file_aliases(file, Some(base), CompletedFile::Patch);
        assert!(completed_requested_edit(&task, &files), "{file}");
    }
}

#[test]
fn the_nearest_action_word_sets_the_role_of_a_path() {
    use super::requested_edit;
    use super::RequestedAction::{Edit, Read};
    for (prefix, expected) in [
        ("Fix src/a.rs (e.g. read ", Read),
        ("Fix src/a.rs, then e.g. open ", Read),
        ("Fix the bug (read src/a.rs) in ", Edit),
        ("Fix the bug, where read fails, in ", Edit),
        ("Fix the bug, where read, fails, in ", Edit),
        ("Fix src/a.rs, e.g. read, in ", Edit),
        ("Fix, read, ", Read),
        ("Read, fix, ", Edit),
    ] {
        assert_eq!(requested_edit(prefix), Some(expected), "{prefix}");
    }
}

#[test]
fn versions_and_web_addresses_are_not_unfinished_paths() {
    use super::{completed_requested_edit, CompletedFile};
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
