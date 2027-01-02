// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `ModelsDevClient` — the main entry point for the models.dev registry.
//!
//! Mirrors the Python module-level functions in `agent/models_dev.py` but
//! packaged as a struct so that:
//!
//! - tests can inject a custom base URL or pre-seeded cache without
//!   touching the global filesystem
//! - downstream code can hold an `Arc<ModelsDevClient>` for DI
//! - cache state is explicit rather than module-global
//!
//! For the common case where no customisation is needed, the parent module
//! exposes `default_client()` which is a process-wide singleton.

use hermes_core::sync::RwLockExt;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Map, Value};
use strsim::normalized_levenshtein;
use tracing::debug;

use super::cache;
use super::mapping;
use super::parse;
use super::types::{ModelCapabilities, ModelInfo, ProviderInfo};

/// Public URL of the models.dev API.
pub const MODELS_DEV_URL: &str = "https://models.dev/api.json";

/// In-memory cache lifetime — matches Python `_MODELS_DEV_CACHE_TTL = 3600`.
const CACHE_TTL: Duration = Duration::from_secs(3_600);

/// When the network fetch fails and we fall back to the disk cache, treat
/// the cached data as "5 minutes from expiring" so the next call retries
/// the network rather than serving a stale snapshot for a full hour.
/// Mirrors the `_models_dev_cache_time = time.time() - _MODELS_DEV_CACHE_TTL + 300`
/// trick in Python.
const DISK_FALLBACK_REMAINING: Duration = Duration::from_secs(300);

/// HTTP timeout for the network fetch. Python uses `timeout=15`.
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Negative-cache cooldown after a failed network fetch when no fresh cached
/// registry is available, avoiding repeated 15 s timeout storms across
/// sequential provider lookups. Always bypassed when `force_refresh == true`.
const FAILURE_COOLDOWN: Duration = Duration::from_secs(30);

/// Substring/regex patterns that indicate non-agentic / noise models —
/// TTS, embedding, dated previews, image-only, etc. Verbatim port of
/// `_NOISE_PATTERNS` in `agent/models_dev.py`.
fn noise_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)-tts\b|embedding|live-|-(preview|exp)-\d{2,4}[-_]|-image\b|-image-preview\b|-customtools\b",
        )
        .expect("noise regex compiles")
    })
}

// ---------------------------------------------------------------------------
// Internal cache state
// ---------------------------------------------------------------------------

fn empty_registry() -> Arc<Value> {
    static EMPTY: OnceLock<Arc<Value>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(Value::Object(Map::new()))))
}

#[derive(Debug, Clone)]
struct CacheState {
    /// The full registry: `{ provider_id -> { ..., "models": { model_id -> entry } } }`.
    data: Arc<Value>,
    /// When the cache was last populated.
    last_refresh: Option<Instant>,
    /// When the cache "should expire" — overrideable so disk-fallback can
    /// look almost-stale.
    expires_at: Option<Instant>,
    /// Deadline until which non-forced fetches short-circuit after a failed
    /// network refresh.
    failure_cooldown_until: Option<Instant>,
}

impl Default for CacheState {
    fn default() -> Self {
        Self {
            data: empty_registry(),
            last_refresh: None,
            expires_at: None,
            failure_cooldown_until: None,
        }
    }
}

impl CacheState {
    fn is_fresh(&self) -> bool {
        match (self.last_refresh, self.expires_at) {
            (Some(_), Some(exp)) => Instant::now() < exp,
            _ => false,
        }
    }

    fn is_populated(&self) -> bool {
        self.data.as_object().is_some_and(|m| !m.is_empty())
    }

