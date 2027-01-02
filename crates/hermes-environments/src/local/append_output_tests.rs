// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

fn split_utf8_chunks(input: &str, max_chunk_bytes: usize) -> Vec<&str> {
    let mut chunks = Vec::new();
    let mut pos = 0;
    while pos < input.len() {
        let mut end = (pos + max_chunk_bytes).min(input.len());
        if end < input.len() {
            while end > pos && !input.is_char_boundary(end) {
                end -= 1;
            }
            if end == pos {
                let ch = input[pos..].chars().next().expect("non-empty");
                end = pos + ch.len_utf8();
            }
        }
        chunks.push(&input[pos..end]);
        pos = end;
    }
    chunks
}

fn assert_chunk_parity(payload: &str, max_chars: usize, chunk_sizes: &[usize]) {
    let expected = LocalBackend::slice_to_tail_chars(payload, max_chars);
    assert!(expected.len() <= max_chars);
    let max_buffered = max_chars.saturating_mul(2).saturating_add(4);

    for &chunk_size in chunk_sizes {
        let buf = Mutex::new(String::new());
        for chunk in split_utf8_chunks(payload, chunk_size) {
            LocalBackend::append_output(&buf, chunk, max_chars);
            let len = buf.lock().unwrap().len();
            assert!(
                len <= max_buffered,
                "buffer len {len} exceeded bound {max_buffered} (chunk={chunk_size}, max={max_chars})"
            );
        }
        let snapshot = {
            let guard = buf.lock().unwrap();
            LocalBackend::slice_to_tail_chars(&guard, max_chars)
        };
        assert_eq!(
            snapshot, expected,
            "snapshot mismatch for chunk_size={chunk_size}, max_chars={max_chars}"
        );
        assert!(snapshot.len() <= max_chars);

        LocalBackend::trim_output_to_limit(&buf, max_chars);
        assert_eq!(
            *buf.lock().unwrap(),
            expected,
            "trimmed mismatch for chunk_size={chunk_size}, max_chars={max_chars}"
        );
    }
}

#[test]
fn append_output_zero_limit_clears_and_keeps_buffer_empty() {
    let buf = Mutex::new(String::from("preexisting"));
    LocalBackend::append_output(&buf, "more text\n", 0);
    assert_eq!(*buf.lock().unwrap(), "");
    assert_eq!(LocalBackend::slice_to_tail_chars("abc\n", 0), "");
    assert_eq!(LocalBackend::slice_to_tail_chars("abc", 0), "");

    *buf.lock().unwrap() = String::from("stale");
    LocalBackend::trim_output_to_limit(&buf, 0);
    assert_eq!(*buf.lock().unwrap(), "");
    LocalBackend::trim_output_to_limit(&buf, 0);
    assert_eq!(*buf.lock().unwrap(), "");
}

#[test]
fn append_output_exact_parity_across_chunk_sizes_and_utf8() {
    let ascii_lines = (0..120)
        .map(|i| format!("line-{i:03} status=ok payload=alpha_beta_gamma\n"))
        .collect::<String>();
    let utf8_lines = (0..80)
        .map(|i| format!("行{i:02} café 留 🦀 val={i}\n"))
        .collect::<String>();
    let spaced_words = (0..120).map(|i| format!("tok{i:03} ")).collect::<String>();
    let tabbed_words = (0..120).map(|i| format!("col{i:03}\t")).collect::<String>();

    let max_chars = 256;
    let sizes = [1, 7, 64, max_chars, max_chars + 1, 4096];
    for payload in [
        ascii_lines.as_str(),
        utf8_lines.as_str(),
        spaced_words.as_str(),
        tabbed_words.as_str(),
        "line-one\nline-two\n",
    ] {
        assert_chunk_parity(payload, max_chars, &sizes);
    }

    // Exact boundary: input.len() == max_chars and input.len() == max_chars + 1.
    let exact = "a".repeat(32);
    assert_chunk_parity(&exact, 32, &[1, 7, 32]);
    let plus_one = format!("{}\n{}", "a".repeat(16), "b".repeat(16));
    assert_chunk_parity(&plus_one, 32, &[1, 7, 32, 33]);
}

#[test]
fn append_output_tiny_and_extreme_limits_preserve_utf8_and_avoid_overflow() {
    let emoji_stream = "🦀🦀🦀ab\ncd🦀ef";
    for max_chars in [1, 2, 3, 4, 5, 8] {
        assert_chunk_parity(emoji_stream, max_chars, &[1, 2, 3, 4, 7, 16]);
    }

    // Empty chunk and oversized pre-populated buffer stay valid.
    let buf = Mutex::new("x".repeat(40));
    LocalBackend::append_output(&buf, "", 10);
    assert!(buf.lock().unwrap().len() <= 14);

    // Overflow-safe upper limits must never wrap or panic.
    let huge = Mutex::new(String::from("hello\n"));
    LocalBackend::append_output(&huge, "world\n", usize::MAX);
    LocalBackend::append_output(&huge, "!", usize::MAX / 2 + 1);
    assert_eq!(*huge.lock().unwrap(), "hello\nworld\n!");
}

