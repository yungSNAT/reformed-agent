// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Synthetic, model-free session-scaling benchmark: seeds disposable SQLite stores and times
//! listing, search and transcript load; every trial validates its own result.

use std::collections::HashSet;
use std::fmt::Display;
use std::path::PathBuf;
use std::time::Instant;

use hermes_agent::SessionPersistence;
use hermes_core::Message;
use hermes_tools::{SessionSearchBackend, SqliteSessionSearchBackend};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{EvalError, EvalResult};

const LIST_LIMIT: usize = 20;
const SEARCH_LIMIT: usize = 5;
const TEMP_PREFIX: &str = "hermes-session-bench-";
const CONFIG_PREFIX: &str = "invalid session bench config: ";
const TABLE_HEADER: &str = "sessions messages trials seed_ms list_first_p50_us list_first_p95_us \
list_deep_p50_us list_deep_p95_us search_keyword_p50_us search_keyword_p95_us search_recent_p50_us \
search_recent_p95_us transcript_load_p50_us transcript_load_p95_us listed hits transcript_messages\n";

/// Session-search credentials that would let Hermes Tools summarise hits with a model.
pub const SUMMARY_KEY_VARS: [&str; 4] = [
    "HERMES_SESSION_SEARCH_SUMMARY_API_KEY",
    "HERMES_OPENAI_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
];

/// Configuration for one session-scaling benchmark run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBenchConfig {
    pub session_counts: Vec<usize>,
    pub trials: usize,
    pub messages_per_session: usize,
}

impl SessionBenchConfig {
    /// Reject empty or zero-sized work before any temporary store is created.
    pub fn validate(&self) -> EvalResult<()> {
        if self.session_counts.is_empty() {
            return Err(invalid_config("session_counts must not be empty"));
        }
        if self.session_counts.contains(&0) {
            return Err(invalid_config("session_counts must be at least 1"));
        }
        if self.trials == 0 {
            return Err(invalid_config("trials must be at least 1"));
        }
        if self.messages_per_session == 0 {
            return Err(invalid_config("messages_per_session must be at least 1"));
        }
        Ok(())
    }
}

/// Nearest-rank latency statistics for one measured surface, in microseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatencySummary {
    pub samples: usize,
    pub min_us: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub max_us: u64,
}

impl LatencySummary {
    /// Summarise raw samples; caller order does not matter.
    pub fn from_samples(mut samples: Vec<u64>) -> Self {
        samples.sort_unstable();
        Self {
            samples: samples.len(),
            min_us: samples.first().copied().unwrap_or(0),
            p50_us: nearest_rank(&samples, 50),
            p95_us: nearest_rank(&samples, 95),
            max_us: samples.last().copied().unwrap_or(0),
        }
    }
}

/// The smallest sample with at least `percentile`% of samples at or below it; zero when empty.
fn nearest_rank(sorted: &[u64], percentile: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (percentile * sorted.len()).div_ceil(100);
    sorted[rank - 1]
}

/// Timings and self-checks for one session count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionScaleResult {
    pub session_count: usize,
    pub messages_per_session: usize,
    pub trials: usize,
    pub seed_ms: u64,
    pub list_first_page: LatencySummary,
    pub list_deep_page: LatencySummary,
    pub search_keyword: LatencySummary,
    pub search_recent: LatencySummary,
    pub transcript_load: LatencySummary,
    pub observed_list_count: usize,
    pub observed_search_hits: usize,
    pub observed_transcript_messages: usize,
}

/// Report of a complete session-scaling run, one entry per configured session count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionBenchReport {
    pub results: Vec<SessionScaleResult>,
}

/// Parse a comma-separated list of positive session counts.
pub fn parse_session_counts(raw: &str) -> EvalResult<Vec<usize>> {
    raw.split(',').map(parse_session_count).collect()
}