    fn in_failure_cooldown(&self) -> bool {
        self.failure_cooldown_until
            .is_some_and(|until| Instant::now() < until)
    }
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// One search hit from [`ModelsDevClient::search`].
#[derive(Debug, Clone)]
pub struct SearchHit {
    /// Hermes provider ID.
    pub provider: String,
    /// Model ID as reported by models.dev.
    pub model_id: String,
    /// Raw entry — callers may further parse into [`ModelInfo`] if needed.
    pub entry: Value,
}

/// Client for the models.dev registry.
///
/// Construction is cheap; one client per process is normally enough. Use
/// [`crate::models_dev::default_client`] for the global singleton.
pub struct ModelsDevClient {
    base_url: String,
    cache_path: PathBuf,
    http: reqwest::Client,
    state: RwLock<CacheState>,
    failure_cooldown: Duration,
}

impl ModelsDevClient {
    /// Build a client with custom endpoint + cache path. Production callers
    /// usually want [`ModelsDevClient::default`].
    pub fn new(base_url: impl Into<String>, cache_path: impl Into<PathBuf>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            base_url: base_url.into(),
            cache_path: cache_path.into(),
            http,
            state: RwLock::new(CacheState::default()),
            failure_cooldown: FAILURE_COOLDOWN,
        }
    }

    /// Production default — hits `models.dev/api.json` and uses
    /// `<HERMES_HOME>/models_dev_cache.json`.
    pub fn default_production() -> Self {
        Self::new(MODELS_DEV_URL, cache::default_cache_path())
    }

    // ---------- test-only seam ----------

    /// Replace the in-memory cache with a pre-built registry. Intended for
    /// tests; the disk cache is **not** touched.
    #[doc(hidden)]
    pub fn seed_cache(&self, data: Value) {
        let shared = if data.is_null() {
            empty_registry()
        } else {
            Arc::new(data)
        };
        self.store_cache(shared, CACHE_TTL);
    }

    fn store_cache(&self, data: Arc<Value>, ttl: Duration) {
        let mut state = self.state.write_or_recover();
        state.data = data;
        let now = Instant::now();
        state.last_refresh = Some(now);
        state.expires_at = Some(now + ttl);
        state.failure_cooldown_until = None;
    }

    fn record_fetch_failure(&self) {
        let mut state = self.state.write_or_recover();
        state.failure_cooldown_until = Some(Instant::now() + self.failure_cooldown);
    }

    async fn fetch_remote(&self) -> Option<Value> {
        let resp = match self.http.get(&self.base_url).send().await {
            Ok(resp) => resp,
            Err(e) => {
                debug!("Failed to fetch models.dev: {e}");
                return None;
            }
        };
        if !resp.status().is_success() {
            debug!(status = %resp.status(), "models.dev returned non-success status");
            return None;
        }
        match resp.json::<Value>().await {
            Ok(v) if v.as_object().is_some_and(|m| !m.is_empty()) => Some(v),
            Ok(_) => {
                debug!("models.dev returned empty / non-object payload");
                None
            }
            Err(e) => {
                debug!("Failed to decode models.dev JSON: {e}");
                None
            }
        }
    }

    // ---------- core fetch ----------

    /// Fetch the full registry. Resolution order:
    /// 1. Fresh in-memory cache (within [`CACHE_TTL`]) or active negative-cache
    ///    cooldown (unless `force_refresh` is `true`).
    /// 2. Network fetch (`base_url`); persist to disk on success.
    /// 3. Disk cache (treated as expiring in [`DISK_FALLBACK_REMAINING`]).
    /// 4. Record failure cooldown and return the existing snapshot (or empty object).
    pub async fn fetch(&self, force_refresh: bool) -> Value {
        if !force_refresh {
            let state = self.state.read_or_recover();
            if (state.is_fresh() && state.is_populated()) || state.in_failure_cooldown() {
                return (*state.data).clone();
            }
        }

        if let Some(v) = self.fetch_remote().await {
            self.store_cache(Arc::new(v.clone()), CACHE_TTL);
            if let Err(e) = cache::save(&self.cache_path, &v) {
                debug!(?self.cache_path, "Failed to persist models.dev cache: {e}");
            }
            return v;
        }

        // Try disk fallback only if in-memory cache is empty.
        let already_populated = self.state.read_or_recover().is_populated();
        if !already_populated {
            if let Some(disk) = cache::load(&self.cache_path) {
                self.store_cache(Arc::new(disk.clone()), DISK_FALLBACK_REMAINING);
                debug!("Loaded models.dev from disk cache");
                return disk;
            }
        }

        self.record_fetch_failure();
        self.snapshot()
    }

