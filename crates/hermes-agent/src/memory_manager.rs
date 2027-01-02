// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! MemoryManager — orchestrates the built-in memory provider plus external
//! plugin memory providers.
//!
//! Single integration point in the agent loop. Replaces scattered per-backend
//! code with one manager that delegates to registered providers.
//!
//! The built-in provider is always registered first and cannot be removed.
//! Multiple external providers can be registered and run concurrently.
//!
//! Corresponds to Python `agent/memory_manager.py`.

use crate::skill_orchestrator::extract_user_instruction_from_skill_message;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use hermes_core::Message;
use serde_json::Value;

mod fusion;
mod redaction;
mod scrubber;

pub(super) use redaction::redact_memory_text;
use redaction::{redact_memory_value, serialize_and_redact_messages};
pub use scrubber::{build_memory_context_block, sanitize_context, StreamingContextScrubber};

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
use fusion::{
    extract_graph_entities, memory_fusion_top_k, memory_fusion_trace_path, score_memory_candidate,
};
use fusion::{
    fuse_memory_candidates, graph_enrich_candidates, memory_fusion_enabled, memory_graph_depth,
    FusedMemoryCandidate,
};
#[cfg(test)]
use fusion::{memory_fusion_weights, query_terms};

/// Trait for memory providers that can be registered with the MemoryManager.
///
/// This is a higher-level orchestration trait (distinct from `hermes_core::MemoryProvider`
/// which is a low-level key-value store). This trait models the full lifecycle
/// of a memory provider as used by the Python `agent/memory_provider.py` ABC.
pub trait MemoryProviderPlugin: Send + Sync {
    /// Short identifier (e.g. "builtin", "honcho", "hindsight").
    fn name(&self) -> &str;

    /// Static text to include in the system prompt.
    fn system_prompt_block(&self) -> String {
        String::new()
    }

    /// Recall relevant context for the upcoming turn.
    fn prefetch(&self, query: &str, session_id: &str) -> String {
        let _ = (query, session_id);
        String::new()
    }

    /// Queue a background recall for the next turn.
    fn queue_prefetch(&self, query: &str, session_id: &str) {
        let _ = (query, session_id);
    }

    /// Persist a completed turn to the backend.
    fn sync_turn(&self, user_content: &str, assistant_content: &str, session_id: &str) {
        let _ = (user_content, assistant_content, session_id);
    }

    /// Persist a completed turn with the canonical transcript when available.
    ///
    /// Providers that do not need structured tool/message attribution can keep
    /// the text-only implementation through this default bridge.
    fn sync_turn_with_messages(
        &self,
        user_content: &str,
        assistant_content: &str,
        session_id: &str,
        messages: &[Value],
    ) {
        let _ = messages;
        self.sync_turn(user_content, assistant_content, session_id);
    }

    /// Whether this provider reads the structured `messages` slice passed to
    /// transcript hooks by default.
    ///
    /// Defaults to `true` so custom providers receive redacted transcripts
    /// without extra wiring. Providers that ignore `messages` can return
    /// `false` (or override a hook-specific predicate:
    /// `consumes_turn_messages`, `consumes_session_end_messages`,
    /// `consumes_pre_compress_messages`) so `MemoryManager` skips serializing
    /// and redacting full conversation histories when no active provider
    /// inspects them.
    fn consumes_messages(&self) -> bool {
        true
    }

    /// Whether `sync_turn_with_messages` reads its `messages` slice.
    fn consumes_turn_messages(&self) -> bool {
        self.consumes_messages()
    }

    /// Whether `on_session_end` or `prepare_session_end` reads its `messages` slice.
    fn consumes_session_end_messages(&self) -> bool {
        self.consumes_messages()
    }

    /// Whether `on_pre_compress` reads its `messages` slice.
    fn consumes_pre_compress_messages(&self) -> bool {
        self.consumes_messages()
    }

    /// Return tool schemas this provider exposes (OpenAI function calling format).
    fn get_tool_schemas(&self) -> Vec<Value> {
        Vec::new()
    }

    /// Handle a tool call for one of this provider's tools.
    fn handle_tool_call(&self, tool_name: &str, args: &Value) -> String {
        let _ = args;
        serde_json::json!({
            "error": "memory_provider_tool_not_implemented",
            "tool": tool_name,
            "hint": "Override handle_tool_call on MemoryProviderPlugin for this provider."
        })
        .to_string()
    }

