// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Holographic memory provider plugin.
//!
//! SQLite-backed structured fact storage with entity resolution, trust scoring,
//! and keyword-based retrieval. Rust port of the Python holographic memory plugin.
//!
//! The Python version uses HRR (Holographic Reduced Representations) with numpy
//! for vector algebra. This Rust port uses keyword/FTS-based retrieval as a
//! simplified but fully functional alternative.

use hermes_core::sync::MutexExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{params_from_iter, Connection, Row};
use serde_json::{json, Value};

use crate::memory_manager::MemoryProviderPlugin;

mod entities;
#[cfg(test)]
mod entities_tests;
mod fts;
#[cfg(test)]
mod fts_tests;

#[cfg(test)]
use entities::extract_entities;
use entities::{
    add_fact_tx, escape_like, increment_retrieval_counts, list_facts_query, record_feedback_tx,
    remove_fact_tx, update_fact_tx, FactUpdate,
};
use fts::{ensure_fts_schema, with_fts_repair};

// ---------------------------------------------------------------------------
// SQLite schema
// ---------------------------------------------------------------------------

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS facts (
    fact_id         INTEGER PRIMARY KEY AUTOINCREMENT,
    content         TEXT NOT NULL UNIQUE,
    category        TEXT DEFAULT 'general',
    tags            TEXT DEFAULT '',
    trust_score     REAL DEFAULT 0.5,
    retrieval_count INTEGER DEFAULT 0,
    helpful_count   INTEGER DEFAULT 0,
    created_at      TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    updated_at      TIMESTAMP DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS entities (
    entity_id   INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL,
    entity_type TEXT DEFAULT 'unknown',
    aliases     TEXT DEFAULT '',
    created_at  TIMESTAMP DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS fact_entities (
    fact_id   INTEGER REFERENCES facts(fact_id),
    entity_id INTEGER REFERENCES entities(entity_id),
    PRIMARY KEY (fact_id, entity_id)
);

CREATE INDEX IF NOT EXISTS idx_facts_trust    ON facts(trust_score DESC);
CREATE INDEX IF NOT EXISTS idx_facts_category ON facts(category);
CREATE INDEX IF NOT EXISTS idx_entities_name  ON entities(name);
CREATE INDEX IF NOT EXISTS idx_entities_name_lower ON entities(LOWER(name));
";

const FTS_STOPWORDS: &[&str] = &[
    "a",
    "about",
    "above",
    "after",
    "again",
    "all",
    "am",
    "an",
    "and",
    "any",
    "are",
    "as",
    "at",
    "be",
    "because",
    "been",
    "before",
    "being",
    "between",
    "both",
    "but",
    "by",
    "can",
    "could",
    "did",
    "do",
    "does",
    "doing",
    "don",
    "down",
    "during",
    "each",
    "few",
    "for",
    "from",
    "further",
    "had",
    "has",
    "have",
    "having",
    "he",
    "her",
    "here",
    "hers",
    "herself",
    "him",
    "himself",
    "his",
    "how",
    "i",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "itself",
    "just",
    "me",
    "more",
    "most",
    "my",
    "myself",
    "no",
    "nor",
    "not",
    "now",
    "of",
    "off",
    "on",
    "once",
    "only",
    "or",
    "other",
    "our",
    "ours",
    "ourselves",
    "out",
    "over",
    "own",
    "same",
    "she",
    "should",
    "so",
    "some",
    "such",
    "than",
    "that",
    "the",
    "their",
    "theirs",
    "them",
    "themselves",
    "then",
    "there",
    "these",
    "they",
    "this",
    "those",
    "through",
    "to",
    "too",
    "under",
    "until",
    "up",
    "very",
    "was",
    "we",
    "were",
    "what",
    "when",
    "where",
    "which",
    "while",
    "who",
    "whom",
    "why",
    "will",
    "with",
    "would",
    "you",
    "your",
    "yours",
    "yourself",
    "yourselves",
];

fn tokenize_query(raw: &str) -> Vec<String> {
    raw.split_whitespace()
        .filter_map(|token| {
            let cleaned = token
                .trim_matches(|c: char| ".,;:!?\"'()[]{}#@<>".contains(c))
                .to_ascii_lowercase();
            (!cleaned.is_empty()).then_some(cleaned)
        })
        .collect()
}

fn sanitize_fts5_query(raw: &str) -> Option<String> {
    let mut terms = Vec::new();
    for token in tokenize_query(raw) {
        let cleaned = token
            .chars()
            .filter(|c| !matches!(c, '"' | '(' | ')' | '*' | '^' | ':' | '-' | '+'))
            .collect::<String>();
        if cleaned.len() < 2 || FTS_STOPWORDS.contains(&cleaned.as_str()) {
            continue;
        }
        terms.push(format!("\"{}\"", cleaned.replace('"', "\"\"")));
    }
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

fn jaccard_similarity(left: &[String], right: &[String]) -> f64 {
    let left: std::collections::HashSet<&str> = left.iter().map(String::as_str).collect();
    let right: std::collections::HashSet<&str> = right.iter().map(String::as_str).collect();
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let intersection = left.intersection(&right).count();
    let union = left.union(&right).count();
    intersection as f64 / union as f64
}

fn row_to_fact(row: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "fact_id": row.get::<_, i64>(0)?,
        "content": row.get::<_, String>(1)?,
        "category": row.get::<_, String>(2)?,
        "tags": row.get::<_, String>(3)?,
        "trust_score": row.get::<_, f64>(4)?,
        "retrieval_count": row.get::<_, i64>(5)?,
        "helpful_count": row.get::<_, i64>(6)?,
        "created_at": row.get::<_, String>(7)?,
        "updated_at": row.get::<_, String>(8)?,
    }))
}

