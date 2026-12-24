use std::sync::Arc;

use hermes_core::ToolHandler;
use serde_json::{json, Value};

use super::read_budget::{
    configured_file_read_max_chars, count_local_file_lines, format_budget_output,
};
use super::{evaluate_read_window, ReadFileHandler, ReadTruncationKind, WriteFileHandler};

fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread tokio runtime")
        .block_on(future)
}

fn with_local_env<T>(run: impl FnOnce() -> T) -> T {
    crate::test_env::with_env(
        &[
            ("TERMINAL_ENV", None),
            ("TERMINAL_BACKEND", None),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        run,
    )
}

fn settled_budget_read(
    backend: Arc<dyn hermes_core::TerminalBackend>,
    max_chars: usize,
    mut params: Value,
) -> Result<String, hermes_core::ToolError> {
    crate::file_state::prepare_call("read_file", &mut params);
    let handler = ReadFileHandler::new(backend).with_max_read_chars(max_chars);
    let result = block_on(handler.execute(params.clone()));
    if let Ok(ref content) = result {
        crate::file_state::delivered("read_file", &params, true, content, false);
    }
    result
}

#[test]
fn budget_distinguishes_exact_fit_from_mid_line_clipping_and_eof() {
    let cases = [
        (58usize, "2|next", false, Some(2u64), true),
        (59, "2|next", true, Some(2), true),
        (59, "", true, None, false),
        (58, "", false, None, false),
    ];
    for (width, tail, expect_clipped, expect_next, expect_cursor) in cases {
        let first = format!("1|{}", "x".repeat(width));
        let (content, total) = if tail.is_empty() {
            (first, 1u64)
        } else {
            (format!("{first}\n{tail}"), 2u64)
        };
        let outcome = evaluate_read_window(&content, 1, None, Some(total), Some(60));
        assert_eq!(outcome.content, format!("1|{}", "x".repeat(58)));
        assert_eq!(outcome.truncated_lines, expect_clipped);
        assert_eq!(outcome.next_offset, expect_next);
        let hint = outcome.hint.as_deref().unwrap_or("");
        assert_eq!(hint.contains("Use offset="), expect_cursor);
        assert_eq!(hint.contains("clamped mid-line"), expect_clipped);
        assert_eq!(outcome.truncated, expect_clipped || !tail.is_empty());
    }
}

#[test]
fn exact_boundary_windows_emit_no_truncation_or_past_eof_cursor() {
    let all_100: String = (1..=100)
        .map(|i| format!("line-{i:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    let full = evaluate_read_window(&all_100, 1, Some(100), Some(100), None);
    assert!(!full.truncated);
    assert_eq!(full.truncated_by, None);
    assert!(!full.truncated_lines);
    assert_eq!(full.next_offset, None);
    assert_eq!(full.end_line, Some(100));
    assert_eq!(full.hint, None);

    let second_half: String = (51..=100)
        .map(|i| format!("line-{i:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    let tail_exact = evaluate_read_window(&second_half, 51, Some(50), Some(100), None);
    assert!(!tail_exact.truncated);
    assert_eq!(tail_exact.next_offset, None);
    assert_eq!(tail_exact.end_line, Some(100));
    assert_eq!(tail_exact.hint, None);

    let first_half: String = (1..=50)
        .map(|i| format!("line-{i:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    let paged = evaluate_read_window(&first_half, 1, Some(50), Some(100), None);
    assert!(paged.truncated);
    assert_eq!(paged.truncated_by, Some(ReadTruncationKind::LineLimit));
    assert_eq!(format_budget_output(&paged), first_half);
    assert!(!paged.truncated_lines);
    assert_eq!(paged.next_offset, Some(51));
    assert!(paged
        .hint
        .as_deref()
        .expect("line-limit hint")
        .contains("Use offset=51 to continue."));
}

#[test]
fn empty_single_line_and_past_eof_windows_behave_cleanly() {
    let empty = evaluate_read_window("", 1, Some(10), Some(0), Some(60));
    assert_eq!(empty.lines_kept, 0);
    assert_eq!(empty.end_line, None);
    assert!(!empty.truncated);
    assert_eq!(empty.next_offset, None);
    assert_eq!(empty.hint, None);
    assert_eq!(format_budget_output(&empty), "");

    let empty_inferred = evaluate_read_window("", 1, None, None, Some(60));
    assert_eq!(empty_inferred.total_lines, Some(0));

    let past_eof_inferred = evaluate_read_window("", 101, None, None, Some(60));
    assert_eq!(past_eof_inferred.total_lines, None);
    assert_eq!(past_eof_inferred.next_offset, None);

    let past_eof = evaluate_read_window("", 101, Some(50), Some(100), Some(60));
    assert!(!past_eof.truncated);
    assert_eq!(past_eof.next_offset, None);

    for raw in ["hello", "hello\n", "hello\r\n"] {
        let exact = evaluate_read_window(raw, 1, Some(1), Some(1), Some(5));
        assert!(!exact.truncated, "{raw:?}");
        assert!(!exact.truncated_lines, "{raw:?}");
        assert_eq!(exact.next_offset, None, "{raw:?}");
        assert_eq!(exact.lines_kept, 1, "{raw:?}");
        assert_eq!(exact.content, raw);
    }
}

#[test]
fn multiline_budget_utf8_clamping_and_unknown_total_lines() {
    let short = evaluate_read_window("one\ntwo", 3, Some(3), None, None);
    assert_eq!(short.total_lines, Some(4));

    let multi = evaluate_read_window("aaa\nbbb\nccc", 1, None, None, Some(7));
    assert!(multi.truncated);
    assert_eq!(multi.truncated_by, Some(ReadTruncationKind::Budget));
    assert!(!multi.truncated_lines);
    assert_eq!(multi.content, "aaa\nbbb");
    assert_eq!(multi.lines_kept, 2);
    assert_eq!(multi.total_lines, Some(3));
    assert_eq!(multi.next_offset, Some(3));

    // Unknown total_lines with limit == returned lines still allows continuation.
    let remote = evaluate_read_window("abcdef\nghijkl", 1, Some(2), None, Some(6));
    let last = evaluate_read_window("abcdef", 1, Some(1), None, Some(3));
    assert!(last.truncated_lines);
    assert_eq!(last.next_offset, None);
    assert!(!last.hint.unwrap().contains("offset="));
    assert_eq!(remote.total_lines, None);
    assert_eq!(remote.next_offset, Some(2));
    assert!(!remote.truncated_lines);
    let remote_hint = remote.hint.as_deref().expect("remote hint");
    assert!(remote_hint.contains("showing lines 1-1)."));
    assert!(remote_hint.contains("Use offset=2 to continue."));

    // Multi-byte UTF-8 overlong single line clamps at scalar boundary without panic.
    let utf8 = "日本語テスト";
    let clamped = evaluate_read_window(utf8, 1, None, Some(1), Some(3));
    assert_eq!(clamped.content, "日本語");
    assert!(clamped.truncated_lines);
    assert_eq!(clamped.next_offset, None);

    // Zero budget clamps safely to 1 char; u64::MAX offset avoids overflow.
    let zero_cap = evaluate_read_window("ab", 1, None, Some(1), Some(0));
    assert_eq!(zero_cap.content, "a");
    assert!(zero_cap.truncated_lines);

    let max_off = evaluate_read_window("abcdef", u64::MAX, Some(1), None, Some(3));
    assert_eq!(max_off.next_offset, None);
}

#[test]
fn configured_budget_and_local_line_counter_cover_all_sources() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().to_str().expect("utf-8 home");
    assert_eq!(configured_file_read_max_chars(Some(home)), None);

    let cases = [
        (
            "gateway.json",
            r#"{"tools":{"file_read_max_chars":"120"}}"#,
            Some(120),
        ),
        ("config.yaml", "file_read_max_chars: 80\n", Some(80)),
        ("cli-config.yaml", "file_read_max_chars: 0\n", Some(80)),
        (
            "cli-config.yaml",
            "tools:\n  file_read_max_chars: \"0\"\n",
            Some(80),
        ),
        (
            "cli-config.yaml",
            "tools:\n  file_read_max_chars: 64\n",
            Some(64),
        ),
    ];
    for (file, body, expected) in cases {
        std::fs::write(tmp.path().join(file), body).expect("write config");
        assert_eq!(configured_file_read_max_chars(Some(home)), expected);
    }

    let f_empty = tmp.path().join("empty.txt");
    let f_three = tmp.path().join("three.txt");
    std::fs::write(&f_empty, "").expect("empty");
    std::fs::write(&f_three, "a\nb\nc").expect("three");
    assert_eq!(block_on(count_local_file_lines(&f_empty)), Some(0));
    assert_eq!(block_on(count_local_file_lines(&f_three)), Some(3));
    std::fs::write(&f_three, "a\nb\nc\n").expect("three terminated lines");
    assert_eq!(block_on(count_local_file_lines(&f_three)), Some(3));
    assert_eq!(
        block_on(count_local_file_lines(&tmp.path().join("missing.txt"))),
        None
    );
}

fn setup_budget_fixture(
    name: &str,
    body: &str,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    Arc<dyn hermes_core::TerminalBackend>,
) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let file = tmp.path().join(name);
    std::fs::write(&file, body).expect("fixture");
    let backend: Arc<dyn hermes_core::TerminalBackend> =
        Arc::new(hermes_environments::LocalBackend::new(30, 100_000));
    (tmp, file, backend)
}

#[test]
fn read_budget_counts_only_limited_local_files_and_credits_only_whole_lines() {
    let (_tmp, file, _) = setup_budget_fixture("three.txt", "aaa\nbbb\nccc");
    let path = file.to_str().unwrap();
    let mut meta = super::ReadRequestMeta {
        raw_path: path,
        effective_path: path,
        is_local: true,
        unbounded: false,
        offset: None,
        limit: Some(2),
        tail: None,
        max_read_chars: Some(3),
    };
    for (local, limit, scope) in [
        (true, Some(2), "showing lines 1-1 of 3)"),
        (false, Some(2), "showing lines 1-1)"),
        (true, None, "showing lines 1-1 of 2)"),
    ] {
        meta.is_local = local;
        meta.limit = limit;
        meta.unbounded = limit.is_none();
        let read = block_on(ReadFileHandler::prepare_read_output(
            &meta,
            None,
            "aaa\nbbb".into(),
        ))
        .expect("whole first line");
        assert!(read.served.contains(scope), "{}", read.served);
        assert!(read.credit_allowed);
    }
    let clipped = block_on(ReadFileHandler::prepare_read_output(
        &meta,
        None,
        "long".into(),
    ))
    .expect("clipped first line");
    assert!(!clipped.credit_allowed);

    meta.max_read_chars = None;
    let exact = "é".repeat(super::DEFAULT_MAX_READ_CHARS);
    let read = block_on(ReadFileHandler::prepare_read_output(
        &meta,
        None,
        exact.clone(),
    ))
    .expect("exact safety limit");
    assert_eq!(read.served, exact);
    assert!(block_on(ReadFileHandler::prepare_read_output(
        &meta,
        None,
        exact + "x"
    ))
    .is_err());
}

#[test]
fn read_file_handler_budget_pages_earn_write_credit() {
    let (_tmp, two_lines, backend) = setup_budget_fixture("two.txt", "0123456789\nsecond\n");
    let path = two_lines.to_str().expect("path");

    with_local_env(|| {
        // Exact-fit first line + second line -> no clamped warning, valid next_offset=2.
        let p1 = settled_budget_read(
            backend.clone(),
            10,
            json!({ "path": path, "_hermes_session": "budget-e2e-pages" }),
        )
        .expect("page 1");
        assert!(p1.starts_with("0123456789\n\n"), "{p1}");
        assert!(p1.contains("Use offset=2 to continue."), "{p1}");
        assert!(!p1.contains("clamped mid-line"), "{p1}");

        // Second page reaches EOF cleanly -> no truncation notice; full write credit earned.
        let p2 = settled_budget_read(
            backend.clone(),
            10,
            json!({ "path": path, "offset": 2, "limit": 1, "_hermes_session": "budget-e2e-pages" }),
        )
        .expect("page 2");
        assert_eq!(p2, "second");

        let write_ok = block_on(WriteFileHandler::new(backend).execute(json!({
            "path": path,
            "content": "updated\n",
            "_hermes_session": "budget-e2e-pages"
        })));
        assert!(
            write_ok.is_ok(),
            "intact paged budget read should earn write credit: {write_ok:?}"
        );
    });
}

#[test]
fn read_file_handler_clamped_eof_omits_cursor_and_write_credit() {
    let (_tmp, one_overlong, backend) = setup_budget_fixture("overlong.txt", "0123456789X\n");
    let path = one_overlong.to_str().expect("path");

    with_local_env(|| {
        let clamped = settled_budget_read(
            backend.clone(),
            10,
            json!({ "path": path, "offset": 1, "limit": 1, "_hermes_session": "budget-e2e-clamp" }),
        )
        .expect("clamped read");
        assert!(clamped.starts_with("0123456789\n\n"), "{clamped}");
        assert!(clamped.contains("clamped mid-line"), "{clamped}");
        assert!(!clamped.contains("Use offset="), "{clamped}");

        let write_refused = block_on(WriteFileHandler::new(backend).execute(json!({
            "path": path,
            "content": "clobber\n",
            "_hermes_session": "budget-e2e-clamp"
        })));
        assert!(
            write_refused.is_err(),
            "clamped read must not bless write_file"
        );
    });
}

#[test]
fn read_file_handler_applies_budget_to_extracted_notebook_document() {
    let nb_json = json!({
        "nbformat": 4,
        "nbformat_minor": 5,
        "metadata": {},
        "cells": [
            { "cell_type": "markdown", "metadata": {}, "source": ["line one\n", "line two"] }
        ]
    });
    let (_tmp, nb, backend) = setup_budget_fixture("cells.ipynb", &nb_json.to_string());

    with_local_env(|| {
        let handler = ReadFileHandler::new(backend).with_max_read_chars(25);
        let out = block_on(handler.execute(json!({
            "path": nb.to_str().expect("nb path"),
            "_hermes_session": "budget-doc"
        })))
        .expect("notebook budget read");
        assert!(out.contains("Use offset="), "{out}");
    });
}