    /// Initialize for a session.
    fn initialize(&self, session_id: &str, hermes_home: &str) {
        let _ = (session_id, hermes_home);
    }

    /// Clean shutdown.
    fn shutdown(&self) {}

    // -- Lifecycle hooks --

    fn on_turn_start(&self, turn_number: u32, message: &str) {
        let _ = (turn_number, message);
    }

    fn on_session_end(&self, messages: &[Value]) {
        let _ = messages;
    }

    /// Capture the ending session before the manager can switch providers to another session.
    fn prepare_session_end(&self, messages: &[Value]) -> Option<BoxFuture<'static, ()>> {
        let _ = messages;
        None
    }

    fn on_session_switch(&self, new_session_id: &str, parent_session_id: &str, reset: bool) {
        let _ = (new_session_id, parent_session_id, reset);
    }

    fn on_pre_compress(&self, messages: &[Value]) -> String {
        let _ = messages;
        String::new()
    }

    fn on_memory_write(&self, action: &str, target: &str, content: &str) {
        let _ = (action, target, content);
    }

    /// Extra provider state stored outside HERMES_HOME that should travel with
    /// `hermes backup`. This must be config/env-only: no initialization and no
    /// network calls.
    fn backup_paths(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    // -- Extended lifecycle (Python-equivalent) --

    /// Check if the provider is available and configured.
    fn is_available(&self) -> bool {
        true
    }

    /// Return a JSON schema describing configuration options.
    fn get_config_schema(&self) -> Option<Value> {
        None
    }

    /// Save provider configuration.
    fn save_config(&self, config: &Value) -> Result<(), String> {
        let _ = config;
        Ok(())
    }

    /// Called when the agent delegates a task to a sub-agent.
    fn on_delegation(&self, task: &str, sub_agent_id: &str) {
        let _ = (task, sub_agent_id);
    }
}

/// Status of a single memory provider.
#[derive(Debug, Clone)]
pub struct ProviderStatus {
    pub name: String,
    pub available: bool,
    pub tool_count: usize,
    pub has_config_schema: bool,
}

// ---------------------------------------------------------------------------
// MemoryManager
// ---------------------------------------------------------------------------

/// Orchestrates the built-in provider plus external providers.
///
/// The builtin provider is always first. Failures in one provider never block
/// the others.
pub struct MemoryManager {
    providers: Vec<Arc<dyn MemoryProviderPlugin>>,
    tool_to_provider: HashMap<String, Arc<dyn MemoryProviderPlugin>>,
    session_generation: AtomicU64,
    /// Tracks turns since last memory write for the nudge mechanism.
    turns_since_memory_write: u32,
    /// After this many turns without a memory write, inject a nudge.
    memory_nudge_threshold: u32,
}

impl MemoryManager {
    /// Create a new empty MemoryManager.
    pub fn new() -> Self {
        Self {
            providers: Vec::new(),
            tool_to_provider: HashMap::new(),
            session_generation: AtomicU64::new(0),
            turns_since_memory_write: 0,
            memory_nudge_threshold: 8,
        }
    }

    /// Set the memory nudge threshold (turns without writes before nudging).
    pub fn with_nudge_threshold(mut self, threshold: u32) -> Self {
        self.memory_nudge_threshold = threshold;
        self
    }

    // -- Registration -------------------------------------------------------

    /// Register a memory provider.
    ///
    /// Built-in provider (name `"builtin"`) is always accepted.
    /// External providers are additive and can run concurrently.
    pub fn add_provider(&mut self, provider: Arc<dyn MemoryProviderPlugin>) {
        let provider_name = provider.name();
        let schemas = provider.get_tool_schemas();
        let schema_count = schemas.len();
        // Index tool names → provider for routing
        for schema in schemas {
            if let Some(tool_name) = schema.get("name").and_then(|n| n.as_str()) {
                if !tool_name.is_empty() {
                    if self.tool_to_provider.contains_key(tool_name) {
                        tracing::warn!(
                            "Memory tool name conflict: '{tool_name}' already registered, ignoring from {provider_name}"
                        );
                    } else {
                        self.tool_to_provider
                            .insert(tool_name.to_string(), Arc::clone(&provider));
                    }
                }
            }
        }

        tracing::info!("Memory provider '{provider_name}' registered ({schema_count} tools)");

        self.providers.push(provider);
    }

