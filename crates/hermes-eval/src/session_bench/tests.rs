// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Unit tests for the synthetic session-scaling benchmark.

use std::time::Duration;

use hermes_core::{AgentError, MessageRole, ToolError};
use tokio::sync::{Mutex, MutexGuard};

use super::*;

/// Serialises tests that touch the process environment, the temp directory or timings.
static SERIAL: Mutex<()> = Mutex::const_new(());

async fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().await
}

fn serial_blocking() -> MutexGuard<'static, ()> {
    SERIAL.blocking_lock()
}

fn config(
    session_counts: Vec<usize>,
    trials: usize,
    messages_per_session: usize,
) -> SessionBenchConfig {
    SessionBenchConfig {
        session_counts,
        trials,
        messages_per_session,
    }
}

fn summary(samples: usize, min_us: u64, p50_us: u64, p95_us: u64, max_us: u64) -> LatencySummary {
    LatencySummary {
        samples,
        min_us,
        p50_us,
        p95_us,
        max_us,
    }
}

fn assert_config_error(error: EvalError, expected: &str) {
    assert_eq!(error.to_string(), format!("{CONFIG_PREFIX}{expected}"));
}

#[test]
fn parse_session_counts_accepts_positive_comma_lists() {
    assert_eq!(parse_session_counts("1").unwrap(), vec![1]);
    assert_eq!(
        parse_session_counts(" 1 , 100 ,500 ").unwrap(),
        vec![1, 100, 500]
    );
}

#[test]
fn parse_session_counts_rejects_empty_zero_and_non_numeric_input() {
    for (raw, expected) in [
        ("", "session counts must not be empty"),
        (" ", "session counts must not be empty"),
        ("1,,2", "session counts must not be empty"),
        ("0", "session counts must be at least 1"),
        ("1,0", "session counts must be at least 1"),
        ("abc", "invalid session count `abc`"),
        ("1,-2", "invalid session count `-2`"),
    ] {
        assert_config_error(parse_session_counts(raw).unwrap_err(), expected);
    }
}

#[test]
fn config_validation_rejects_empty_and_zero_work() {
    assert_eq!(config(vec![1], 1, 1).validate().unwrap(), ());
    for (bad, expected) in [
        (config(vec![], 1, 1), "session_counts must not be empty"),
        (
            config(vec![1, 0], 1, 1),
            "session_counts must be at least 1",
        ),
        (config(vec![1], 0, 1), "trials must be at least 1"),
        (
            config(vec![1], 1, 0),
            "messages_per_session must be at least 1",
        ),
    ] {
        assert_config_error(bad.validate().unwrap_err(), expected);
    }
}

#[test]
fn latency_summary_handles_empty_and_single_samples() {
    assert_eq!(LatencySummary::from_samples(vec![]), summary(0, 0, 0, 0, 0));
    assert_eq!(
        LatencySummary::from_samples(vec![42]),
        summary(1, 42, 42, 42, 42)
    );
}

#[test]
fn latency_summary_uses_nearest_rank_on_unsorted_samples() {
    assert_eq!(
        LatencySummary::from_samples(vec![90, 10, 70, 30, 50]),
        summary(5, 10, 50, 90, 90)
    );
    assert_eq!(
        LatencySummary::from_samples(vec![40, 10, 30, 20]),
        summary(4, 10, 20, 40, 40)
    );
    assert_eq!(
        LatencySummary::from_samples(vec![30, 10, 20]),
        summary(3, 10, 20, 30, 30)
    );
    assert_eq!(
        LatencySummary::from_samples((1..=20).rev().collect()),
        summary(20, 1, 10, 19, 20)
    );
}

#[test]
fn search_payloads_map_to_session_ids() {
    let raw = r#"{"results":[{"session_id":"a"},{"session_id":"b"},{"summary":"skip"}]}"#;
    assert_eq!(
        search_hit_ids(raw).unwrap(),
        vec!["a".to_string(), "b".to_string()]
    );
    assert_eq!(search_hit_ids("{}").unwrap(), Vec::<String>::new());
    assert!(matches!(
        search_hit_ids("not json"),
        Err(EvalError::Serde(_))
    ));
}