fn parse_session_count(token: &str) -> EvalResult<usize> {
    let token = token.trim();
    if token.is_empty() {
        return Err(invalid_config("session counts must not be empty"));
    }
    let count: usize = token
        .parse()
        .map_err(|_| invalid_config(format!("invalid session count `{token}`")))?;
    if count == 0 {
        return Err(invalid_config("session counts must be at least 1"));
    }
    Ok(count)
}

fn invalid_config(message: impl Into<String>) -> EvalError {
    EvalError::Other(format!("{CONFIG_PREFIX}{}", message.into()))
}

fn task_error(message: String) -> EvalError {
    EvalError::TaskExecution(message)
}

fn surface_error(surface: &str, message: &str) -> EvalError {
    task_error(format!("{surface}: {message}"))
}

struct TempBenchDir {
    path: PathBuf,
}

impl TempBenchDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("{TEMP_PREFIX}{}", uuid::Uuid::new_v4()));
        Self { path }
    }
}

impl Drop for TempBenchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn find_configured_summary_key_with(
    lookup: impl Fn(&str) -> Option<String>,
) -> Option<&'static str> {
    SUMMARY_KEY_VARS
        .iter()
        .copied()
        .find(|&name| lookup(name).is_some_and(|value| !value.trim().is_empty()))
}

fn ensure_model_free_env() -> EvalResult<()> {
    ensure_model_free_env_with(|name| std::env::var(name).ok())
}

fn ensure_model_free_env_with(lookup: impl Fn(&str) -> Option<String>) -> EvalResult<()> {
    match find_configured_summary_key_with(lookup) {
        Some(name) => Err(EvalError::Other(format!(
            "session benchmark must stay model-free: unset {name}"
        ))),
        None => Ok(()),
    }
}

/// Run the benchmark across every configured session count.
///
/// Refuses to run whilst any summary credential is set; the CLI clears those variables first.
pub async fn run_session_bench(config: &SessionBenchConfig) -> EvalResult<SessionBenchReport> {
    config.validate()?;
    ensure_model_free_env()?;
    let mut results = Vec::with_capacity(config.session_counts.len());
    for &session_count in &config.session_counts {
        let scale = bench_scale(session_count, config.messages_per_session, config.trials).await?;
        results.push(scale);
    }
    Ok(SessionBenchReport { results })
}

async fn bench_scale(
    session_count: usize,
    messages_per_session: usize,
    trials: usize,
) -> EvalResult<SessionScaleResult> {
    let dir = TempBenchDir::new();
    let store = SessionPersistence::new(&dir.path);
    let (target_id, needle, seed_ms) = seed_scale(&store, session_count, messages_per_session)?;

    let backend =
        SqliteSessionSearchBackend::new_lazy(store.db_path().to_path_buf()).map_err(bench_error)?;
    // Open the lazy connection and FTS table now so the first trial measures steady-state work.
    warm_search(&backend, &needle).await?;

    let deep_offset = session_count / 2;
    let (list_first_page, first_ids) = measure_list(&store, 0, session_count, trials)?;
    let (list_deep_page, deep_ids) = measure_list(&store, deep_offset, session_count, trials)?;
    verify_page_separation(deep_offset, &first_ids, &deep_ids)?;
    let (search_keyword, keyword_ids) =
        measure_search(&backend, Some(&needle), 1, Some(&target_id), trials).await?;
    let recent_expected = SEARCH_LIMIT.min(session_count);
    let (search_recent, _recent_ids) =
        measure_search(&backend, None, recent_expected, None, trials).await?;
    let (transcript_load, transcript_messages) =
        measure_transcript(&store, &target_id, messages_per_session, trials)?;

    Ok(SessionScaleResult {
        session_count,
        messages_per_session,
        trials,
        seed_ms,
        list_first_page,
        list_deep_page,
        search_keyword,
        search_recent,
        transcript_load,
        observed_list_count: first_ids.len(),
        observed_search_hits: keyword_ids.len(),
        observed_transcript_messages: transcript_messages,
    })
}