    /// All registered providers in order.
    pub fn providers(&self) -> &[Arc<dyn MemoryProviderPlugin>] {
        &self.providers
    }

    /// Get a provider by name.
    pub fn get_provider(&self, name: &str) -> Option<&Arc<dyn MemoryProviderPlugin>> {
        self.providers.iter().find(|p| p.name() == name)
    }

    // -- System prompt ------------------------------------------------------

    /// Collect system prompt blocks from all providers.
    pub fn build_system_prompt(&self) -> String {
        let blocks: Vec<String> = self
            .providers
            .iter()
            .filter_map(|p| {
                let block = p.system_prompt_block();
                if block.trim().is_empty() {
                    None
                } else {
                    Some(block)
                }
            })
            .collect();
        blocks.join("\n\n")
    }

    // -- Prefetch / recall --------------------------------------------------

    /// Collect prefetch context from all providers, wrap in memory-context fence.
    pub fn prefetch_all(&self, query: &str, session_id: &str) -> String {
        let Some(clean_query) = extract_user_instruction_from_skill_message(query) else {
            return String::new();
        };
        let query = redact_memory_text(clean_query.as_ref());

        let mut candidates: Vec<FusedMemoryCandidate> = Vec::new();
        for provider in &self.providers {
            let result = provider.prefetch(&query, session_id);
            if result.trim().is_empty() {
                continue;
            }
            candidates.push(FusedMemoryCandidate {
                provider: provider.name().to_string(),
                content: result,
            });
        }

        if memory_graph_depth() > 1 {
            let mut graph = graph_enrich_candidates(&candidates, &query, memory_graph_depth());
            candidates.append(&mut graph);
        }

        if candidates.is_empty() {
            return String::new();
        }

        let parts = if memory_fusion_enabled() {
            fuse_memory_candidates(candidates, &query)
        } else {
            candidates
                .into_iter()
                .map(|entry| entry.content)
                .collect::<Vec<_>>()
        };

        let raw = parts.join("\n\n");
        build_memory_context_block(&raw)
    }

    /// Queue background prefetch on all providers for the next turn.
    pub fn queue_prefetch_all(&self, query: &str, session_id: &str) {
        let Some(clean_query) = extract_user_instruction_from_skill_message(query) else {
            return;
        };
        let query = redact_memory_text(clean_query.as_ref());

        for provider in &self.providers {
            provider.queue_prefetch(&query, session_id);
        }
    }

    // -- Sync ---------------------------------------------------------------

    /// Sync a completed turn to all providers.
    pub fn sync_all(&self, user_content: &str, assistant_content: &str, session_id: &str) {
        self.sync_all_with_messages(user_content, assistant_content, session_id, &[]);
    }

    /// Sync a completed turn to all providers, preserving canonical structured
    /// messages for providers that can ingest tool calls/results natively.
    pub fn sync_all_with_messages(
        &self,
        user_content: &str,
        assistant_content: &str,
        session_id: &str,
        messages: &[Message],
    ) {
        if self.providers.is_empty() {
            return;
        }
        let Some(clean_user_content) = extract_user_instruction_from_skill_message(user_content)
        else {
            return;
        };
        let user_content = redact_memory_text(clean_user_content.as_ref());
        let assistant_content = redact_memory_text(assistant_content);
        let redacted_messages = if !messages.is_empty()
            && self
                .providers
                .iter()
                .any(|provider| provider.consumes_turn_messages())
        {
            serialize_and_redact_messages(messages)
        } else {
            Vec::new()
        };

        for provider in &self.providers {
            let provider_messages: &[Value] = if provider.consumes_turn_messages() {
                &redacted_messages
            } else {
                &[]
            };
            provider.sync_turn_with_messages(
                &user_content,
                &assistant_content,
                session_id,
                provider_messages,
            );
        }
    }

    // -- Tools --------------------------------------------------------------

    /// Collect tool schemas from all providers (deduplicated).
    pub fn get_all_tool_schemas(&self) -> Vec<Value> {
        let mut schemas = Vec::new();
        let mut seen = HashSet::new();
        for provider in &self.providers {
            for schema in provider.get_tool_schemas() {
                if let Some(name) = schema.get("name").and_then(|n| n.as_str()) {
                    if seen.insert(name.to_string()) {
                        schemas.push(schema);
                    }
                }
            }
        }
        schemas
    }

