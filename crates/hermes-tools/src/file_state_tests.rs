// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

fn params(session: &str, call: &str) -> Value {
    let mut params = serde_json::json!({});
    params[SESSION_PARAM] = Value::from(session);
    params[CALL_PARAM] = Value::from(call);
    params
}

#[tokio::test]
async fn a_reused_call_id_does_not_credit_another_sessions_read() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    std::fs::write(&a, "x's file\n").unwrap();
    std::fs::write(&b, "y's file\n").unwrap();
    let (x, y) = (
        params("reused-id-x", "reused-call"),
        params("reused-id-y", "reused-call"),
    );

    note_read(&x, &a, None, None, "x's file\n").await;
    note_read(&y, &b, None, None, "y's file\n").await;
    delivered("read_file", &x, true, "x's view", true);
    settle_view(Some("reused-id-x"), "reused-call", "x's view");

    assert!(state().peek("reused-id-y", &b) == (None, None));
    assert!(state().peek("reused-id-x", &a).0.is_some());
}

#[tokio::test]
async fn a_reused_call_id_settles_only_its_own_sessions_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("shared.txt");
    std::fs::write(&file, "same text\n").unwrap();
    let (a, b) = (
        params("reused-settle-a", "reused-settle"),
        params("reused-settle-b", "reused-settle"),
    );

    note_read(&a, &file, None, None, "same text\n").await;
    delivered("read_file", &a, true, "same view", true);
    note_read(&b, &file, None, None, "same text\n").await;
    delivered("read_file", &b, true, "same view", true);
    // A's model is given its read whole; B's budget cuts B's.
    settle_view(Some("reused-settle-a"), "reused-settle", "same view");
    settle_view(Some("reused-settle-b"), "reused-settle", "same [cut]");

    assert!(state().peek("reused-settle-a", &file).0.is_some());
    assert!(state().peek("reused-settle-b", &file).0.is_none());
}

#[tokio::test]
async fn eviction_and_note_read_or_delivered_guard_edges() {
    // Local State eviction for MAX_SESSIONS and MAX_FILES.
    let mut local = State::default();
    for i in 0..=MAX_SESSIONS {
        local.seen(&format!("evict-s-{i}"), PathBuf::from("a"));
    }
    assert_eq!(local.sessions.len(), MAX_SESSIONS);
    for i in 0..=MAX_FILES {
        local.seen("evict-files", PathBuf::from(format!("f-{i}")));
    }
    assert_eq!(local.sessions["evict-files"].files.len(), MAX_FILES);

    let dir = tempfile::tempdir().unwrap();
    let p = params("edge-sess", "edge-call");
    // Missing file.
    note_read(&p, &dir.path().join("missing.txt"), None, None, "").await;
    // Non-UTF-8 file.
    let bin = dir.path().join("bin.dat");
    std::fs::write(&bin, [0xff, 0xfe]).unwrap();
    note_read(&p, &bin, None, None, "").await;
    // Mismatched content.
    let txt = dir.path().join("ok.txt");
    std::fs::write(&txt, "actual\n").unwrap();
    note_read(&p, &txt, None, None, "stale").await;
    // delivered without call id.
    delivered("read_file", &serde_json::json!({}), true, "", false);

    // Pending cap eviction.
    let dummy_prefix = "evict-pending-sess";
    {
        let mut st = state();
        for i in 0..MAX_PENDING {
            st.pending.insert(
                (dummy_prefix.to_string(), format!("c-{i}")),
                Pending {
                    session: dummy_prefix.to_string(),
                    file: txt.clone(),
                    version: Version::of(b"actual\n"),
                    lines: 1,
                    start: 0,
                    end: 1,
                    delivered: None,
                    used: 0,
                },
            );
        }
    }
    note_read(&p, &txt, None, None, "actual\n").await;
    state()
        .pending
        .retain(|(s, _), _| s != dummy_prefix && s != "edge-sess");
}

#[test]
fn match_read_slice_and_note_read_snapshot_cover_all_edges() {
    assert_eq!(match_read_slice("", Some(0), Some(5), ""), (0, 0, 0, true));
    assert_eq!(
        match_read_slice("a\nb\nc\n", Some(1), Some(2), "b\nc"),
        (3, 1, 3, true)
    );
    assert_eq!(
        match_read_slice("a\nb\nc\n", Some(1), Some(2), "b"),
        (3, 1, 3, false)
    );
    assert_eq!(
        match_read_slice("a\nb\nc\n", Some(1), Some(2), "wrong\nc"),
        (3, 1, 3, false)
    );
    assert_eq!(
        match_read_slice("a\nb\nc\n", Some(1), Some(2), "b\nc\n"),
        (3, 1, 3, false)
    );
    assert_eq!(
        match_read_slice("a\n\nb\n", Some(0), Some(3), "a\n\nb"),
        (3, 0, 3, true)
    );

    let no_call = serde_json::json!({});
    assert!(!has_call(&no_call));
    note_read_snapshot(&no_call, PathBuf::from("x"), b"hello\n", 1, 0, 1);

    let p = params("snap-sess", "snap-call");
    assert!(has_call(&p));
    let f = PathBuf::from("snap-file.txt");
    note_read_snapshot(&p, f.clone(), b"line1\nline2\n", 2, 0, 2);
    delivered("read_file", &p, true, "line1\nline2\n", false);
    assert_eq!(
        state().peek("snap-sess", &f).0,
        Some(Version::of(b"line1\nline2\n"))
    );
    state().sessions.remove("snap-sess");
}