#[test]
fn degraded_search_payloads_are_rejected() {
    for marker in ["fts5_corrupt", "fts5_unavailable"] {
        let raw = format!(r#"{{"results":[],"search_degraded":"{marker}"}}"#);
        let error = search_hit_ids(&raw).unwrap_err().to_string();
        assert!(
            error.contains(&format!("session search degraded: {marker}")),
            "{error}"
        );
    }
    for allowed in [
        r#"{"results":[],"search_degraded":null}"#,
        r#"{"results":[],"search_degraded":false}"#,
        r#"{"results":[{"session_id":"a"}],"search_degraded":null}"#,
    ] {
        assert!(search_hit_ids(allowed).is_ok(), "{allowed}");
    }
    let error = search_hit_ids(r#"{"results":[],"search_degraded":true}"#)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("session search degraded: unexpected marker"),
        "{error}"
    );
}

#[test]
fn verification_helpers_report_exact_counts_and_errors() {
    assert_eq!(verify_count(2, 2, "hits").unwrap(), 2);
    assert_eq!(
        verify_count(2, 3, "list count").unwrap_err().to_string(),
        "task execution failed: list count: observed 2, expected 3"
    );
    let target = "bench-00005".to_string();
    assert_eq!(
        require_target_hit(&[target.clone(), "other".to_string()], &target).unwrap(),
        ()
    );
    assert_eq!(
        require_target_hit(&["other".to_string()], &target)
            .unwrap_err()
            .to_string(),
        "task execution failed: keyword search missed planted session bench-00005"
    );
    let loaded = Some(vec![Message::user("a"), Message::assistant("b")]);
    assert_eq!(local_transcript_len("s", loaded).unwrap(), 2);
    assert_eq!(
        local_transcript_len("s", None).unwrap_err().to_string(),
        "task execution failed: session s is not a local conversation"
    );
    assert_eq!(
        bench_error("boom").to_string(),
        "task execution failed: session benchmark failed: boom"
    );
    assert_eq!(
        bench_error(ToolError::ExecutionFailed("disk".into())).to_string(),
        "task execution failed: session benchmark failed: Tool execution failed: disk"
    );
    assert_eq!(
        bench_error(AgentError::Io("full".into())).to_string(),
        "task execution failed: session benchmark failed: I/O error: full"
    );
}

#[test]
fn synthetic_messages_alternate_roles_and_plant_one_needle() {
    let planted = synthetic_messages(7, 4, Some("zqneedle"));
    let roles: Vec<MessageRole> = planted.iter().map(|message| message.role).collect();
    assert_eq!(
        roles,
        vec![
            MessageRole::User,
            MessageRole::Assistant,
            MessageRole::User,
            MessageRole::Assistant
        ]
    );
    for (turn, message) in planted.iter().enumerate() {
        let text = message.content.as_deref().unwrap();
        let prefix = format!("Synthetic session 7 turn {turn}");
        assert!(text.contains(prefix.as_str()), "{text}");
        let kind = if turn % 2 == 0 { "question" } else { "reply" };
        assert!(text.contains(kind), "{text}");
        assert_eq!(text.contains("zqneedle"), turn == 0, "{text}");
    }
    let plain = synthetic_messages(2, 3, None);
    let plain_roles: Vec<MessageRole> = plain.iter().map(|message| message.role).collect();
    assert_eq!(
        plain_roles,
        vec![MessageRole::User, MessageRole::Assistant, MessageRole::User]
    );
    for message in &plain {
        let text = message.content.as_deref().unwrap();
        assert!(!text.contains("zqneedle"), "{text}");
    }
    assert_eq!(session_id(7), "bench-00007");
}

#[test]
fn temp_bench_dir_removes_itself_when_dropped() {
    let _guard = serial_blocking();
    let dir = TempBenchDir::new();
    let path = dir.path.clone();
    assert!(path.starts_with(std::env::temp_dir()));
    let name = path.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with(TEMP_PREFIX));
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("sessions.db"), b"synthetic").unwrap();
    drop(dir);
    assert!(!path.exists());
    let absent = TempBenchDir::new();
    let absent_path = absent.path.clone();
    drop(absent);
    assert!(!absent_path.exists());
}

