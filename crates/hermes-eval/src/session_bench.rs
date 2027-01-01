// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Synthetic, model-free session-scaling benchmark.
//!
//! Seeds disposable SQLite session stores with known session and message counts, then times
//! listing, keyword search, recent search and transcript load over repeated trials. Each scale
//! is self-validating: the report records what each surface returned, and a scale whose rows do
//! not match the seeded store fails the run.

use std::ffi::OsString;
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
const SUMMARY_KEY_VARS: [&str; 4] = [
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

/// Disposable home for one scale, removed when dropped.
struct TempBenchDir {
    path: PathBuf,
}

#[cfg(test)]
static LIVE_BENCH_DIRS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl TempBenchDir {
    fn new() -> Self {
        #[cfg(test)]
        LIVE_BENCH_DIRS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{TEMP_PREFIX}{}", uuid::Uuid::new_v4()));
        Self { path }
    }
}

impl Drop for TempBenchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
        #[cfg(test)]
        LIVE_BENCH_DIRS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Hides model credentials whilst a run goes on, restoring the process environment when dropped.
struct ModelFreeSearchEnv {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl ModelFreeSearchEnv {
    fn clear() -> Self {
        let saved = SUMMARY_KEY_VARS
            .iter()
            .map(|name| (*name, std::env::var_os(name)))
            .collect();
        for name in SUMMARY_KEY_VARS {
            std::env::remove_var(name);
        }
        Self { saved }
    }
}

impl Drop for ModelFreeSearchEnv {
    fn drop(&mut self) {
        for (name, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

struct Observations {
    listed_first: usize,
    listed_deep: usize,
    keyword_ids: Vec<String>,
    recent_ids: Vec<String>,
    transcript_messages: usize,
}

/// Run the benchmark across every configured session count.
///
/// Model credentials are hidden for the run's duration and restored afterwards, so keyword
/// search stays local.
pub async fn run_session_bench(config: &SessionBenchConfig) -> EvalResult<SessionBenchReport> {
    config.validate()?;
    let _model_free = ModelFreeSearchEnv::clear();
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
    backend
        .search(Some(&needle), None, SEARCH_LIMIT, None)
        .await
        .map_err(bench_error)?;

    let deep_offset = session_count / 2;
    let (list_first_page, listed_first) = measure_list(&store, 0, trials)?;
    let (list_deep_page, listed_deep) = measure_list(&store, deep_offset, trials)?;
    let (search_keyword, keyword_ids) = measure_search(&backend, Some(&needle), trials).await?;
    let (search_recent, recent_ids) = measure_search(&backend, None, trials).await?;
    let (transcript_load, transcript_messages) = measure_transcript(&store, &target_id, trials)?;
    let observed = Observations {
        listed_first,
        listed_deep,
        keyword_ids,
        recent_ids,
        transcript_messages,
    };
    let (observed_list_count, observed_search_hits, observed_transcript_messages) =
        verify_observations(session_count, messages_per_session, &target_id, &observed)?;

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
        observed_list_count,
        observed_search_hits,
        observed_transcript_messages,
    })
}

fn measure_list(
    store: &SessionPersistence,
    offset: usize,
    trials: usize,
) -> EvalResult<(LatencySummary, usize)> {
    let mut samples = Vec::with_capacity(trials);
    let mut listed = 0;
    for _ in 0..trials {
        let started = Instant::now();
        let page = store
            .list_session_page(LIST_LIMIT, offset)
            .map_err(bench_error)?;
        samples.push(elapsed_us(started));
        listed = page.sessions.len();
    }
    Ok((LatencySummary::from_samples(samples), listed))
}

async fn measure_search(
    backend: &SqliteSessionSearchBackend,
    query: Option<&str>,
    trials: usize,
) -> EvalResult<(LatencySummary, Vec<String>)> {
    let mut samples = Vec::with_capacity(trials);
    let mut ids = Vec::new();
    for _ in 0..trials {
        let started = Instant::now();
        let raw = backend
            .search(query, None, SEARCH_LIMIT, None)
            .await
            .map_err(bench_error)?;
        samples.push(elapsed_us(started));
        ids = search_hit_ids(&raw)?;
    }
    Ok((LatencySummary::from_samples(samples), ids))
}

fn measure_transcript(
    store: &SessionPersistence,
    session_id: &str,
    trials: usize,
) -> EvalResult<(LatencySummary, usize)> {
    let mut samples = Vec::with_capacity(trials);
    let mut messages = 0;
    for _ in 0..trials {
        let started = Instant::now();
        let loaded = store.load_local_session(session_id).map_err(bench_error)?;
        samples.push(elapsed_us(started));
        messages = local_transcript_len(session_id, loaded)?;
    }
    Ok((LatencySummary::from_samples(samples), messages))
}

fn search_hit_ids(raw: &str) -> EvalResult<Vec<String>> {
    let payload: Value = serde_json::from_str(raw)?;
    let results = payload["results"].as_array().cloned().unwrap_or_default();
    Ok(results
        .iter()
        .filter_map(|hit| hit["session_id"].as_str().map(str::to_string))
        .collect())
}

fn local_transcript_len(session_id: &str, loaded: Option<Vec<Message>>) -> EvalResult<usize> {
    match loaded {
        Some(messages) => Ok(messages.len()),
        None => Err(EvalError::TaskExecution(format!(
            "session {session_id} is not a local conversation"
        ))),
    }
}

fn verify_count(observed: usize, expected: usize, surface: &str) -> EvalResult<usize> {
    if observed == expected {
        Ok(observed)
    } else {
        Err(EvalError::TaskExecution(format!(
            "{surface}: observed {observed}, expected {expected}"
        )))
    }
}

fn require_target_hit(ids: &[String], target_id: &str) -> EvalResult<()> {
    if ids.iter().any(|id| id == target_id) {
        Ok(())
    } else {
        Err(EvalError::TaskExecution(format!(
            "keyword search missed planted session {target_id}"
        )))
    }
}

fn verify_observations(
    session_count: usize,
    messages_per_session: usize,
    target_id: &str,
    observed: &Observations,
) -> EvalResult<(usize, usize, usize)> {
    let deep_offset = session_count / 2;
    verify_count(
        observed.listed_first,
        LIST_LIMIT.min(session_count),
        "list first",
    )?;
    verify_count(
        observed.listed_deep,
        LIST_LIMIT.min(session_count - deep_offset),
        "list deep",
    )?;
    require_target_hit(&observed.keyword_ids, target_id)?;
    let hits = verify_count(observed.keyword_ids.len(), 1, "keyword hits")?;
    verify_count(
        observed.recent_ids.len(),
        SEARCH_LIMIT.min(session_count),
        "recent hits",
    )?;
    let transcript = verify_count(observed.transcript_messages, messages_per_session, "load")?;
    Ok((observed.listed_first, hits, transcript))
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
    seed_sessions(
        store,
        session_count,
        messages_per_session,
        target_index,
        &needle,
    )?;
    Ok((target_id, needle, elapsed_ms(started)))
}

fn seed_sessions(
    store: &SessionPersistence,
    session_count: usize,
    messages_per_session: usize,
    target_index: usize,
    needle: &str,
) -> EvalResult<()> {
    for index in 0..session_count {
        let id = session_id(index);
        let planted = (index == target_index).then_some(needle);
        let messages = synthetic_messages(index, messages_per_session, planted);
        store
            .persist_session(
                &id,
                &messages,
                Some("session-bench"),
                Some("cli"),
                Some(id.as_str()),
                None,
            )
            .map_err(bench_error)?;
    }
    Ok(())
}

fn synthetic_messages(index: usize, count: usize, needle: Option<&str>) -> Vec<Message> {
    (0..count)
        .map(|turn| {
            let kind = if turn % 2 == 0 { "question" } else { "reply" };
            let mut text = format!("Synthetic session {index} turn {turn} {kind}.");
            if turn == 0 {
                if let Some(needle) = needle {
                    text.push_str(&format!(" Planted recall token {needle}."));
                }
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
        table.push_str(&format!(
            "{} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}\n",
            row.session_count,
            row.messages_per_session,
            row.trials,
            row.seed_ms,
            row.list_first_page.p50_us,
            row.list_first_page.p95_us,
            row.list_deep_page.p50_us,
            row.list_deep_page.p95_us,
            row.search_keyword.p50_us,
            row.search_keyword.p95_us,
            row.search_recent.p50_us,
            row.search_recent.p95_us,
            row.transcript_load.p50_us,
            row.transcript_load.p95_us,
            row.observed_list_count,
            row.observed_search_hits,
            row.observed_transcript_messages,
        ));
    }
    table
}

#[cfg(test)]
mod tests;