    /// Return set of all tool names across all providers.
    pub fn get_all_tool_names(&self) -> HashSet<String> {
        self.tool_to_provider.keys().cloned().collect()
    }

    /// Check if any provider handles this tool.
    pub fn has_tool(&self, tool_name: &str) -> bool {
        self.tool_to_provider.contains_key(tool_name)
    }

    /// Route a tool call to the correct provider.
    pub fn handle_tool_call(&self, tool_name: &str, args: &Value) -> String {
        match self.tool_to_provider.get(tool_name) {
            Some(provider) => {
                let args = redact_memory_value(args);
                provider.handle_tool_call(tool_name, &args)
            }
            None => {
                serde_json::json!({"error": format!("No memory provider handles tool '{}'", tool_name)})
                    .to_string()
            }
        }
    }

    // -- Lifecycle hooks ----------------------------------------------------

    /// Notify all providers of a new turn.
    pub fn on_turn_start(&mut self, turn_number: u32, message: &str) {
        self.turns_since_memory_write += 1;
        let message = redact_memory_text(message);
        for provider in &self.providers {
            provider.on_turn_start(turn_number, &message);
        }
    }

    /// Notify all providers of session end.
    pub fn on_session_end(&self, messages: &[Value]) {
        if self.providers.is_empty() {
            return;
        }
        let redacted_messages = if !messages.is_empty()
            && self
                .providers
                .iter()
                .any(|provider| provider.consumes_session_end_messages())
        {
            messages.iter().map(redact_memory_value).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        for provider in &self.providers {
            let provider_messages: &[Value] = if provider.consumes_session_end_messages() {
                &redacted_messages
            } else {
                &[]
            };
            provider.on_session_end(provider_messages);
        }
    }

    fn build_session_end_task(
        shared: &Arc<Mutex<Self>>,
        provider: &Arc<dyn MemoryProviderPlugin>,
        provider_messages: Option<Arc<Vec<Value>>>,
        generation: u64,
    ) -> BoxFuture<'static, ()> {
        let prepared_slice: &[Value] = provider_messages.as_deref().map_or(&[], Vec::as_slice);
        provider
            .prepare_session_end(prepared_slice)
            .unwrap_or_else(|| {
                let provider = Arc::clone(provider);
                let shared = Arc::clone(shared);
                Box::pin(async move {
                    let task = tokio::task::spawn_blocking(move || {
                        let _ = shared.lock().ok().map(|manager| {
                            // Legacy hooks read live provider state. Discard a stale
                            // transcript rather than write it under the new session.
                            if manager.session_generation.load(Ordering::Relaxed) == generation {
                                let slice: &[Value] =
                                    provider_messages.as_deref().map_or(&[], Vec::as_slice);
                                provider.on_session_end(slice);
                            } else {
                                let name = provider.name();
                                tracing::warn!(
                                    "Skipped a session-end hook for {name} after its session changed"
                                );
                            }
                        });
                    });
                    if let Err(error) = task.await {
                        tracing::warn!(%error, "Memory provider session-end hook failed");
                    }
                })
            })
    }

