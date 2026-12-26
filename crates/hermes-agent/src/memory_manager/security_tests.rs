// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::json;

use super::fusion::{
    append_memory_fusion_trace_to, extract_graph_entities, fuse_memory_candidates,
    graph_enrich_candidates, lock_trace, memory_fusion_trace_path, score_memory_candidate,
    FusedMemoryCandidate,
};
use super::{build_memory_context_block, StreamingContextScrubber};

fn synthetic_token() -> String {
    ["sk-test", "delegation", "token-987654"].join("-")
}

#[test]
fn fusion_trace_redacts_query_and_enforces_size_cap() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let trace_path = tmp.path().join("logs").join("memory-fusion-trace.jsonl");
    let token = synthetic_token();
    let selected = [json!({"provider": "builtin", "score": 1.2, "confidence": 0.8})];

    append_memory_fusion_trace_to(
        &trace_path,
        4_096,
        &format!("recall token={token}"),
        2,
        &selected,
    );

    let first_raw = std::fs::read_to_string(&trace_path).expect("read trace file");
    assert!(!first_raw.contains(&token));
    let row: serde_json::Value = serde_json::from_str(first_raw.trim()).expect("parse trace json");
    assert_eq!(row["considered"], 2);
    assert!(!row["query"]
        .as_str()
        .expect("query string")
        .contains(&token));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&trace_path)
            .expect("trace metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o177, 0);
        assert_eq!(mode & 0o600, 0o600);
    }

    let first_len = std::fs::metadata(&trace_path).expect("first meta").len();
    append_memory_fusion_trace_to(&trace_path, first_len, "capped query", 1, &selected);
    append_memory_fusion_trace_to(&trace_path, first_len + 1, "too little room", 1, &selected);
    let second_len = std::fs::metadata(&trace_path).expect("second meta").len();
    assert_eq!(second_len, first_len);
}

#[test]
fn a_trace_row_must_fit_in_full_including_its_newline() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("trace");
    super::fusion::append_trace_row(&path, 3, "{}\n");
    assert_eq!(std::fs::read(&path).unwrap(), b"{}\n");
    super::fusion::append_trace_row(&path, 5, "{}\n");
    assert_eq!(std::fs::read(path).unwrap(), b"{}\n");
}

#[test]
fn a_partial_trace_write_cannot_corrupt_the_next_row() {
    use std::io::Write as _;

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("trace");
    super::fusion::append_trace_row(&path, 64, "[]\n");
    let mut attempted = false;
    super::fusion::append_trace_row_with(&path, 64, "[1]\n", |file, bytes| {
        attempted = true;
        file.write_all(&bytes[..2]).unwrap();
        assert!(std::fs::File::open(&path).unwrap().try_lock().is_err());
        Err(std::io::Error::other("partial write"))
    });
    assert!(attempted);
    super::fusion::append_trace_row(&path, 64, "{}\n");
    assert_eq!(std::fs::read(path).unwrap(), b"[]\n{}\n");
}

#[test]
fn a_busy_trace_lock_is_tried_twenty_times_and_a_failed_lock_once() {
    use std::fs::TryLockError;

    for (free_at, attempts, locked) in [(1, 1, true), (20, 20, true), (21, 20, false)] {
        let mut tries = 0;
        let mut waits = Vec::new();
        let outcome = lock_trace(
            || {
                tries += 1;
                if tries < free_at {
                    return Err(TryLockError::WouldBlock);
                }
                Ok(())
            },
            |wait| waits.push(wait),
        );
        assert_eq!(outcome.is_ok(), locked);
        assert_eq!(tries, attempts);
        assert_eq!(waits, vec![Duration::from_millis(5); attempts - 1]);
    }

    let mut tries = 0;
    let unsupported = lock_trace(
        || {
            tries += 1;
            Err(TryLockError::Error(std::io::ErrorKind::Unsupported.into()))
        },
        |_| panic!("only a busy lock is worth a wait"),
    );
    assert!(matches!(unsupported, Err(TryLockError::Error(_))));
    assert_eq!(tries, 1);
}