#[test]
fn append_output_secret_safe_cut_never_leaks_across_chunk_boundaries() {
    let unbroken = format!("CRED_VALUE_{}", "x".repeat(64));
    assert_chunk_parity(&unbroken, 16, &[1, 5, 7, 11, 16, 17, 25, 100]);
    assert_eq!(LocalBackend::slice_to_tail_chars(&unbroken, 16), "");

    let with_next_line = format!("CRED_VALUE_{}\nvisible_after\n", "y".repeat(64));
    assert_chunk_parity(&with_next_line, 24, &[1, 7, 13, 24, 25, 100]);
    assert_eq!(
        LocalBackend::slice_to_tail_chars(&with_next_line, 24),
        "visible_after\n"
    );
}

#[test]
fn append_output_and_trim_recover_from_poisoned_mutex() {
    let buf = Arc::new(Mutex::new(String::from("old_line\nkeep_me\n")));
    let poison_ref = Arc::clone(&buf);
    let _ = std::thread::spawn(move || {
        let _guard = poison_ref.lock().unwrap();
        panic!("intentional poison");
    })
    .join();
    assert!(buf.is_poisoned());

    LocalBackend::append_output(&buf, "tail\n", 16);
    LocalBackend::trim_output_to_limit(&buf, 16);
    let recovered = buf
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(recovered, "keep_me\ntail\n");
}

#[tokio::test]
async fn read_stream_to_buffer_large_stream_trims_to_exact_tail() {
    let window = 4_096;
    let payload = (0..600)
        .map(|i| format!("row={i:04} café 留 🦀 payload=ok\n"))
        .collect::<String>();
    let expected = LocalBackend::slice_to_tail_chars(&payload, window);

    let output = Arc::new(Mutex::new(String::new()));
    LocalBackend::read_stream_to_buffer(payload.as_bytes(), Arc::clone(&output), window).await;

    let final_buf = output.lock().unwrap().clone();
    assert_eq!(final_buf, expected);
    assert!(final_buf.len() <= window);
}

async fn assert_all_readers_match(
    backend: &LocalBackend,
    session_id: &str,
    expected: &str,
    limit: usize,
) {
    let poll = backend.poll_process(session_id).await.unwrap();
    assert_eq!(poll["output_preview"], json!(expected));

    let listed = backend.list_processes().await.unwrap();
    let entry = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["session_id"] == session_id)
        .expect("session listed");
    assert_eq!(entry["output_preview"], json!(expected));

    let log = backend
        .read_process_log(session_id, Some(0), Some(10_000))
        .await
        .unwrap();
    let expected_joined = expected.lines().collect::<Vec<_>>().join("\n");
    assert_eq!(log["output"], json!(expected_joined));
    assert!(log["output"].as_str().unwrap().len() <= limit);

    let timeout_snap = backend.wait_process(session_id, Some(0)).await.unwrap();
    assert_eq!(timeout_snap["status"], json!("timeout"));
    assert_eq!(timeout_snap["output"], json!(expected));
}

#[tokio::test]
async fn all_process_readers_enforce_max_output_chars_during_slack_and_after_exit() {
    let backend = LocalBackend::new(10, PROCESS_OUTPUT_WINDOW_CHARS);
    let started = backend
        .execute_command("cat", None, None, true, false)
        .await
        .unwrap();
    let session_id = serde_json::from_str::<Value>(&started.stdout)
        .unwrap()
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap()
        .to_string();

    let session = backend.get_session(&session_id).expect("session exists");
    let limit = session.max_output_chars;
    assert_eq!(limit, PROCESS_OUTPUT_WINDOW_CHARS);

    let mut full = String::new();
    let line = "2027-01-01T00:00:00Z INFO background-worker step=ok msg=bounded_tail_check\n";
    for idx in 0..4_100 {
        let entry = format!("{idx:04} {line}");
        full.push_str(&entry);
        LocalBackend::append_output(&session.output, &entry, limit);
    }
    let buffered_len = session.output.lock().unwrap().len();
    assert!(
        buffered_len > limit && buffered_len <= limit * 2,
        "expected live slack in ({limit}, {}], got {buffered_len}",
        limit * 2
    );

    let expected = LocalBackend::slice_to_tail_chars(&full, limit);
    assert!(expected.len() <= limit);
    assert_all_readers_match(&backend, &session_id, &expected, limit).await;

    backend.close_process_stdin(&session_id).await.unwrap();
    let exited = backend.wait_process(&session_id, Some(10)).await.unwrap();
    assert_eq!(exited["status"], json!("exited"));
    assert_eq!(exited["output"], json!(expected));
    assert!(session.output.lock().unwrap().len() <= limit);
}