#[test]
fn seed_scale_plants_the_midpoint_session() {
    let _guard = serial_blocking();
    let dir = TempBenchDir::new();
    let store = SessionPersistence::new(&dir.path);
    let (target_id, needle, _) = seed_scale(&store, 10, 2).unwrap();
    assert_eq!(target_id, "bench-00005");
    assert_eq!(needle, "zqbenchneedle10");
    let planted = store.load_local_session(&target_id).unwrap().unwrap();
    let text = planted[0].content.as_deref().unwrap();
    assert!(text.contains("zqbenchneedle10"), "{text}");
    let other = store.load_local_session("bench-00004").unwrap().unwrap();
    assert!(!other[0]
        .content
        .as_deref()
        .unwrap()
        .contains("zqbenchneedle10"));
    let (target_id, _, _) = seed_scale(&store, 1, 2).unwrap();
    assert_eq!(target_id, "bench-00000");
}

#[test]
fn elapsed_helpers_measure_elapsed_time() {
    let past = Instant::now() - Duration::from_millis(25);
    assert!(elapsed_ms(past) >= 25);
    assert!(elapsed_us(past) >= 25_000);
}

#[test]
fn summary_key_detection_uses_lookup_without_touching_the_environment() {
    assert_eq!(find_configured_summary_key_with(|_| None), None);
    for var in SUMMARY_KEY_VARS {
        for blank in ["", " ", "\t\n"] {
            let lookup = |name: &str| (name == var).then(|| blank.to_string());
            assert_eq!(find_configured_summary_key_with(lookup), None);
        }
        let lookup = |name: &str| (name == var).then(|| "sk-synthetic".to_string());
        assert_eq!(find_configured_summary_key_with(lookup), Some(var));
    }
    let all = |_: &str| Some("sk-synthetic".to_string());
    assert_eq!(
        find_configured_summary_key_with(all),
        Some(SUMMARY_KEY_VARS[0])
    );
    assert_eq!(ensure_model_free_env_with(|_| None).unwrap(), ());
    let error = ensure_model_free_env_with(|name| {
        (name == SUMMARY_KEY_VARS[2]).then(|| "sk-synthetic".to_string())
    })
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "session benchmark must stay model-free: unset OPENAI_API_KEY"
    );
}

#[test]
fn validate_ids_rejects_wrong_counts_blank_and_duplicate_ids() {
    let ok = vec!["bench-00001".to_string(), "bench-00002".to_string()];
    assert_eq!(validate_ids(ok.clone(), 2, "recent search").unwrap(), ok);
    let error = validate_ids(vec!["only".to_string()], 2, "recent search")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("recent search: observed 1 ids, expected 2"),
        "{error}"
    );
    let error = validate_ids(vec![String::new()], 1, "list page at offset 0")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("list page at offset 0: blank session id"),
        "{error}"
    );
    for surface in ["recent search", "list page at offset 0"] {
        let dup = vec!["bench-00001".to_string(), "bench-00001".to_string()];
        let error = validate_ids(dup, 2, surface).unwrap_err().to_string();
        assert!(
            error.contains(&format!("{surface}: duplicate session ids")),
            "{error}"
        );
    }
    let raw = r#"{"results":[{"session_id":"a"},{"session_id":"a"}]}"#;
    let dup_ids = search_hit_ids(raw).unwrap();
    let error = validate_ids(dup_ids, 2, "recent search")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("recent search: duplicate session ids"),
        "{error}"
    );
}

