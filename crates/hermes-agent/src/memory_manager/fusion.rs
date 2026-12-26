// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Memory recall fusion, entity-graph enrichment, and bounded trace logging.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::TryLockError;
use std::io::{Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

/// Maximum size in bytes (10 MiB) for `memory-fusion-trace.jsonl`, including the final newline.
const MAX_FUSION_TRACE_BYTES: u64 = 10_485_760;

/// Another session holds the trace lock only for one row, so a busy lock is worth a short wait.
const TRACE_LOCK_ATTEMPTS: usize = 20;
const TRACE_LOCK_WAIT: Duration = Duration::from_millis(5);

static ENTITY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_]{2,}").expect("entity regex is valid"));

const STOPWORDS: &[&str] = &[
    "the", "and", "with", "from", "that", "this", "were", "have", "has", "for", "into", "your",
    "user", "session", "memory", "context", "about", "will", "shall", "must", "should",
];

#[derive(Debug, Clone)]
pub(super) struct FusedMemoryCandidate {
    pub(super) provider: String,
    pub(super) content: String,
}

pub(super) fn memory_fusion_enabled() -> bool {
    std::env::var("HERMES_MEMORY_FUSION")
        .map(|v| {
            !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off"
            )
        })
        .unwrap_or(true)
}

pub(super) fn memory_fusion_top_k() -> usize {
    std::env::var("HERMES_MEMORY_FUSION_TOP_K")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(6)
}

pub(super) fn memory_fusion_weights() -> HashMap<String, f64> {
    let raw = std::env::var("HERMES_MEMORY_FUSION_WEIGHTS")
        .unwrap_or_else(|_| "builtin=1.2,contextlattice=1.25,supermemory=1.15".to_string());
    let mut weights = HashMap::new();
    for piece in raw.split(',') {
        let token = piece.trim();
        if token.is_empty() {
            continue;
        }
        let mut split = token.splitn(2, '=');
        let Some(name) = split.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(weight) = split
            .next()
            .map(str::trim)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
        else {
            continue;
        };
        weights.insert(name.to_ascii_lowercase(), weight);
    }
    weights
}

fn memory_fusion_min_confidence() -> f64 {
    std::env::var("HERMES_MEMORY_FUSION_MIN_CONFIDENCE")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .map(|v| v.clamp(0.0, 1.0))
        .unwrap_or(0.0)
}