// ---------------------------------------------------------------------------
// Tool schemas
// ---------------------------------------------------------------------------

fn fact_store_schema() -> Value {
    json!({
        "name": "fact_store",
        "description": "Deep structured memory with keyword search and trust scoring.\n\nACTIONS:\n• add — Store a fact.\n• search — Keyword lookup.\n• update — Modify a fact.\n• remove — Delete a fact.\n• list — Browse facts by category/trust.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["add", "search", "update", "remove", "list"]},
                "content": {"type": "string", "description": "Fact content (required for 'add')."},
                "query": {"type": "string", "description": "Search query (for 'search')."},
                "fact_id": {"type": "integer", "description": "Fact ID for update/remove."},
                "category": {"type": "string", "enum": ["user_pref", "project", "tool", "general"]},
                "tags": {"type": "string", "description": "Comma-separated tags."},
                "trust_delta": {"type": "number", "description": "Trust adjustment for 'update'."},
                "min_trust": {"type": "number", "description": "Minimum trust filter (default: 0.3)."},
                "limit": {"type": "integer", "description": "Max results (default: 10)."}
            },
            "required": ["action"]
        }
    })
}

fn fact_feedback_schema() -> Value {
    json!({
        "name": "fact_feedback",
        "description": "Rate a fact after using it. Mark 'helpful' if accurate, 'unhelpful' if outdated.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["helpful", "unhelpful"]},
                "fact_id": {"type": "integer", "description": "The fact ID to rate."}
            },
            "required": ["action", "fact_id"]
        }
    })
}

fn score_and_sort_facts(results: &mut Vec<Value>, query: &str, limit: usize) {
    let query_tokens = tokenize_query(query);
    for fact in results.iter_mut() {
        let mut all_tokens = tokenize_query(fact["content"].as_str().unwrap_or_default());
        all_tokens.extend(tokenize_query(fact["tags"].as_str().unwrap_or_default()));
        let jaccard = jaccard_similarity(&query_tokens, &all_tokens);
        let fts_rank = fact["fts_rank"].as_f64().unwrap_or(0.5);
        let trust = fact["trust_score"].as_f64().unwrap_or(0.0);
        fact["score"] = json!(((0.6 * fts_rank) + (0.4 * jaccard)) * trust);
    }
    results.sort_by(|a, b| {
        let score_ord = b["score"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&a["score"].as_f64().unwrap_or(0.0));
        score_ord.then_with(|| {
            b["trust_score"]
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&a["trust_score"].as_f64().unwrap_or(0.0))
        })
    });
    results.truncate(limit);
}

// ---------------------------------------------------------------------------
// HolographicMemoryPlugin
// ---------------------------------------------------------------------------

/// Holographic memory with structured facts, entity resolution, and trust scoring.
pub struct HolographicMemoryPlugin {
    conn: Mutex<Option<Connection>>,
    fts_enabled: Mutex<bool>,
    db_path: Mutex<Option<PathBuf>>,
    default_trust: f64,
    min_trust: f64,
    session_id: Mutex<String>,
}

impl Default for HolographicMemoryPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl HolographicMemoryPlugin {
    pub fn new() -> Self {
        Self {
            conn: Mutex::new(None),
            fts_enabled: Mutex::new(false),
            db_path: Mutex::new(None),
            default_trust: 0.5,
            min_trust: 0.3,
            session_id: Mutex::new(String::new()),
        }
    }