    pub(crate) fn session_end_tasks(
        shared: &Arc<Mutex<Self>>,
        messages: &[Message],
    ) -> Vec<BoxFuture<'static, ()>> {
        let Ok(manager) = shared.lock() else {
            return Vec::new();
        };
        if manager.providers.is_empty() {
            return Vec::new();
        }
        let redacted_messages = if !messages.is_empty()
            && manager
                .providers
                .iter()
                .any(|provider| provider.consumes_session_end_messages())
        {
            Some(Arc::new(serialize_and_redact_messages(messages)))
        } else {
            None
        };
        let generation = manager.session_generation.load(Ordering::Relaxed);
        manager
            .providers
            .iter()
            .map(|provider| {
                let provider_messages = if provider.consumes_session_end_messages() {
                    redacted_messages.clone()
                } else {
                    None
                };
                Self::build_session_end_task(shared, provider, provider_messages, generation)
            })
            .collect()
    }

    /// Notify all providers that the active session id changed.
    pub fn on_session_switch(&self, new_session_id: &str, parent_session_id: &str, reset: bool) {
        let new_session_id = new_session_id.trim();
        if new_session_id.is_empty() {
            return;
        }
        self.session_generation.fetch_add(1, Ordering::Relaxed);
        for provider in &self.providers {
            provider.on_session_switch(new_session_id, parent_session_id, reset);
        }
    }

    /// Notify all providers before context compression.
    pub fn on_pre_compress(&self, messages: &[Value]) -> String {
        if self.providers.is_empty() {
            return String::new();
        }
        let redacted_messages = if !messages.is_empty()
            && self
                .providers
                .iter()
                .any(|provider| provider.consumes_pre_compress_messages())
        {
            messages.iter().map(redact_memory_value).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let parts: Vec<String> = self
            .providers
            .iter()
            .filter_map(|p| {
                let provider_messages: &[Value] = if p.consumes_pre_compress_messages() {
                    &redacted_messages
                } else {
                    &[]
                };
                let result = p.on_pre_compress(provider_messages);
                if result.trim().is_empty() {
                    None
                } else {
                    Some(redact_memory_text(&result))
                }
            })
            .collect();
        parts.join("\n\n")
    }

    /// Notify external providers when the built-in memory tool writes.
    pub fn on_memory_write(&mut self, action: &str, target: &str, content: &str) {
        self.turns_since_memory_write = 0;
        let content = redact_memory_text(content);
        for provider in &self.providers {
            if provider.name() == "builtin" {
                continue;
            }
            provider.on_memory_write(action, target, &content);
        }
    }

    // -- Memory nudge -------------------------------------------------------

    /// Check if a memory nudge should be injected.
    ///
    /// Returns a nudge message if the agent hasn't written to memory in
    /// `memory_nudge_threshold` turns, otherwise `None`.
    pub fn maybe_nudge(&self) -> Option<String> {
        if self.memory_nudge_threshold == 0 {
            return None;
        }
        if self.turns_since_memory_write >= self.memory_nudge_threshold {
            Some(
                "[System hint: You haven't saved anything to memory recently. \
                 If the user has shared preferences, corrections, or important \
                 information, consider using the memory tool to persist it.]"
                    .to_string(),
            )
        } else {
            None
        }
    }

    // -- Initialization / shutdown ------------------------------------------

    /// Initialize all providers.
    pub fn initialize_all(&self, session_id: &str, hermes_home: &str) {
        self.session_generation.fetch_add(1, Ordering::Relaxed);
        for provider in &self.providers {
            provider.initialize(session_id, hermes_home);
        }
    }

    /// Shut down all providers (reverse order for clean teardown).
    pub fn shutdown_all(&self) {
        for provider in self.providers.iter().rev() {
            provider.shutdown();
        }
    }

    // -- Extended features (Python equivalents) -----------------------------

    /// Get status of all registered providers.
    pub fn get_provider_status(&self) -> Vec<ProviderStatus> {
        self.providers
            .iter()
            .map(|p| ProviderStatus {
                name: p.name().to_string(),
                available: p.is_available(),
                tool_count: p.get_tool_schemas().len(),
                has_config_schema: p.get_config_schema().is_some(),
            })
            .collect()
    }

    /// Interactive setup flow: check availability, print config schema, etc.
    ///
    /// Returns Ok if at least one provider is available, Err otherwise.
    pub fn setup_interactive(&self) -> Result<(), String> {
        let statuses = self.get_provider_status();
        if statuses.is_empty() {
            return Err("No memory providers registered.".to_string());
        }

        let available_count = statuses.iter().filter(|s| s.available).count();
        if available_count == 0 {
            return Err("No memory providers are currently available.".to_string());
        }

        for status in &statuses {
            tracing::info!(
                "Memory provider '{}': available={}, tools={}",
                status.name,
                status.available,
                status.tool_count,
            );
        }

        Ok(())
    }

    /// Notify all providers of a delegation event.
    pub fn on_delegation(&self, task: &str, sub_agent_id: &str) {
        for provider in &self.providers {
            provider.on_delegation(task, sub_agent_id);
        }
    }
}

impl Default for MemoryManager {
    fn default() -> Self {
        Self::new()
    }
}

include!("memory_manager/tests.rs");

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "memory_manager_coverage_gen.rs"]
mod coverage_gen;

#[cfg(test)]
mod security_tests;

#[cfg(test)]
mod message_sync_tests;

#[cfg(test)]
mod message_sync_e2e_tests;