async fn warm_search(backend: &SqliteSessionSearchBackend, needle: &str) -> EvalResult<()> {
    backend
        .search(Some(needle), None, SEARCH_LIMIT, None)
        .await
        .map_err(bench_error)?;
    Ok(())
}

fn validate_ids(ids: Vec<String>, expected: usize, surface: &str) -> EvalResult<Vec<String>> {
    if ids.len() != expected {
        let message = format!("observed {} ids, expected {expected}", ids.len());
        return Err(surface_error(surface, &message));
    }
    if ids.iter().any(String::is_empty) {
        return Err(surface_error(surface, "blank session id"));
    }
    let unique: HashSet<&str> = ids.iter().map(String::as_str).collect();
    if unique.len() != ids.len() {
        return Err(surface_error(surface, "duplicate session ids"));
    }
    Ok(ids)
}

fn measure_list(
    store: &SessionPersistence,
    offset: usize,
    session_count: usize,
    trials: usize,
) -> EvalResult<(LatencySummary, Vec<String>)> {
    let expected = LIST_LIMIT.min(session_count - offset);
    let surface = format!("list page at offset {offset}");
    let mut samples = Vec::with_capacity(trials);
    let mut first: Option<Vec<String>> = None;
    for _ in 0..trials {
        let started = Instant::now();
        let page = store
            .list_session_page(LIST_LIMIT, offset)
            .map_err(bench_error)?;
        samples.push(elapsed_us(started));
        let ids: Vec<String> = page.sessions.into_iter().map(|row| row.id).collect();
        let ids = validate_ids(ids, expected, &surface)?;
        match &first {
            Some(previous) if *previous != ids => {
                return Err(surface_error(&surface, "changed between trials"));
            }
            Some(_) => {}
            None => first = Some(ids),
        }
    }
    let summary = LatencySummary::from_samples(samples);
    Ok((summary, first.unwrap_or_default()))
}

fn verify_page_separation(
    deep_offset: usize,
    first_ids: &[String],
    deep_ids: &[String],
) -> EvalResult<()> {
    if deep_offset == 0 {
        return Ok(());
    }
    let surface = format!("list deep page at offset {deep_offset}");
    if deep_ids == first_ids || deep_ids.first() == first_ids.first() {
        return Err(surface_error(&surface, "repeats the first page"));
    }
    if deep_offset >= LIST_LIMIT {
        let first: HashSet<&str> = first_ids.iter().map(String::as_str).collect();
        if deep_ids.iter().any(|id| first.contains(id.as_str())) {
            return Err(surface_error(&surface, "overlaps the first page"));
        }
    }
    Ok(())
}

async fn measure_search(
    backend: &SqliteSessionSearchBackend,
    query: Option<&str>,
    expected_hits: usize,
    target_id: Option<&str>,
    trials: usize,
) -> EvalResult<(LatencySummary, Vec<String>)> {
    let surface = if query.is_some() {
        "keyword search"
    } else {
        "recent search"
    };
    let mut samples = Vec::with_capacity(trials);
    let mut last = Vec::new();
    for _ in 0..trials {
        let started = Instant::now();
        let raw = backend
            .search(query, None, SEARCH_LIMIT, None)
            .await
            .map_err(bench_error)?;
        samples.push(elapsed_us(started));
        let ids = validate_ids(search_hit_ids(&raw)?, expected_hits, surface)?;
        if let Some(target) = target_id {
            require_target_hit(&ids, target)?;
        }
        last = ids;
    }
    Ok((LatencySummary::from_samples(samples), last))
}

fn measure_transcript(
    store: &SessionPersistence,
    session_id: &str,
    expected_messages: usize,
    trials: usize,
) -> EvalResult<(LatencySummary, usize)> {
    let mut samples = Vec::with_capacity(trials);
    let mut messages = 0;
    for _ in 0..trials {
        let started = Instant::now();
        let loaded = store.load_local_session(session_id).map_err(bench_error)?;
        samples.push(elapsed_us(started));
        let len = local_transcript_len(session_id, loaded)?;
        messages = verify_count(len, expected_messages, "load")?;
    }
    Ok((LatencySummary::from_samples(samples), messages))
}