    fn schema_err(err: rusqlite::Error) -> String {
        format!("Holographic memory schema init failed: {err}")
    }

    fn base_schema_ready(conn: &Connection) -> rusqlite::Result<bool> {
        let objects: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE \
             (type = 'table' AND name IN ('facts', 'entities', 'fact_entities')) \
             OR (type = 'index' AND name IN \
                 ('idx_facts_trust', 'idx_facts_category', 'idx_entities_name', 'idx_entities_name_lower'))",
            [],
            |row| row.get(0),
        )?;
        Ok(objects == 7)
    }

    fn open_connection(db_path: &Path) -> Result<(Connection, bool), String> {
        let conn = Connection::open(db_path)
            .map_err(|e| format!("Failed to open holographic memory DB: {e}"))?;
        if !Self::base_schema_ready(&conn).map_err(Self::schema_err)? {
            let _ = conn.execute_batch("PRAGMA journal_mode=WAL;");
            conn.execute_batch(SCHEMA).map_err(Self::schema_err)?;
        }
        let fts_enabled = match ensure_fts_schema(&conn) {
            Ok(enabled) => enabled,
            Err(e) => {
                tracing::warn!("Holographic memory FTS schema init failed: {}", e);
                false
            }
        };
        Ok((conn, fts_enabled))
    }

    fn has_missing_db(&self, guard: Option<&Connection>) -> bool {
        guard.is_none()
            && self
                .db_path
                .lock_or_recover()
                .as_ref()
                .is_some_and(|path| !path.exists())
    }

    fn ensure_conn_locked<'a>(
        &self,
        guard: &'a mut Option<Connection>,
    ) -> Result<&'a mut Connection, String> {
        match guard {
            Some(conn) => Ok(conn),
            slot => {
                let db_path = self
                    .db_path
                    .lock_or_recover()
                    .clone()
                    .ok_or_else(|| "Not initialized".to_string())?;
                let (conn, fts_enabled) =
                    Self::open_connection(&db_path).inspect_err(|e| tracing::warn!("{e}"))?;
                *self.fts_enabled.lock_or_recover() = fts_enabled;
                Ok(slot.insert(conn))
            }
        }
    }

    #[cfg(test)]
    fn with_conn<R>(&self, f: impl FnOnce(&Connection) -> R) -> Option<R> {
        let mut guard = self.conn.lock().ok()?;
        let conn = self.ensure_conn_locked(&mut guard).ok()?;
        Some(f(conn))
    }

    fn with_existing_conn<R>(&self, f: impl FnOnce(&Connection) -> R) -> Option<R> {
        let mut guard = self.conn.lock().ok()?;
        if self.has_missing_db(guard.as_ref()) {
            return None;
        }
        let conn = self.ensure_conn_locked(&mut guard).ok()?;
        Some(f(conn))
    }

    fn with_conn_mut<R>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut guard = self.conn.lock().map_err(|e| e.to_string())?;
        let conn = self.ensure_conn_locked(&mut guard)?;
        f(conn)
    }

    fn add_fact(&self, content: &str, category: &str, tags: &str) -> Result<i64, String> {
        self.with_conn_mut(|conn| add_fact_tx(conn, content, category, tags, self.default_trust))
    }

    fn search_facts(
        &self,
        query: &str,
        category: Option<&str>,
        min_trust: f64,
        limit: usize,
    ) -> Vec<Value> {
        let Ok(mut guard) = self.conn.lock() else {
            return Vec::new();
        };
        if query.trim().is_empty() || limit == 0 || self.has_missing_db(guard.as_ref()) {
            return Vec::new();
        }
        let Ok(conn) = self.ensure_conn_locked(&mut guard) else {
            return Vec::new();
        };

        let fts_enabled = self.fts_enabled.lock().map(|g| *g).unwrap_or(false);
        let mut results = if fts_enabled {
            with_fts_repair(conn, |conn| {
                self.search_facts_fts(conn, query, category, min_trust, limit * 3)
            })
            .unwrap_or_default()
        } else {
            Vec::new()
        };
        if results.is_empty() {
            results = self.search_facts_like(conn, query, category, min_trust, limit * 3);
        }

        score_and_sort_facts(&mut results, query, limit);
        let ids: Vec<i64> = results
            .iter()
            .filter_map(|r| r["fact_id"].as_i64())
            .collect();
        increment_retrieval_counts(conn, &ids);
        results
    }

    fn search_facts_fts(
        &self,
        conn: &Connection,
        query: &str,
        category: Option<&str>,
        min_trust: f64,
        limit: usize,
    ) -> rusqlite::Result<Vec<Value>> {
        let Some(match_query) = sanitize_fts5_query(query) else {
            return Ok(Vec::new());
        };
        let mut values = vec![
            rusqlite::types::Value::Text(match_query),
            rusqlite::types::Value::Real(min_trust),
        ];
        let category_clause = if let Some(category) = category {
            values.push(rusqlite::types::Value::Text(category.to_string()));
            " AND f.category = ?3"
        } else {
            ""
        };
        values.push(rusqlite::types::Value::Integer(limit as i64));
        let limit_placeholder = values.len();
        let sql = format!(
            "SELECT f.fact_id, f.content, f.category, f.tags, f.trust_score, \
                    f.retrieval_count, f.helpful_count, f.created_at, f.updated_at, \
                    facts_fts.rank \
             FROM facts_fts \
             JOIN facts f ON f.fact_id = facts_fts.rowid \
             WHERE facts_fts MATCH ?1 AND f.trust_score >= ?2{} \
             ORDER BY facts_fts.rank, f.trust_score DESC \
             LIMIT ?{}",
            category_clause, limit_placeholder
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(values.iter()), |row| {
            let mut fact = row_to_fact(row)?;
            let raw_rank = row.get::<_, f64>(9).unwrap_or(0.0).abs();
            fact["fts_rank"] = json!(1.0 / (1.0 + raw_rank));
            Ok(fact)
        })?;
        // Skip a fact whose columns cannot be read, but report a search that failed.
        rows.filter(|row| !matches!(row, Err(e) if e.sqlite_error().is_none()))
            .collect()
    }

    fn search_facts_like(
        &self,
        conn: &Connection,
        query: &str,
        category: Option<&str>,
        min_trust: f64,
        limit: usize,
    ) -> Vec<Value> {
        let mut seen = std::collections::HashSet::new();
        let mut results = Vec::new();
        let mut keywords = tokenize_query(query);
        if keywords.is_empty() {
            keywords.push(query.trim().to_ascii_lowercase());
        }
        for keyword in keywords {
            let pattern = format!("%{}%", escape_like(&keyword));
            let mut values = vec![
                rusqlite::types::Value::Real(min_trust),
                rusqlite::types::Value::Text(pattern),
            ];
            let category_clause = if let Some(category) = category {
                values.push(rusqlite::types::Value::Text(category.to_string()));
                " AND category = ?3"
            } else {
                ""
            };
            values.push(rusqlite::types::Value::Integer(limit as i64));
            let limit_placeholder = values.len();
            let sql = format!(
                "SELECT fact_id, content, category, tags, trust_score, retrieval_count, \
                        helpful_count, created_at, updated_at \
                 FROM facts \
                 WHERE trust_score >= ?1 \
                   AND (LOWER(content) LIKE ?2 ESCAPE '\\' OR LOWER(tags) LIKE ?2 ESCAPE '\\'){} \
                 ORDER BY trust_score DESC \
                 LIMIT ?{}",
                category_clause, limit_placeholder
            );
            let mut stmt = match conn.prepare(&sql) {
                Ok(stmt) => stmt,
                Err(_) => continue,
            };
            for mut row in stmt
                .query_map(params_from_iter(values.iter()), row_to_fact)
                .into_iter()
                .flat_map(|rows| rows.flatten())
            {
                let fact_id = row["fact_id"].as_i64().unwrap_or_default();
                if seen.insert(fact_id) {
                    row["fts_rank"] = json!(0.25);
                    results.push(row);
                }
            }
        }
        results
    }

    fn record_feedback(&self, fact_id: i64, helpful: bool) -> Result<Value, String> {
        self.with_conn_mut(|conn| record_feedback_tx(conn, fact_id, helpful))
    }

    fn fact_count(&self) -> i64 {
        self.with_existing_conn(|conn| {
            conn.query_row("SELECT COUNT(*) FROM facts", [], |row| row.get::<_, i64>(0))
                .unwrap_or(0)
        })
        .unwrap_or(0)
    }
}