fn memory_fusion_trace_enabled() -> bool {
    std::env::var("HERMES_MEMORY_FUSION_TRACE")
        .ok()
        .map(|raw| {
            matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

pub(super) fn memory_fusion_trace_path() -> PathBuf {
    hermes_config::hermes_home()
        .join("logs")
        .join("memory-fusion-trace.jsonl")
}

fn ensure_trace_parent(path: &Path) -> Option<()> {
    let parent = path.parent()?;
    if let Ok(meta) = std::fs::symlink_metadata(parent) {
        // False for a symlink or junction, as the metadata is the link's own.
        return meta.is_dir().then_some(());
    }
    std::fs::create_dir_all(parent).ok()
}

pub(super) fn lock_trace(
    mut try_lock: impl FnMut() -> Result<(), TryLockError>,
    mut wait: impl FnMut(Duration),
) -> Result<(), TryLockError> {
    for _ in 1..TRACE_LOCK_ATTEMPTS {
        match try_lock() {
            Err(TryLockError::WouldBlock) => wait(TRACE_LOCK_WAIT),
            outcome => return outcome,
        }
    }
    try_lock()
}

fn open_trace_file(path: &Path) -> std::io::Result<std::fs::File> {
    if std::fs::symlink_metadata(path).is_ok_and(|meta| !meta.file_type().is_file()) {
        return Err(std::io::Error::other("the trace is not a regular file"));
    }
    let mut opts = std::fs::OpenOptions::new();
    // Append-only handles cannot truncate a partial row on Windows. Read access keeps the
    // open from waiting for a reader if a FIFO replaces the file after the check above.
    opts.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(path)?;
    lock_trace(|| file.try_lock(), std::thread::sleep)?;
    file.seek(SeekFrom::End(0))?;
    Ok(file)
}

pub(super) fn append_trace_row(path: &Path, max_bytes: u64, row: &str) {
    append_trace_row_with(path, max_bytes, row, std::fs::File::write_all);
}

pub(super) fn append_trace_row_with(
    path: &Path,
    max_bytes: u64,
    row: &str,
    write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
) {
    if let Err(err) = write_trace_row(path, max_bytes, row, write) {
        tracing::debug!(error = %err, "memory fusion trace row dropped");
    }
}

fn write_trace_row(
    path: &Path,
    max_bytes: u64,
    row: &str,
    write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut file = open_trace_file(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || row.len() as u64 > max_bytes.saturating_sub(meta.len()) {
        return Err(std::io::Error::other("the trace has no room for the row"));
    }
    let written = write(&mut file, row.as_bytes());
    if written.is_err() {
        let _ = file.set_len(meta.len());
    }
    written
}

pub(super) fn append_memory_fusion_trace_to(
    path: &Path,
    max_bytes: u64,
    query: &str,
    considered: usize,
    selected: &[serde_json::Value],
) {
    if ensure_trace_parent(path).is_none() {
        tracing::debug!("memory fusion trace row dropped: its folder cannot be used");
        return;
    }
    let redacted_query = super::redact_memory_text(query);
    let row = serde_json::json!({
        "ts": hermes_core::time::now_rfc3339(),
        "query": redacted_query,
        "considered": considered,
        "selected": selected,
        "min_confidence": memory_fusion_min_confidence(),
    });
    append_trace_row(path, max_bytes, &format!("{row}\n"));
}

fn append_memory_fusion_trace(query: &str, considered: usize, selected: &[serde_json::Value]) {
    if !memory_fusion_trace_enabled() {
        return;
    }
    let path = memory_fusion_trace_path();
    append_memory_fusion_trace_to(&path, MAX_FUSION_TRACE_BYTES, query, considered, selected);
}

pub(super) fn memory_graph_depth() -> usize {
    std::env::var("HERMES_MEMORY_GRAPH_DEPTH")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(2)
}

pub(super) fn query_terms(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|tok| tok.trim_matches(|c: char| !c.is_alphanumeric()))
        .map(|tok| tok.to_ascii_lowercase())
        .filter(|tok| tok.len() >= 3)
        .collect()
}

fn canonical_memory_key(text: &str) -> String {
    text.to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn build_entity_adjacency(candidates: &[FusedMemoryCandidate]) -> HashMap<String, HashSet<String>> {
    let mut adjacency: HashMap<String, HashSet<String>> = HashMap::new();
    for candidate in candidates {
        let entities = extract_graph_entities(&candidate.content);
        for (i, a) in entities.iter().enumerate() {
            for b in &entities[(i + 1)..] {
                adjacency.entry(a.clone()).or_default().insert(b.clone());
                adjacency.entry(b.clone()).or_default().insert(a.clone());
            }
        }
    }
    adjacency
}

fn collect_graph_links(
    adjacency: &HashMap<String, HashSet<String>>,
    starts: Vec<String>,
    depth: usize,
) -> Vec<String> {
    let mut visited: HashSet<String> = starts.iter().cloned().collect();
    let mut queue: VecDeque<(String, usize)> = starts.into_iter().map(|n| (n, 0)).collect();
    let mut links = Vec::new();

    while let Some((node, dist)) = queue.pop_front() {
        if dist >= depth {
            continue;
        }
        for next in adjacency.get(&node).into_iter().flatten() {
            links.push(format!("{node} -> {next}"));
            if visited.insert(next.clone()) {
                queue.push_back((next.clone(), dist + 1));
            }
            if links.len() >= 20 {
                return links;
            }
        }
    }

    links
}

pub(super) fn graph_enrich_candidates(
    candidates: &[FusedMemoryCandidate],
    query: &str,
    depth: usize,
) -> Vec<FusedMemoryCandidate> {
    if candidates.len() < 2 || depth <= 1 {
        return Vec::new();
    }

    let adjacency = build_entity_adjacency(candidates);
    if adjacency.is_empty() {
        return Vec::new();
    }

    let query_nodes: Vec<String> = query_terms(query)
        .into_iter()
        .filter(|t| adjacency.contains_key(t))
        .collect();
    if query_nodes.is_empty() {
        return Vec::new();
    }

    let links = collect_graph_links(&adjacency, query_nodes, depth);
    let mut summary = String::from(
        "Graph-depth memory hints (additive to ContextLattice and provider recall):\n",
    );
    for link in links.into_iter().take(12) {
        summary.push_str("- ");
        summary.push_str(&link);
        summary.push('\n');
    }

    vec![FusedMemoryCandidate {
        provider: "graph-depth".to_string(),
        content: summary,
    }]
}

pub(super) fn extract_graph_entities(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut entities = Vec::new();
    for m in ENTITY_RE.find_iter(text) {
        let token = m.as_str().to_ascii_lowercase();
        if STOPWORDS.contains(&token.as_str()) {
            continue;
        }
        if seen.insert(token.clone()) {
            entities.push(token);
        }
        if entities.len() >= 24 {
            break;
        }
    }
    entities
}

pub(super) fn score_memory_candidate(
    candidate: &FusedMemoryCandidate,
    terms: &[String],
    weights: &HashMap<String, f64>,
) -> (f64, f64) {
    let content_lc = candidate.content.to_ascii_lowercase();
    let provider_weight = weights
        .get(&candidate.provider.to_ascii_lowercase())
        .copied()
        .unwrap_or(1.0);
    let term_hits = terms
        .iter()
        .filter(|term| content_lc.contains(term.as_str()))
        .count() as f64;
    let term_score = if terms.is_empty() {
        0.0
    } else {
        term_hits / terms.len() as f64
    };
    let length_score = (candidate.content.len() as f64 / 1200.0).min(1.0) * 0.1;
    let score = provider_weight + term_score + length_score;
    let max_weight = weights.values().copied().fold(1.0_f64, f64::max);
    let confidence = ((provider_weight / max_weight) * 0.65 + term_score * 0.35).clamp(0.0, 1.0);
    (score, confidence)
}

fn sort_scored_candidates(scored: &mut [(f64, f64, FusedMemoryCandidate)]) {
    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| a.2.provider.cmp(&b.2.provider))
            .then_with(|| {
                canonical_memory_key(&a.2.content).cmp(&canonical_memory_key(&b.2.content))
            })
    });
}

pub(super) fn fuse_memory_candidates(
    candidates: Vec<FusedMemoryCandidate>,
    query: &str,
) -> Vec<String> {
    let terms = query_terms(query);
    let weights = memory_fusion_weights();
    let min_confidence = memory_fusion_min_confidence();
    let considered = candidates.len();
    let mut scored: Vec<(f64, f64, FusedMemoryCandidate)> = candidates
        .into_iter()
        .map(|entry| {
            let (score, confidence) = score_memory_candidate(&entry, &terms, &weights);
            (score, confidence, entry)
        })
        .collect();
    sort_scored_candidates(&mut scored);

    let mut seen = HashSet::new();
    let mut fused = Vec::new();
    let mut trace_rows: Vec<serde_json::Value> = Vec::new();
    let top_k = memory_fusion_top_k();
    for (score, confidence, entry) in scored {
        if confidence < min_confidence {
            continue;
        }
        let key = canonical_memory_key(&entry.content);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        trace_rows.push(serde_json::json!({
            "provider": entry.provider,
            "score": score,
            "confidence": confidence,
        }));
        fused.push(format!(
            "[{} score={:.3} conf={:.2}] {}",
            entry.provider,
            score,
            confidence,
            entry.content.trim()
        ));
        if fused.len() >= top_k {
            break;
        }
    }
    append_memory_fusion_trace(query, considered, &trace_rows);
    fused
}