fn search_hit_ids(raw: &str) -> EvalResult<Vec<String>> {
    let payload: Value = serde_json::from_str(raw)?;
    match &payload["search_degraded"] {
        Value::Null | Value::Bool(false) => {}
        degraded => {
            let reason = degraded.as_str().unwrap_or("unexpected marker");
            return Err(task_error(format!("session search degraded: {reason}")));
        }
    }
    let results = payload["results"].as_array().cloned().unwrap_or_default();
    Ok(results
        .iter()
        .filter_map(|hit| hit["session_id"].as_str().map(str::to_string))
        .collect())
}

fn local_transcript_len(session_id: &str, loaded: Option<Vec<Message>>) -> EvalResult<usize> {
    match loaded {
        Some(messages) => Ok(messages.len()),
        None => Err(task_error(format!(
            "session {session_id} is not a local conversation"
        ))),
    }
}

fn verify_count(observed: usize, expected: usize, surface: &str) -> EvalResult<usize> {
    if observed == expected {
        Ok(observed)
    } else {
        Err(task_error(format!(
            "{surface}: observed {observed}, expected {expected}"
        )))
    }
}

fn require_target_hit(ids: &[String], target_id: &str) -> EvalResult<()> {
    if ids.iter().any(|id| id == target_id) {
        Ok(())
    } else {
        Err(task_error(format!(
            "keyword search missed planted session {target_id}"
        )))
    }
}

fn seed_scale(
    store: &SessionPersistence,
    session_count: usize,
    messages_per_session: usize,
) -> EvalResult<(String, String, u64)> {
    let target_index = session_count / 2;
    let target_id = session_id(target_index);
    let needle = format!("zqbenchneedle{session_count}");
    let started = Instant::now();
    for index in 0..session_count {
        let id = session_id(index);
        let planted = (index == target_index).then_some(needle.as_str());
        let messages = synthetic_messages(index, messages_per_session, planted);
        store
            .persist_session(
                &id,
                &messages,
                Some("session-bench"),
                Some("cli"),
                Some(&id),
                None,
            )
            .map_err(bench_error)?;
    }
    Ok((target_id, needle, elapsed_ms(started)))
}

fn synthetic_messages(index: usize, count: usize, needle: Option<&str>) -> Vec<Message> {
    (0..count)
        .map(|turn| {
            let kind = if turn % 2 == 0 { "question" } else { "reply" };
            let mut text = format!("Synthetic session {index} turn {turn} {kind}.");
            if let (0, Some(needle)) = (turn, needle) {
                text.push_str(&format!(" Planted recall token {needle}."));
            }
            if turn % 2 == 0 {
                Message::user(text)
            } else {
                Message::assistant(text)
            }
        })
        .collect()
}

fn session_id(index: usize) -> String {
    format!("bench-{index:05}")
}

fn elapsed_us(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn bench_error(error: impl Display) -> EvalError {
    EvalError::TaskExecution(format!("session benchmark failed: {error}"))
}

/// Render a report as a fixed-width-free table: one header line and one row per scale.
pub fn format_table(report: &SessionBenchReport) -> String {
    let mut table = String::from(TABLE_HEADER);
    for row in &report.results {
        let latency = [
            &row.list_first_page,
            &row.list_deep_page,
            &row.search_keyword,
            &row.search_recent,
            &row.transcript_load,
        ];
        table.push_str(&format!(
            "{} {} {} {}",
            row.session_count, row.messages_per_session, row.trials, row.seed_ms
        ));
        for summary in latency {
            table.push_str(&format!(" {} {}", summary.p50_us, summary.p95_us));
        }
        table.push_str(&format!(
            " {} {} {}\n",
            row.observed_list_count, row.observed_search_hits, row.observed_transcript_messages
        ));
    }
    table
}

#[cfg(test)]
mod tests;