    fn snapshot_arc(&self) -> Arc<Value> {
        Arc::clone(&self.state.read_or_recover().data)
    }

    /// Synchronous read of the in-memory cache without triggering network.
    /// Returns an empty `Value::Object` if the cache is unpopulated.
    pub fn snapshot(&self) -> Value {
        (*self.snapshot_arc()).clone()
    }

    // ---------- look-ups (sync, off the in-memory snapshot) ----------

    /// Look up the context window for a Hermes `(provider, model)` pair.
    pub fn lookup_context(&self, provider: &str, model: &str) -> Option<u64> {
        let snap = self.snapshot_arc();
        let (_, entry) = find_model_entry(&snap, provider, model)?;
        parse::extract_context(entry)
    }

    /// Resolve the compact capability struct for a Hermes `(provider, model)` pair.
    pub fn capabilities(&self, provider: &str, model: &str) -> Option<ModelCapabilities> {
        let snap = self.snapshot_arc();
        let (_, entry) = find_model_entry(&snap, provider, model)?;
        Some(parse::parse_model_capabilities(entry))
    }

    /// Resolve full [`ModelInfo`] for a Hermes / models.dev `(provider, model)` pair.
    pub fn model_info(&self, provider: &str, model: &str) -> Option<ModelInfo> {
        let mdev_id = mapping::resolve_models_dev_id(provider);
        let snap = self.snapshot_arc();
        let models = snap.get(mdev_id)?.get("models")?.as_object()?;
        let (mid, entry) = find_entry_case_insensitive(models, model)?;
        Some(parse::parse_model_info(mid, entry, mdev_id))
    }

    /// Resolve full [`ProviderInfo`] for a Hermes / models.dev provider ID.
    pub fn provider_info(&self, provider: &str) -> Option<ProviderInfo> {
        let mdev_id = mapping::resolve_models_dev_id(provider);
        let snap = self.snapshot_arc();
        let raw = snap.get(mdev_id)?;
        raw.is_object()
            .then(|| parse::parse_provider_info(mdev_id, raw))
    }

    /// All model IDs for a Hermes provider (any tool_call value, no filtering).
    pub fn list_provider_models(&self, provider: &str) -> Vec<String> {
        let snap = self.snapshot_arc();
        provider_models(&snap, provider)
            .map(|models| models.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Model IDs suitable for agentic use: `tool_call=true` AND not matching
    /// the noise patterns (see [`noise_re`]).
    pub fn list_agentic_models(&self, provider: &str) -> Vec<String> {
        let snap = self.snapshot_arc();
        let Some(models) = provider_models(&snap, provider) else {
            return Vec::new();
        };
        models
            .iter()
            .filter(|(mid, entry)| is_agentic_model(mid, entry))
            .map(|(mid, _)| mid.clone())
            .collect()
    }

    /// Fuzzy search across the registry.
    ///
    /// Algorithm matches Python's `search_models_dev`:
    /// 1. Substring matches first (case-insensitive), in declaration order.
    /// 2. Fill remaining slots via normalized-levenshtein matches with a
    ///    similarity ≥ 0.4 (Python's `difflib.cutoff=0.4`).
    pub fn search(&self, query: &str, provider: Option<&str>, limit: usize) -> Vec<SearchHit> {
        if limit == 0 {
            return Vec::new();
        }

        let snap = self.snapshot_arc();
        let Some(snap_obj) = snap.as_object().filter(|o| !o.is_empty()) else {
            return Vec::new();
        };

        let candidates = collect_search_candidates(snap_obj, provider);
        if candidates.is_empty() {
            return Vec::new();
        }

        let query_lower = query.to_lowercase();
        let mut seen: HashSet<(&str, &str)> = HashSet::new();
        let mut results: Vec<SearchHit> = Vec::new();

        for &(prov, mid, entry) in &candidates {
            if contains_ignore_case(mid, &query_lower) {
                seen.insert((prov, mid));
                results.push(SearchHit {
                    provider: prov.to_string(),
                    model_id: mid.to_string(),
                    entry: entry.clone(),
                });
                if results.len() >= limit {
                    return results;
                }
            }
        }

        rank_fuzzy_hits(&candidates, &seen, &query_lower, limit, &mut results);
        results
    }
}

impl Default for ModelsDevClient {
    fn default() -> Self {
        Self::default_production()
    }
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

fn provider_models<'a>(snap: &'a Value, provider: &str) -> Option<&'a Map<String, Value>> {
    let mdev_id = mapping::resolve_models_dev_id(provider);
    snap.get(mdev_id)?.get("models")?.as_object()
}

fn find_model_entry<'a>(
    snap: &'a Value,
    provider: &str,
    model: &str,
) -> Option<(&'a String, &'a Value)> {
    let models = provider_models(snap, provider)?;
    find_entry_case_insensitive(models, model)
}

