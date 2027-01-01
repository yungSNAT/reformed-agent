// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Bounded LRU cache for formatted and sanitized provider tool schemas.
//!
//! Avoids re-serializing and re-sanitizing immutable tool catalogs across
//! multi-turn sessions while guaranteeing immediate invalidation on any tool
//! schema mutation, reordering, addition, removal, or model/endpoint switch
//! without cloning `Vec<ToolSchema>` on cache misses.

use std::collections::hash_map::DefaultHasher;
use std::collections::VecDeque;
use std::hash::Hasher;
use std::sync::{Arc, Mutex, OnceLock};

use hermes_core::{JsonSchema, ToolSchema};
use serde_json::Value;

use super::{is_moonshot_model, sanitize_moonshot_tool_parameters, AnthropicProvider};
use crate::provider_profiles;

const MAX_CACHE_ENTRIES: usize = 16;
const MIX_SEED: u64 = 0x9e37_79b9_7f4a_7c15;
const MIX_MULT: u64 = 0xbf58_476d_1ce4_e5b9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolFormatMode {
    OpenAi { moonshot: bool, native_gemini: bool },
    Anthropic,
}

pub(super) struct CachedTools {
    pub(super) value: Arc<Value>,
    pub(super) json_bytes: Arc<[u8]>,
}

struct ToolSchemaCacheEntry {
    mode: ToolFormatMode,
    digest: (u64, u64),
    cached: Arc<CachedTools>,
}

#[derive(Default)]
struct ToolSchemaCache {
    entries: VecDeque<ToolSchemaCacheEntry>,
}

static TOOL_SCHEMA_CACHE: OnceLock<Mutex<ToolSchemaCache>> = OnceLock::new();

fn global_cache() -> &'static Mutex<ToolSchemaCache> {
    TOOL_SCHEMA_CACHE.get_or_init(|| Mutex::new(ToolSchemaCache::default()))
}

struct DualHasher {
    sip: DefaultHasher,
    mix: u64,
}

impl DualHasher {
    fn new() -> Self {
        Self {
            sip: DefaultHasher::new(),
            mix: MIX_SEED,
        }
    }

    fn write_u8(&mut self, byte: u8) {
        self.sip.write_u8(byte);
        self.mix = (self.mix ^ u64::from(byte))
            .wrapping_mul(MIX_MULT)
            .rotate_left(27);
    }

    fn write_u64(&mut self, value: u64) {
        self.sip.write_u64(value);
        self.mix = (self.mix ^ value).wrapping_mul(MIX_MULT).rotate_left(31);
    }

    fn write_str(&mut self, text: &str) {
        let bytes = text.as_bytes();
        self.write_u64(bytes.len() as u64);
        self.sip.write(bytes);
        let (chunks, remainder) = bytes.as_chunks::<8>();
        for chunk in chunks {
            let word = u64::from_le_bytes(*chunk);
            self.mix = (self.mix ^ word).wrapping_mul(MIX_MULT).rotate_left(29);
        }
        for &byte in remainder {
            self.mix = (self.mix ^ u64::from(byte))
                .wrapping_mul(MIX_MULT)
                .rotate_left(13);
        }
    }

    fn finish(self) -> (u64, u64) {
        let tail = (self.mix ^ (self.mix >> 30)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (self.sip.finish(), tail ^ (tail >> 31))
    }
}

fn hash_json_value(hasher: &mut DualHasher, value: &Value) {
    match value {
        Value::Null => hasher.write_u8(0),
        Value::Bool(flag) => {
            hasher.write_u8(1);
            hasher.write_u8(u8::from(*flag));
        }
        Value::Number(num) => {
            hasher.write_u8(2);
            if let Some(i) = num.as_i64() {
                hasher.write_u8(0);
                hasher.write_u64(i as u64);
            } else if let Some(u) = num.as_u64() {
                hasher.write_u8(1);
                hasher.write_u64(u);
            } else {
                hasher.write_u8(2);
                hasher.write_u64(num.as_f64().unwrap_or(0.0).to_bits());
            }
        }
        Value::String(text) => {
            hasher.write_u8(3);
            hasher.write_str(text);
        }
        Value::Array(items) => {
            hasher.write_u8(4);
            hasher.write_u64(items.len() as u64);
            for item in items {
                hash_json_value(hasher, item);
            }
        }
        Value::Object(map) => {
            hasher.write_u8(5);
            hasher.write_u64(map.len() as u64);
            for (key, val) in map {
                hasher.write_str(key);
                hash_json_value(hasher, val);
            }
        }
    }
}

fn hash_opt_entries<'a, I>(hasher: &mut DualHasher, entries: Option<I>)
where
    I: ExactSizeIterator<Item = (&'a String, &'a Value)>,
{
    match entries {
        None => hasher.write_u8(0),
        Some(iter) => {
            hasher.write_u8(1);
            hasher.write_u64(iter.len() as u64);
            for (key, val) in iter {
                hasher.write_str(key);
                hash_json_value(hasher, val);
            }
        }
    }
}

fn hash_json_schema(hasher: &mut DualHasher, schema: &JsonSchema) {
    match schema.schema_type.as_deref() {
        None => hasher.write_u8(0),
        Some(kind) => {
            hasher.write_u8(1);
            hasher.write_str(kind);
        }
    }
    match schema.additional_properties {
        None => hasher.write_u8(0),
        Some(flag) => {
            hasher.write_u8(1);
            hasher.write_u8(u8::from(flag));
        }
    }
    match schema.required.as_deref() {
        None => hasher.write_u8(0),
        Some(req) => {
            hasher.write_u8(1);
            hasher.write_u64(req.len() as u64);
            for item in req {
                hasher.write_str(item);
            }
        }
    }
    hash_opt_entries(hasher, schema.properties.as_ref().map(|m| m.iter()));
    hash_opt_entries(hasher, schema.defs.as_ref().map(|m| m.iter()));
}

fn digest_tool_schemas(tools: &[ToolSchema]) -> (u64, u64) {
    let mut hasher = DualHasher::new();
    hasher.write_u64(tools.len() as u64);
    for tool in tools {
        hasher.write_str(&tool.name);
        hasher.write_str(&tool.description);
        hash_json_schema(&mut hasher, &tool.parameters);
    }
    hasher.finish()
}

fn build_openai_tools_value(tools: &[ToolSchema], moonshot: bool, native_gemini: bool) -> Value {
    let items = tools
        .iter()
        .map(|tool| {
            let raw_params = serde_json::to_value(&tool.parameters).unwrap_or(Value::Null);
            let mut params = hermes_core::sanitize_tool_parameters(&raw_params);
            if moonshot {
                params = sanitize_moonshot_tool_parameters(&params);
            }
            if native_gemini {
                params = crate::gemini_schema::sanitize_gemini_tool_parameters(&params);
            }
            serde_json::json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": params,
                }
            })
        })
        .collect();
    Value::Array(items)
}