#[test]
fn a_trace_row_waits_for_the_lock_and_a_dropped_row_is_logged() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("trace");
    std::fs::write(&path, "[]\n").unwrap();
    let held = std::fs::File::open(&path).unwrap();
    held.lock().unwrap();
    let log_path = tmp.path().join("debug.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(log))
        .finish();
    let started = Instant::now();
    tracing::subscriber::with_default(subscriber, || {
        // The first pass registers both events, so the rebuild can undo an interest that
        // another test's thread cached for them.
        for _ in 0..2 {
            super::fusion::append_trace_row(&path, 64, "{}\n");
            append_memory_fusion_trace_to(&path.join("child"), 64, "ignored", 1, &[]);
            tracing::callsite::rebuild_interest_cache();
        }
    });
    // 19 waits of 5 ms for each row.
    assert!(started.elapsed() >= Duration::from_millis(190));
    let log = std::fs::read_to_string(log_path).unwrap();
    let dropped = "DEBUG hermes_agent::memory_manager::fusion: memory fusion trace row dropped";
    let busy = std::io::Error::from(std::io::ErrorKind::WouldBlock);
    assert!(log.contains(&format!("{dropped} error={busy}")), "{log}");
    assert!(log.contains(&format!("{dropped}: its folder")), "{log}");

    let file = std::fs::File::open(&path).unwrap();
    let mut held = Some(held);
    lock_trace(|| file.try_lock(), |_| drop(held.take())).unwrap();
    drop(file);
    super::fusion::append_trace_row(&path, 64, "{}\n");
    assert_eq!(std::fs::read(path).unwrap(), b"[]\n{}\n");
}

#[test]
fn fusion_trace_refuses_non_regular_target_and_non_dir_parent() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir_target = tmp.path().join("logs").join("memory-fusion-trace.jsonl");
    std::fs::create_dir_all(&dir_target).expect("create dir at trace path");
    append_memory_fusion_trace_to(&dir_target, 4_096, "ignored", 1, &[]);
    assert!(dir_target.is_dir());

    let file_parent = tmp.path().join("not_a_dir");
    std::fs::write(&file_parent, "file").expect("write file parent");
    let nested = file_parent.join("memory-fusion-trace.jsonl");
    append_memory_fusion_trace_to(&nested, 4_096, "ignored", 1, &[]);
    assert!(file_parent.is_file());
}

#[cfg(unix)]
#[test]
fn fusion_trace_refuses_symlink_target_and_symlink_parent() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let outside = tmp.path().join("outside");
    let logs = tmp.path().join("logs");
    std::fs::create_dir_all(&outside).expect("create outside");
    std::fs::create_dir_all(&logs).expect("create logs");

    let real_target = outside.join("protected.txt");
    std::fs::write(&real_target, "keep").expect("write target");
    let live_link = logs.join("live-trace.jsonl");
    std::os::unix::fs::symlink(&real_target, &live_link).expect("symlink live");
    append_memory_fusion_trace_to(&live_link, 4_096, "attempt", 1, &[]);
    assert_eq!(
        std::fs::read_to_string(&real_target).expect("read target"),
        "keep"
    );

    let dangling_target = outside.join("must-not-create.txt");
    let dangling_link = logs.join("dangling-trace.jsonl");
    std::os::unix::fs::symlink(&dangling_target, &dangling_link).expect("symlink dangling");
    append_memory_fusion_trace_to(&dangling_link, 4_096, "attempt", 1, &[]);
    assert!(!dangling_target.exists());

    let linked_logs = tmp.path().join("linked_logs");
    std::os::unix::fs::symlink(&outside, &linked_logs).expect("symlink parent");
    let via_linked_parent = linked_logs.join("memory-fusion-trace.jsonl");
    append_memory_fusion_trace_to(&via_linked_parent, 4_096, "attempt", 1, &[]);
    assert!(!outside.join("memory-fusion-trace.jsonl").exists());
}

#[cfg(windows)]
#[test]
fn fusion_trace_refuses_junction_parent_on_windows() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).expect("create outside");

    let linked_logs = tmp.path().join("linked_logs");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&linked_logs)
        .arg(&outside)
        .status()
        .expect("run mklink /J");
    assert!(status.success(), "mklink /J failed");

    let via_junction = linked_logs.join("memory-fusion-trace.jsonl");
    append_memory_fusion_trace_to(&via_junction, 4_096, "attempt", 1, &[]);
    assert!(!outside.join("memory-fusion-trace.jsonl").exists());
}