// ---------------------------------------------------------------------------
// MemoryProviderPlugin implementation
// ---------------------------------------------------------------------------

impl MemoryProviderPlugin for HolographicMemoryPlugin {
    fn name(&self) -> &str {
        "holographic"
    }

    fn consumes_messages(&self) -> bool {
        false
    }

    fn is_available(&self) -> bool {
        true
    }

    fn initialize(&self, session_id: &str, hermes_home: &str) {
        let db_path = PathBuf::from(hermes_home).join("memory_store.db");
        if let Some(parent) = db_path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                tracing::warn!("Failed to create holographic memory dir: {}", e);
                return;
            }
        }
        {
            let mut conn = self.conn.lock_or_recover();
            *conn = None;
            *self.fts_enabled.lock_or_recover() = false;
            *self.db_path.lock_or_recover() = Some(db_path);
            *self.session_id.lock_or_recover() = session_id.to_string();
        }
        tracing::info!(
            "Holographic memory plugin initialized for session {}",
            session_id
        );
    }

    fn system_prompt_block(&self) -> String {
        let total = self.fact_count();
        if total == 0 {
            "# Holographic Memory\n\
             Active. Empty fact store — proactively add facts the user would expect you to remember.\n\
             Use fact_store(action='add') to store durable structured facts.\n\
             Use fact_feedback to rate facts after using them."
                .to_string()
        } else {
            format!(
                "# Holographic Memory\n\
                 Active. {} facts stored with entity resolution and trust scoring.\n\
                 Use fact_store to search or add facts.\n\
                 Use fact_feedback to rate facts after using them.",
                total
            )
        }
    }

    fn prefetch(&self, query: &str, _session_id: &str) -> String {
        if query.trim().is_empty() {
            return String::new();
        }
        let results = self.search_facts(query, None, self.min_trust, 5);
        if results.is_empty() {
            return String::new();
        }
        let mut lines = Vec::new();
        for r in &results {
            let trust = r["trust_score"].as_f64().unwrap_or(0.0);
            let content = r["content"].as_str().unwrap_or("");
            lines.push(format!("- [{:.1}] {}", trust, content));
        }
        format!("## Holographic Memory\n{}", lines.join("\n"))
    }

    fn sync_turn(&self, _user_content: &str, _assistant_content: &str, _session_id: &str) {
        // Holographic memory stores explicit facts via tools, not auto-sync
    }

    fn get_tool_schemas(&self) -> Vec<Value> {
        vec![fact_store_schema(), fact_feedback_schema()]
    }

    fn handle_tool_call(&self, tool_name: &str, args: &Value) -> String {
        match tool_name {
            "fact_store" => self.handle_fact_store(args),
            "fact_feedback" => self.handle_fact_feedback(args),
            _ => json!({"error": format!("Unknown tool: {}", tool_name)}).to_string(),
        }
    }

    fn on_session_end(&self, _messages: &[Value]) {
        tracing::debug!("Holographic memory session end");
    }

    fn on_memory_write(&self, action: &str, target: &str, content: &str) {
        if action == "add" && !content.is_empty() {
            let category = if target == "user" {
                "user_pref"
            } else {
                "general"
            };
            let _ = self.add_fact(content, category, "");
        }
    }

    fn shutdown(&self) {
        {
            let mut conn = self.conn.lock_or_recover();
            *conn = None;
            *self.db_path.lock_or_recover() = None;
            *self.fts_enabled.lock_or_recover() = false;
        }
        tracing::debug!("Holographic memory plugin shutdown");
    }

    fn get_config_schema(&self) -> Option<Value> {
        Some(json!([
            {"key": "db_path", "description": "SQLite database path"},
            {"key": "default_trust", "description": "Default trust score for new facts", "default": "0.5"},
            {"key": "min_trust_threshold", "description": "Minimum trust for search results", "default": "0.3"}
        ]))
    }

    fn save_config(&self, _config: &Value) -> Result<(), String> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tool handler implementations