fn is_agentic_model(mid: &str, entry: &Value) -> bool {
    entry
        .as_object()
        .and_then(|o| o.get("tool_call"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && !noise_re().is_match(mid)
}

fn collect_search_candidates<'a>(
    snap_obj: &'a Map<String, Value>,
    provider: Option<&'a str>,
) -> Vec<(&'a str, &'a str, &'a Value)> {
    let mut candidates = Vec::new();
    if let Some(p) = provider {
        let Some(mdev_id) = mapping::to_models_dev(p) else {
            return candidates;
        };
        push_provider_candidates(snap_obj, p, mdev_id, &mut candidates);
    } else {
        for &(hermes, mdev) in mapping_pairs() {
            push_provider_candidates(snap_obj, hermes, mdev, &mut candidates);
        }
    }
    candidates
}

fn push_provider_candidates<'a>(
    snap_obj: &'a Map<String, Value>,
    hermes: &'a str,
    mdev: &str,
    out: &mut Vec<(&'a str, &'a str, &'a Value)>,
) {
    let Some(models) = snap_obj
        .get(mdev)
        .and_then(|p| p.get("models"))
        .and_then(Value::as_object)
    else {
        return;
    };
    out.extend(
        models
            .iter()
            .map(|(mid, mdata)| (hermes, mid.as_str(), mdata)),
    );
}

fn rank_fuzzy_hits(
    candidates: &[(&str, &str, &Value)],
    seen: &HashSet<(&str, &str)>,
    query_lower: &str,
    limit: usize,
    results: &mut Vec<SearchHit>,
) {
    let mut lower_buf = String::new();
    let mut scored: Vec<(f64, (&str, &str, &Value))> = candidates
        .iter()
        .copied()
        .filter(|&(prov, mid, _)| !seen.contains(&(prov, mid)))
        .filter_map(|candidate| {
            let mid = candidate.1;
            let score = if mid.is_ascii() {
                lower_buf.clear();
                lower_buf.push_str(mid);
                lower_buf.make_ascii_lowercase();
                normalized_levenshtein(query_lower, &lower_buf)
            } else {
                normalized_levenshtein(query_lower, &mid.to_lowercase())
            };
            (score >= 0.4).then_some((score, candidate))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));

    let remaining = limit.saturating_sub(results.len());
    for (_, (prov, mid, entry)) in scored.into_iter().take(remaining) {
        results.push(SearchHit {
            provider: prov.to_string(),
            model_id: mid.to_string(),
            entry: entry.clone(),
        });
    }
}

fn eq_ignore_case(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

fn contains_ignore_case(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let needle = needle_lower.as_bytes();
        haystack
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}

fn find_entry_case_insensitive<'a>(
    models: &'a Map<String, Value>,
    model: &str,
) -> Option<(&'a String, &'a Value)> {
    if let Some((k, v)) = models.get_key_value(model) {
        if v.is_object() {
            return Some((k, v));
        }
    }
    models
        .iter()
        .find(|(k, v)| v.is_object() && eq_ignore_case(k, model))
}

/// Re-expose the static pairs from `mapping` without making them public.
fn mapping_pairs() -> &'static [(&'static str, &'static str)] {
    // mapping.rs keeps `PAIRS` private; we read through the forward map in a
    // deterministic-but-unspecified order. Convert into a stable Vec via a
    // OnceCell so search results don't reshuffle between calls.
    use std::sync::OnceLock;
    static PAIRS: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
    PAIRS
        .get_or_init(|| {
            let mut v: Vec<_> = mapping::forward_map()
                .iter()
                .map(|(h, m)| (*h, *m))
                .collect();
            v.sort_by(|a, b| a.0.cmp(b.0));
            v
        })
        .as_slice()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Value {
        json!({
            "anthropic": {
                "name": "Anthropic",
                "env": ["ANTHROPIC_API_KEY"],
                "api": "https://api.anthropic.com/v1",
                "doc": "https://docs.anthropic.com",
                "models": {
                    "claude-sonnet-4-5": {
                        "name": "Claude Sonnet 4.5",
                        "family": "claude",
                        "tool_call": true,
                        "attachment": true,
                        "limit": {"context": 200000, "output": 8192},
                        "cost": {"input": 3.0, "output": 15.0}
                    },
                    "claude-haiku-3-5": {
                        "tool_call": true,
                        "limit": {"context": 200000}
                    },
                    "claude-3-tts": {
                        "tool_call": true,
                        "limit": {"context": 100000}
                    }
                }
            },
            "google": {
                "name": "Google",
                "env": ["GOOGLE_API_KEY"],
                "api": "https://generativelanguage.googleapis.com",
                "models": {
                    "gemini-2.0-flash": {
                        "tool_call": true,
                        "attachment": true,
                        "limit": {"context": 1048576, "output": 8192}
                    },
                    "embedding-001": {
                        "tool_call": false
                    },
                    "gemini-live-001": {
                        "tool_call": true
                    }
                }
            },
            "github-copilot": {
                "name": "GitHub Copilot",
                "env": ["GITHUB_TOKEN"],
                "api": "https://api.githubcopilot.com",
                "models": {
                    "gpt-4.1": {
                        "tool_call": true,
                        "limit": {"context": 200000}
                    }
                }
            }
        })
    }

    fn client_with_fixture() -> ModelsDevClient {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let c = ModelsDevClient::new("http://invalid.invalid/api.json", cache_path);
        c.seed_cache(fixture());
        // Leak the tempdir so the path stays valid for the duration of the
        // test; tests don't actually touch disk.
        std::mem::forget(dir);
        c
    }

    #[test]
    fn lookup_context_returns_value_for_known_models() {
        let c = client_with_fixture();
        assert_eq!(
            c.lookup_context("anthropic", "claude-sonnet-4-5"),
            Some(200_000)
        );
        assert_eq!(
            c.lookup_context("gemini", "gemini-2.0-flash"),
            Some(1_048_576)
        );
    }

    #[test]
    fn lookup_context_case_insensitive_fallback() {
        let c = client_with_fixture();
        assert_eq!(
            c.lookup_context("anthropic", "CLAUDE-SONNET-4-5"),
            Some(200_000)
        );
    }

    #[test]
    fn lookup_context_returns_none_for_unknown() {
        let c = client_with_fixture();
        assert_eq!(c.lookup_context("anthropic", "nonexistent"), None);
        assert_eq!(c.lookup_context("unknown-provider", "any"), None);
    }

    #[test]
    fn capabilities_uses_models_dev_data() {
        let c = client_with_fixture();
        let caps = c.capabilities("anthropic", "claude-sonnet-4-5").unwrap();
        assert!(caps.supports_tools);
        assert!(caps.supports_vision);
        assert!(!caps.supports_reasoning);
        assert_eq!(caps.context_window, 200_000);
        assert_eq!(caps.max_output_tokens, 8_192);
        assert_eq!(caps.model_family, "claude");
    }

    #[test]
    fn model_info_returns_full_struct() {
        let c = client_with_fixture();
        let info = c.model_info("anthropic", "claude-sonnet-4-5").unwrap();
        assert_eq!(info.id, "claude-sonnet-4-5");
        assert_eq!(info.name, "Claude Sonnet 4.5");
        assert_eq!(info.cost_input, 3.0);
        assert!(info.has_cost_data());
        assert!(info.supports_vision());
    }

    #[test]
    fn provider_info_returns_metadata() {
        let c = client_with_fixture();
        let info = c.provider_info("anthropic").unwrap();
        assert_eq!(info.id, "anthropic");
        assert_eq!(info.env, vec!["ANTHROPIC_API_KEY"]);
        assert_eq!(info.model_count, 3);
    }

    #[test]
    fn provider_info_resolves_alias_through_mapping() {
        let c = client_with_fixture();
        let info = c.provider_info("gemini").unwrap();
        assert_eq!(info.id, "google"); // mapping rewrites gemini → google
    }

    #[test]
    fn malformed_catalogue_entries_do_not_hide_valid_models() {
        let dir = tempfile::tempdir().unwrap();
        let client =
            ModelsDevClient::new("http://127.0.0.1:0/api.json", dir.path().join("cache.json"));
        let mut registry = fixture();
        registry["google"] = json!(["unavailable"]);
        registry["anthropic"]["models"]["CLAUDE-SONNET-4-5"] = Value::Null;
        client.seed_cache(registry);

        assert!(client.provider_info("gemini").is_none());
        assert!(client.list_provider_models("gemini").is_empty());
        assert!(client.search("gemini", Some("gemini"), 3).is_empty());
        let info = client.model_info("anthropic", "CLAUDE-SONNET-4-5").unwrap();
        assert_eq!(info.id, "claude-sonnet-4-5");
        let hits = client.search("claude-haiku-3-5", None, 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].model_id, "claude-haiku-3-5");
    }

    #[test]
    fn list_provider_models_returns_all() {
        let c = client_with_fixture();
        let mut models = c.list_provider_models("anthropic");
        models.sort();
        assert_eq!(
            models,
            vec!["claude-3-tts", "claude-haiku-3-5", "claude-sonnet-4-5"]
        );
    }

    #[test]
    fn list_provider_models_accepts_models_dev_provider_ids() {
        let c = client_with_fixture();
        let mut via_models_dev = c.list_provider_models("github-copilot");
        via_models_dev.sort();
        assert_eq!(via_models_dev, vec!["gpt-4.1"]);

        let mut via_hermes_alias = c.list_provider_models("copilot");
        via_hermes_alias.sort();
        assert_eq!(via_hermes_alias, via_models_dev);
    }

    #[test]
    fn list_agentic_models_filters_noise_and_non_tool_call() {
        let c = client_with_fixture();
        let mut models = c.list_agentic_models("anthropic");
        models.sort();
        // claude-3-tts excluded (matches `-tts\b` noise pattern).
        assert_eq!(models, vec!["claude-haiku-3-5", "claude-sonnet-4-5"]);

        let mut g_models = c.list_agentic_models("gemini");
        g_models.sort();
        // embedding-001 excluded (tool_call=false), gemini-live-001 excluded (`live-`).
        assert_eq!(g_models, vec!["gemini-2.0-flash"]);
    }

    #[test]
    fn search_substring_match_first() {
        let c = client_with_fixture();
        let hits = c.search("sonnet", None, 5);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].model_id, "claude-sonnet-4-5");
    }

    #[test]
    fn search_falls_back_to_fuzzy() {
        let c = client_with_fixture();
        let hits = c.search("claude-haiko-3-5", Some("anthropic"), 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].model_id, "claude-haiku-3-5");
    }

    #[test]
    fn search_respects_limit() {
        let c = client_with_fixture();
        let hits = c.search("claude", None, 2);
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn search_unknown_provider_returns_empty() {
        let c = client_with_fixture();
        let hits = c.search("anything", Some("not-a-provider"), 5);
        assert!(hits.is_empty());
    }

    #[test]
    fn search_empty_registry_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let c = ModelsDevClient::new("http://invalid/", dir.path().join("c.json"));
        let hits = c.search("claude", None, 5);
        assert!(hits.is_empty());
    }

    #[tokio::test]
    async fn fetch_uses_in_memory_cache_when_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let c = ModelsDevClient::new("http://127.0.0.1:1/api.json", dir.path().join("c.json"));
        c.seed_cache(fixture());
        // Fresh cache → no network call needed even with a bogus URL.
        let v = c.fetch(false).await;
        assert!(v.is_object());
        assert!(v.get("anthropic").is_some());
    }

    #[tokio::test]
    async fn forced_catalogue_refresh_keeps_usable_data_when_http_or_disk_fails() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, "ordinary file").unwrap();
        let cached = json!({"fixture": {"models": {"old": {}}}});
        let fresh = json!({"fixture": {"models": {"fresh": {}}}});
        for (status, payload, expected) in [
            ("200 OK", fresh.to_string(), &fresh),
            ("503 Service Unavailable", fresh.to_string(), &cached),
            ("200 OK", "not JSON".to_string(), &cached),
            ("200 OK", "[]".to_string(), &cached),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut client = ModelsDevClient::new(
                format!("http://{}/api.json", listener.local_addr().unwrap()),
                blocked.join("catalogue.json"),
            );
            client.http = reqwest::Client::builder().no_proxy().build().unwrap();
            client.seed_cache(cached.clone());

            let serve = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut connection = BufReader::new(stream);
                let mut line = String::new();
                connection.read_line(&mut line).await.unwrap();
                assert_eq!(line, "GET /api.json HTTP/1.1\r\n");
                loop {
                    line.clear();
                    assert_ne!(connection.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                connection
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(client.fetch(true), serve)
            })
            .await
            .unwrap();
            assert_eq!(&result, expected, "{status}: {payload}");
            assert_eq!(&client.snapshot(), expected);
        }
        assert_eq!(std::fs::read_to_string(blocked).unwrap(), "ordinary file");
    }

    #[test]
    fn catalogue_search_prefers_the_closest_typo_match_and_honours_a_zero_limit() {
        let dir = tempfile::tempdir().unwrap();
        let client =
            ModelsDevClient::new("http://127.0.0.1:0/api.json", dir.path().join("cache.json"));
        client.seed_cache(fixture());
        let hits = client.search("claude-sonet-4-5", Some("anthropic"), 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].provider, "anthropic");
        assert_eq!(hits[0].model_id, "claude-sonnet-4-5");
        assert!(client
            .search("claude-sonet-4-5", Some("anthropic"), 0)
            .is_empty());
        let under_limit = client.search("claude-sonet-4-5", Some("anthropic"), 5);
        assert!(!under_limit.is_empty());
        assert!(client.search("claude", Some("groq"), 5).is_empty());
        let default_client = ModelsDevClient::default();
        assert_eq!(default_client.base_url, MODELS_DEV_URL);
    }

    #[tokio::test]
    async fn fetch_falls_back_to_disk_when_network_fails() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("c.json");
        // Pre-populate disk.
        cache::save(&cache_path, &fixture()).unwrap();

        let c = ModelsDevClient::new("http://127.0.0.1:1/api.json", cache_path.clone());
        let v = c.fetch(false).await;
        assert!(v.is_object());
        assert!(v.get("anthropic").is_some());
    }

    #[tokio::test]
    async fn fetch_returns_empty_when_everything_fails() {
        let dir = tempfile::tempdir().unwrap();
        let c = ModelsDevClient::new(
            "http://127.0.0.1:1/api.json",
            dir.path().join("missing.json"),
        );
        let v = c.fetch(false).await;
        assert!(v.is_object());
        assert!(v.as_object().unwrap().is_empty());
    }
}

#[cfg(test)]
#[path = "client_cache_tests.rs"]
mod cache_tests;