fn build_anthropic_tools_value(tools: &[ToolSchema]) -> Value {
    let items = tools
        .iter()
        .map(|tool| {
            serde_json::json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.parameters,
            })
        })
        .collect();
    Value::Array(items)
}

fn build_cached_tools(mode: ToolFormatMode, tools: &[ToolSchema]) -> Arc<CachedTools> {
    let value = match mode {
        ToolFormatMode::OpenAi {
            moonshot,
            native_gemini,
        } => build_openai_tools_value(tools, moonshot, native_gemini),
        ToolFormatMode::Anthropic => build_anthropic_tools_value(tools),
    };
    let json_bytes: Arc<[u8]> = serde_json::to_vec(&value).unwrap_or_default().into();
    Arc::new(CachedTools {
        value: Arc::new(value),
        json_bytes,
    })
}

impl ToolSchemaCache {
    fn lookup(&mut self, mode: ToolFormatMode, digest: (u64, u64)) -> Option<Arc<CachedTools>> {
        let pos = self
            .entries
            .iter()
            .position(|entry| entry.mode == mode && entry.digest == digest)?;
        if pos > 0 {
            if let Some(entry) = self.entries.remove(pos) {
                self.entries.push_front(entry);
            }
        }
        Some(Arc::clone(&self.entries[0].cached))
    }

    fn insert(
        &mut self,
        mode: ToolFormatMode,
        digest: (u64, u64),
        cached: Arc<CachedTools>,
    ) -> Arc<CachedTools> {
        self.entries
            .retain(|entry| !(entry.mode == mode && entry.digest == digest));
        self.entries.push_front(ToolSchemaCacheEntry {
            mode,
            digest,
            cached: Arc::clone(&cached),
        });
        if self.entries.len() > MAX_CACHE_ENTRIES {
            self.entries.pop_back();
        }
        cached
    }
}

fn cached_tools_for_mode(mode: ToolFormatMode, tools: &[ToolSchema]) -> Arc<CachedTools> {
    let digest = digest_tool_schemas(tools);
    {
        let mut cache = global_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hit) = cache.lookup(mode, digest) {
            return hit;
        }
    }
    let built = build_cached_tools(mode, tools);
    let mut cache = global_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.insert(mode, digest, built)
}

pub(super) fn cached_openai_tools(
    tools: &[ToolSchema],
    moonshot: bool,
    native_gemini: bool,
) -> Arc<CachedTools> {
    cached_tools_for_mode(
        ToolFormatMode::OpenAi {
            moonshot,
            native_gemini,
        },
        tools,
    )
}

pub(super) fn cached_openai_tools_for_model(
    tools: &[ToolSchema],
    effective_model: &str,
    base_url: &str,
) -> Arc<CachedTools> {
    let moonshot = is_moonshot_model(effective_model)
        || AnthropicProvider::is_kimi_coding_endpoint(Some(base_url));
    let native_gemini = provider_profiles::is_native_gemini_base_url(base_url);
    cached_openai_tools(tools, moonshot, native_gemini)
}

pub(super) fn cached_anthropic_tools(tools: &[ToolSchema]) -> Arc<CachedTools> {
    cached_tools_for_mode(ToolFormatMode::Anthropic, tools)
}

/// Serializes `body` to JSON bytes and, when `tools_json` is provided, splices
/// `"tools":<tools_json>` directly into the serialized object without cloning
/// or re-serializing the cached tool schema `Value` tree.
pub(super) fn serialize_body_with_optional_tools(
    body: &Value,
    tools_json: Option<&[u8]>,
) -> Vec<u8> {
    let extra = tools_json.map_or(0, |bytes| bytes.len() + 16);
    let mut buf = Vec::with_capacity(512 + extra);
    let _ = serde_json::to_writer(&mut buf, body);
    if let Some(tools_bytes) = tools_json {
        if buf.last() == Some(&b'}') {
            buf.pop();
            if buf.len() > 1 {
                buf.push(b',');
            }
            buf.extend_from_slice(b"\"tools\":");
            buf.extend_from_slice(tools_bytes);
            buf.push(b'}');
        }
    }
    buf
}