// ---------------------------------------------------------------------------

impl HolographicMemoryPlugin {
    fn required_str<'a>(args: &'a Value, field: &str) -> Result<&'a str, String> {
        args.get(field)
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("Missing required argument: {field}"))
    }

    fn required_i64(args: &Value, field: &str) -> Result<i64, String> {
        args.get(field)
            .and_then(|v| v.as_i64())
            .ok_or_else(|| format!("Missing required argument: {field}"))
    }

    fn json_result(res: Result<Value, String>) -> String {
        match res {
            Ok(val) => val.to_string(),
            Err(e) => json!({"error": e}).to_string(),
        }
    }

    fn handle_fact_store(&self, args: &Value) -> String {
        let result = Self::required_str(args, "action").and_then(|action| match action {
            "add" => self.handle_fact_add(args),
            "search" => self.handle_fact_search(args),
            "update" => self.handle_fact_update(args),
            "remove" => self.handle_fact_remove(args),
            "list" => self.handle_fact_list(args),
            _ => Err(format!("Unknown action: {action}")),
        });
        Self::json_result(result)
    }

    fn handle_fact_add(&self, args: &Value) -> Result<Value, String> {
        let content = Self::required_str(args, "content")?;
        let category = args
            .get("category")
            .and_then(|c| c.as_str())
            .unwrap_or("general");
        let tags = args.get("tags").and_then(|t| t.as_str()).unwrap_or("");
        let id = self.add_fact(content, category, tags)?;
        Ok(json!({"fact_id": id, "status": "added"}))
    }

    fn handle_fact_search(&self, args: &Value) -> Result<Value, String> {
        let query = Self::required_str(args, "query")?;
        let category = args.get("category").and_then(|c| c.as_str());
        let min_trust = args
            .get("min_trust")
            .and_then(|m| m.as_f64())
            .unwrap_or(self.min_trust);
        let limit = args.get("limit").and_then(|l| l.as_u64()).unwrap_or(10) as usize;
        let results = self.search_facts(query, category, min_trust, limit);
        Ok(json!({"results": results, "count": results.len()}))
    }

    fn handle_fact_update(&self, args: &Value) -> Result<Value, String> {
        let fact_id = Self::required_i64(args, "fact_id")?;
        let update = FactUpdate {
            content: args.get("content").and_then(|c| c.as_str()),
            tags: args.get("tags").and_then(|t| t.as_str()),
            category: args.get("category").and_then(|c| c.as_str()),
            trust_delta: args.get("trust_delta").and_then(|d| d.as_f64()),
        };
        let updated = self.with_conn_mut(|conn| update_fact_tx(conn, fact_id, &update))?;
        Ok(json!({"updated": updated}))
    }

    fn handle_fact_remove(&self, args: &Value) -> Result<Value, String> {
        let fact_id = Self::required_i64(args, "fact_id")?;
        let removed = self.with_conn_mut(|conn| remove_fact_tx(conn, fact_id))?;
        Ok(json!({"removed": removed}))
    }

    fn handle_fact_list(&self, args: &Value) -> Result<Value, String> {
        let category = args.get("category").and_then(|c| c.as_str());
        let min_trust = args
            .get("min_trust")
            .and_then(|m| m.as_f64())
            .unwrap_or(0.0);
        let limit = args.get("limit").and_then(|l| l.as_u64()).unwrap_or(10) as i64;
        let mut guard = self.conn.lock().map_err(|e| e.to_string())?;
        let facts = if self.has_missing_db(guard.as_ref()) {
            Vec::new()
        } else {
            let conn = self.ensure_conn_locked(&mut guard)?;
            list_facts_query(conn, category, min_trust, limit)?
        };
        Ok(json!({"facts": facts, "count": facts.len()}))
    }

    fn handle_fact_feedback(&self, args: &Value) -> String {
        let action = match args.get("action").and_then(|a| a.as_str()) {
            Some(a) => a,
            None => return json!({"error": "Missing required argument: action"}).to_string(),
        };
        let fact_id = match args.get("fact_id").and_then(|f| f.as_i64()) {
            Some(id) => id,
            None => return json!({"error": "Missing required argument: fact_id"}).to_string(),
        };
        let helpful = action == "helpful";
        match self.record_feedback(fact_id, helpful) {
            Ok(result) => result.to_string(),
            Err(e) => json!({"error": e}).to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_plugin_name() {
        let plugin = HolographicMemoryPlugin::new();
        assert_eq!(plugin.name(), "holographic");
    }

    #[test]
    fn test_plugin_is_available() {
        let plugin = HolographicMemoryPlugin::new();
        assert!(plugin.is_available());
    }

    #[test]
    fn test_tool_schemas() {
        let plugin = HolographicMemoryPlugin::new();
        let schemas = plugin.get_tool_schemas();
        assert_eq!(schemas.len(), 2);
        let names: Vec<&str> = schemas
            .iter()
            .filter_map(|s| s.get("name").and_then(|n| n.as_str()))
            .collect();
        assert!(names.contains(&"fact_store"));
        assert!(names.contains(&"fact_feedback"));
    }

    #[test]
    fn test_initialize_and_add_fact() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin = HolographicMemoryPlugin::new();
        plugin.initialize("test-session", tmp.path().to_str().unwrap());

        let result = plugin.add_fact("User prefers dark mode", "user_pref", "ui,theme");
        assert!(result.is_ok());
        let fact_id = result.unwrap();
        assert!(fact_id > 0);

        assert_eq!(plugin.fact_count(), 1);
    }

    #[test]
    fn test_search_facts() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin = HolographicMemoryPlugin::new();
        plugin.initialize("test-session", tmp.path().to_str().unwrap());

        let _ = plugin.add_fact("User prefers dark mode", "user_pref", "ui");
        let _ = plugin.add_fact("Project uses Rust", "project", "tech");

        let results = plugin.search_facts("dark mode", None, 0.0, 10);
        assert!(!results.is_empty());
        assert!(results[0]["content"]
            .as_str()
            .unwrap()
            .contains("dark mode"));
    }

    #[test]
    fn test_search_facts_sanitizes_natural_language_fts_query() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin = HolographicMemoryPlugin::new();
        plugin.initialize("test-session", tmp.path().to_str().unwrap());

        let _ = plugin.add_fact(
            "Deployment rollback failed because the gateway token cache was stale",
            "project",
            "deploy,rollback",
        );

        let results = plugin.search_facts(
            "what happened with the deployment rollback?",
            Some("project"),
            0.0,
            10,
        );

        assert_eq!(results.len(), 1);
        assert!(results[0]["content"]
            .as_str()
            .unwrap()
            .contains("Deployment rollback"));
        assert!(results[0]["score"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn test_search_facts_handles_fts_special_characters_with_like_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin = HolographicMemoryPlugin::new();
        plugin.initialize("test-session", tmp.path().to_str().unwrap());

        let _ = plugin.add_fact(
            "C++ build notes mention foo-bar and simulate.p2.test.ts",
            "project",
            "c++,foo-bar,simulate.p2.test.ts",
        );

        let results = plugin.search_facts("C++ foo-bar simulate.p2.test.ts", None, 0.0, 10);

        assert_eq!(results.len(), 1);
        assert!(results[0]["content"]
            .as_str()
            .unwrap()
            .contains("C++ build"));
    }

    #[test]
    fn test_search_facts_honors_category_filter() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin = HolographicMemoryPlugin::new();
        plugin.initialize("test-session", tmp.path().to_str().unwrap());

        let _ = plugin.add_fact("Rust gateway deploy note", "project", "gateway");
        let _ = plugin.add_fact("Rust personal preference note", "user_pref", "gateway");

        let results = plugin.search_facts("Rust gateway", Some("user_pref"), 0.0, 10);

        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["category"].as_str(), Some("user_pref"));
    }

    #[test]
    fn test_fact_store_search_uses_sanitized_search_path() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin = HolographicMemoryPlugin::new();
        plugin.initialize("test-session", tmp.path().to_str().unwrap());

        let _ = plugin.handle_tool_call(
            "fact_store",
            &json!({
                "action": "add",
                "content": "Natural recall should find the allocator regression",
                "category": "project",
                "tags": "allocator,regression"
            }),
        );
        let output = plugin.handle_tool_call(
            "fact_store",
            &json!({
                "action": "search",
                "query": "can you recall the allocator regression?",
                "category": "project"
            }),
        );
        let parsed: Value = serde_json::from_str(&output).unwrap();

        assert_eq!(parsed["count"].as_u64(), Some(1));
        assert!(parsed["results"][0]["content"]
            .as_str()
            .unwrap()
            .contains("allocator regression"));
    }

    #[test]
    fn test_fact_feedback() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin = HolographicMemoryPlugin::new();
        plugin.initialize("test-session", tmp.path().to_str().unwrap());

        let fact_id = plugin.add_fact("Test fact", "general", "").unwrap();
        let result = plugin.record_feedback(fact_id, true).unwrap();
        assert!(result["new_trust"].as_f64().unwrap() > 0.5);
    }

    #[test]
    fn test_extract_entities() {
        let entities = extract_entities("John Doe works at Acme Corp using 'Python'");
        assert!(entities.contains(&"John Doe".to_string()));
        assert!(entities.contains(&"Acme Corp".to_string()));
        assert!(entities.contains(&"Python".to_string()));
    }

    #[test]
    fn test_deduplicate_facts() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin = HolographicMemoryPlugin::new();
        plugin.initialize("test-session", tmp.path().to_str().unwrap());

        let id1 = plugin.add_fact("Same fact", "general", "").unwrap();
        let id2 = plugin.add_fact("Same fact", "general", "").unwrap();
        assert_eq!(id1, id2);
        assert_eq!(plugin.fact_count(), 1);
    }

    #[test]
    fn test_shutdown_drops_sqlite_connection() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin = HolographicMemoryPlugin::new();
        plugin.initialize("test-session", tmp.path().to_str().unwrap());
        assert!(plugin.with_conn(|conn| conn.is_autocommit()).is_some());

        plugin.shutdown();

        assert!(plugin.with_conn(|conn| conn.is_autocommit()).is_none());
        assert_eq!(plugin.fact_count(), 0);
    }

    #[test]
    fn test_classify_fts_init_result_handles_missing_fts5_module() {
        let missing = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(1),
            Some("no such module: fts5".to_string()),
        );
        assert_eq!(fts::classify_fts_init_result(Err(missing)), Ok(false));
    }

    #[test]
    fn test_initialize_defers_db_open_until_first_write() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("memory_store.db");
        let plugin = HolographicMemoryPlugin::new();
        plugin.initialize("lazy-session", tmp.path().to_str().unwrap());

        assert!(!db_path.exists());
        assert!(plugin.conn.lock().unwrap().is_none());
        assert!(plugin.system_prompt_block().contains("Empty fact store"));
        assert_eq!(plugin.fact_count(), 0);
        assert!(plugin.prefetch("rust", "lazy-session").is_empty());
        assert_eq!(
            plugin.handle_fact_list(&json!({})),
            Ok(json!({"facts": [], "count": 0}))
        );
        assert!(!db_path.exists());

        plugin
            .add_fact("Lazy open fact", "project", "lazy")
            .unwrap();
        assert!(db_path.is_file());
        assert_eq!(plugin.fact_count(), 1);
    }

    #[test]
    fn test_warm_reopen_skips_ddl_and_recreation_reinitializes() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_str().unwrap();
        let db_path = tmp.path().join("memory_store.db");

        let first = HolographicMemoryPlugin::new();
        first.initialize("s1", home);
        first
            .add_fact("Persisted across turns", "project", "warm")
            .unwrap();
        let v1 = first
            .with_conn(|c| {
                c.query_row("PRAGMA schema_version", [], |r| r.get::<_, i64>(0))
                    .unwrap()
            })
            .unwrap();
        drop(first);

        let warm = HolographicMemoryPlugin::new();
        warm.initialize("s2", home);
        assert!(warm.conn.lock().unwrap().is_none());
        assert_eq!(warm.fact_count(), 1);
        assert_eq!(warm.search_facts("Persisted", None, 0.0, 5).len(), 1);
        let v2 = warm
            .with_conn(|c| {
                c.query_row("PRAGMA schema_version", [], |r| r.get::<_, i64>(0))
                    .unwrap()
            })
            .unwrap();
        assert_eq!(v1, v2);
        drop(warm);

        std::fs::remove_file(&db_path).unwrap();
        let _ = std::fs::remove_file(tmp.path().join("memory_store.db-wal"));
        let _ = std::fs::remove_file(tmp.path().join("memory_store.db-shm"));

        let recreated = HolographicMemoryPlugin::new();
        recreated.initialize("s3", home);
        recreated
            .add_fact("Recreated store fact", "project", "fresh")
            .unwrap();
        assert_eq!(recreated.fact_count(), 1);
        assert!(recreated.search_facts("Persisted", None, 0.0, 5).is_empty());
        assert_eq!(recreated.search_facts("Recreated", None, 0.0, 5).len(), 1);
    }

    #[test]
    fn test_failed_open_reports_its_error_and_is_retried() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("memory_store.db");
        std::fs::create_dir(&db_path).unwrap();
        let plugin = HolographicMemoryPlugin::new();
        plugin.initialize("dir-session", tmp.path().to_str().unwrap());

        for _ in 0..2 {
            let err = plugin.add_fact("Blocked", "general", "").unwrap_err();
            assert!(err.contains("Failed to open holographic memory DB"));
        }
        std::fs::remove_dir(&db_path).unwrap();
        plugin.add_fact("Unblocked", "general", "").unwrap();
        assert_eq!(plugin.fact_count(), 1);
    }

    #[test]
    fn test_base_schema_ready_detects_missing_object() {
        let conn = Connection::open_in_memory().unwrap();
        assert!(!HolographicMemoryPlugin::base_schema_ready(&conn).unwrap());
        conn.execute_batch(SCHEMA).unwrap();
        assert!(HolographicMemoryPlugin::base_schema_ready(&conn).unwrap());
        conn.execute("DROP INDEX idx_facts_trust", []).unwrap();
        assert!(!HolographicMemoryPlugin::base_schema_ready(&conn).unwrap());
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "holographic_coverage_gen.rs"]
mod coverage_gen;