#[test]
fn streaming_scrubber_zero_alloc_scans_preserve_edge_cases() {
    let mut scrubber = StreamingContextScrubber::new();
    assert_eq!(scrubber.feed(""), "");

    let chunks = [
        "庭\n<MeMoRy-CoNtExT>\n",
        "hidden </memory-fake",
        " more </MeM",
        "oRy-CoNtExT>visible",
    ];
    let rendered = chunks
        .iter()
        .map(|chunk| scrubber.feed(chunk))
        .collect::<String>()
        + &scrubber.flush();
    assert_eq!(rendered, "庭\nvisible");

    let mut pending = StreamingContextScrubber::new();
    assert_eq!(pending.feed("hi <memory-context>"), "hi ");
    assert_eq!(pending.flush(), "<memory-context>");

    let mut inline = StreamingContextScrubber::new();
    assert_eq!(
        inline.feed("prefix<memory-context>\nbody"),
        "prefix<memory-context>\nbody"
    );
    assert_eq!(inline.flush(), "");

    let prewrapped = build_memory_context_block("<memory-context>fact</memory-context>");
    assert!(prewrapped.contains("fact"));
    assert_eq!(prewrapped.matches("<memory-context>").count(), 1);
}

fn make_candidate(provider: &str, content: &str) -> FusedMemoryCandidate {
    FusedMemoryCandidate {
        provider: provider.to_string(),
        content: content.to_string(),
    }
}

#[test]
fn fusion_graph_enrichment_early_returns() {
    assert!(
        memory_fusion_trace_path().ends_with(Path::new("logs").join("memory-fusion-trace.jsonl"))
    );

    assert!(graph_enrich_candidates(&[make_candidate("a", "alpha beta")], "alpha", 2).is_empty());
    let pair = [
        make_candidate("a", "alpha beta"),
        make_candidate("b", "beta gamma"),
    ];
    assert!(graph_enrich_candidates(&pair, "alpha", 1).is_empty());
    assert!(graph_enrich_candidates(&pair, "omega", 2).is_empty());
    let singletons = [make_candidate("a", "alpha"), make_candidate("b", "beta")];
    assert!(graph_enrich_candidates(&singletons, "alpha", 2).is_empty());
}

#[test]
fn fusion_graph_enrichment_links_and_caps() {
    let enriched = graph_enrich_candidates(
        &[
            make_candidate("a", "alpha beta gamma"),
            make_candidate("b", "gamma delta"),
        ],
        "alpha",
        2,
    );
    assert_eq!(enriched.len(), 1);
    assert!(enriched[0].content.contains("- gamma -> delta\n"));

    let many = (0..31)
        .map(|i| format!("w{i:03}"))
        .collect::<Vec<_>>()
        .join(" ");
    let capped = graph_enrich_candidates(
        &[make_candidate("a", &many), make_candidate("b", "zzz yyy")],
        "w000",
        3,
    );
    assert_eq!(
        capped[0]
            .content
            .lines()
            .filter(|line| line.starts_with("- "))
            .count(),
        12
    );
}

#[test]
fn fusion_entity_scoring_and_tie_breaking_cover_paths() {
    assert_eq!(
        extract_graph_entities("The alpha and alpha Beta xy"),
        vec!["alpha".to_string(), "beta".to_string()]
    );
    let weights: HashMap<String, f64> = HashMap::new();
    let (score, confidence) = score_memory_candidate(&make_candidate("x", "abc"), &[], &weights);
    assert!(score > 1.0);
    assert!((confidence - 0.65).abs() < 1e-9);

    // One of 2 terms matches, and the provider has half the highest weight.
    let weights = HashMap::from([("top".to_string(), 2.0)]);
    let terms = ["alpha", "omega"].map(str::to_string);
    let (_, confidence) = score_memory_candidate(&make_candidate("x", "alpha"), &terms, &weights);
    assert!((confidence - 0.5).abs() < 1e-9);

    let ties = fuse_memory_candidates(
        vec![
            make_candidate("contextlattice", "alpha bbb"),
            make_candidate("contextlattice", "alpha aaa"),
        ],
        "alpha",
    );
    assert_eq!(ties.len(), 2);
    assert!(ties[0].ends_with("] alpha aaa"));
    assert!(ties[1].ends_with("] alpha bbb"));
}