#[test]
fn page_separation_accepts_shifted_pages_and_rejects_repeated_or_overlapping_ones() {
    let ids = |names: &[&str]| {
        names
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    };
    let first = ids(&["e", "d", "c", "b", "a"]);
    assert_eq!(
        verify_page_separation(0, &ids(&["only"]), &ids(&["only"])).unwrap(),
        ()
    );
    for deep in [first.clone(), ids(&["e", "x"])] {
        let error = verify_page_separation(2, &first, &deep)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("list deep page at offset 2: repeats the first page"),
            "{error}"
        );
    }
    let shifted = ids(&["c", "b", "a"]);
    assert_eq!(verify_page_separation(2, &first, &shifted).unwrap(), ());
    let disjoint = ids(&["z", "y"]);
    assert_eq!(
        verify_page_separation(LIST_LIMIT, &first, &disjoint).unwrap(),
        ()
    );
    let overlap = ids(&["z", "a"]);
    let error = verify_page_separation(LIST_LIMIT, &first, &overlap)
        .unwrap_err()
        .to_string();
    let expected = format!("list deep page at offset {LIST_LIMIT}: overlaps the first page");
    assert!(error.contains(&expected), "{error}");
}

#[test]
fn format_table_prints_a_header_and_one_row_per_scale() {
    let report = SessionBenchReport {
        results: vec![SessionScaleResult {
            session_count: 25,
            messages_per_session: 8,
            trials: 3,
            seed_ms: 17,
            list_first_page: summary(2, 1, 2, 3, 4),
            list_deep_page: summary(2, 5, 6, 7, 8),
            search_keyword: summary(2, 9, 10, 11, 12),
            search_recent: summary(2, 13, 14, 15, 16),
            transcript_load: summary(2, 17, 18, 19, 20),
            observed_list_count: 20,
            observed_search_hits: 1,
            observed_transcript_messages: 8,
        }],
    };
    assert_eq!(
        format_table(&report),
        format!("{TABLE_HEADER}25 8 3 17 2 3 6 7 10 11 14 15 18 19 20 1 8\n")
    );
    assert_eq!(
        format_table(&SessionBenchReport { results: vec![] }),
        TABLE_HEADER
    );
}

#[tokio::test]
async fn run_session_bench_checks_disjoint_deep_pages_when_scale_fills_a_page() {
    let _guard = serial().await;
    let report = run_session_bench(&config(vec![40], 1, 2)).await.unwrap();
    assert_eq!(report.results[0].observed_list_count, LIST_LIMIT);
    assert_eq!(report.results[0].observed_search_hits, 1);
    assert_eq!(report.results[0].observed_transcript_messages, 2);
}

#[tokio::test]
async fn run_session_bench_reports_all_scales() {
    let _guard = serial().await;
    let report = run_session_bench(&config(vec![1, 10], 2, 6)).await.unwrap();
    assert_eq!(report.results.len(), 2);
    for (result, count) in report.results.iter().zip([1usize, 10]) {
        assert_eq!(result.session_count, count);
        assert_eq!(result.messages_per_session, 6);
        assert_eq!(result.trials, 2);
        assert_eq!(result.observed_list_count, count.min(LIST_LIMIT));
        assert_eq!(result.observed_search_hits, 1);
        assert_eq!(result.observed_transcript_messages, 6);
        for surface in [
            &result.list_first_page,
            &result.list_deep_page,
            &result.search_keyword,
            &result.search_recent,
            &result.transcript_load,
        ] {
            assert_eq!(surface.samples, 2);
            assert!(surface.min_us <= surface.p50_us, "{surface:?}");
            assert!(surface.p50_us <= surface.p95_us, "{surface:?}");
            assert!(surface.p95_us <= surface.max_us, "{surface:?}");
        }
    }
    let table = format_table(&report);
    let lines: Vec<&str> = table.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[1].starts_with("1 6 2 "), "{}", lines[1]);
    assert!(lines[1].ends_with(" 1 1 6"), "{}", lines[1]);
    assert!(lines[2].starts_with("10 6 2 "), "{}", lines[2]);
    assert!(lines[2].ends_with(" 10 1 6"), "{}", lines[2]);
    let json = serde_json::to_string(&report).unwrap();
    let round_trip: SessionBenchReport = serde_json::from_str(&json).unwrap();
    assert_eq!(round_trip, report);
}

#[tokio::test]
async fn run_session_bench_rejects_invalid_config_before_working() {
    let error = run_session_bench(&config(vec![], 1, 1)).await.unwrap_err();
    assert_config_error(error, "session_counts must not be empty");
}
