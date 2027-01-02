// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use regex::Regex;

use crate::errors::AgentError;
use crate::sync::MutexExt;
use crate::types::{FunctionCall, ToolCall};

// ---------------------------------------------------------------------------
// ToolCallParser trait
// ---------------------------------------------------------------------------

/// Trait for extensible tool call parsers.
pub trait ToolCallParser: Send + Sync {
    /// Parse tool calls from raw LLM text content.
    fn parse(&self, content: &str) -> Result<Vec<ToolCall>, AgentError>;

    /// Clone this parser into a boxed value.
    fn clone_box(&self) -> Box<dyn ToolCallParser>;
}

// ---------------------------------------------------------------------------
// Hermes XML parser implementation
// ---------------------------------------------------------------------------

/// The default Hermes-format tool call parser.
///
/// Parses `<function_calls>` XML blocks containing `<invoke>` and
/// `<parameter>` elements.
#[derive(Clone)]
pub struct HermesToolCallParser;

static CALL_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

static FUNC_CALLS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<function_calls>(.*?)</function_calls>").unwrap());
static INVOKE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?s)<invoke\s+name="([^"]+)">(.*?)</invoke>"#).unwrap());
static PARAM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"<parameter\s+name="([^"]+)">"#).unwrap());
static TOOL_CALL_ATTR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<tool_call\s+name=['"]([^'"]+)['"]\s*>(.*?)</tool_call>"#).unwrap()
});
static ARGUMENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"<argument\s+name=['"]([^'"]+)['"]\s*>"#).unwrap());
static ARGUMENTS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?s)<arguments>\s*(.*?)\s*</arguments>"#).unwrap());
static TOOL_USE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?s)<tool_use>\s*(.*?)\s*</tool_use>"#).unwrap());
static TOOL_USE_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?s)<name>\s*([^<]+?)\s*</name>"#).unwrap());
static BARE_TOOL_CALL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<tool_call>\s*(.*?)\s*</tool_call>").unwrap());
static FENCED_TOOL_CALL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```tool_call\s*\n(.*?)\n```").unwrap());

fn next_call_id() -> String {
    let id = CALL_ID_COUNTER
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1);
    format!("call_{id}")
}

fn make_tool_call(name: String, arguments: String) -> ToolCall {
    ToolCall {
        id: next_call_id(),
        function: FunctionCall { name, arguments },
        extra_content: None,
    }
}

fn tool_calls_from_json_value(value: &serde_json::Value) -> Vec<ToolCall> {
    fn parse_one(obj: &serde_json::Map<String, serde_json::Value>) -> Option<ToolCall> {
        let name = obj.get("name")?.as_str()?.trim();
        if name.is_empty() {
            return None;
        }
        let arguments = obj
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()))
            .to_string();
        Some(make_tool_call(name.to_string(), arguments))
    }

    match value {
        serde_json::Value::Object(map) => parse_one(map).into_iter().collect(),
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_object().and_then(parse_one))
            .collect(),
        _ => Vec::new(),
    }
}

fn extract_json_string_value_from_key(raw: &str, key_idx: usize) -> Option<String> {
    let after_key = raw.get(key_idx..)?;
    let colon_rel = after_key.find(':')?;
    let mut i = key_idx + colon_rel + 1;
    let bytes = raw.as_bytes();
    while i < raw.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= raw.len() || bytes[i] != b'"' {
        return None;
    }
    i += 1;
    let start = i;
    let mut escaped = false;
    while i < raw.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'"' {
            return Some(raw[start..i].to_string());
        }
        i += 1;
    }
    None
}

fn find_balanced_json_object_bounds(raw: &str, open_idx: usize) -> Option<(usize, usize)> {
    let bytes = raw.as_bytes();
    if open_idx >= raw.len() || bytes[open_idx] != b'{' {
        return None;
    }
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, ch) in raw[open_idx..].char_indices() {
        let abs = open_idx + idx;
        if in_string {
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth = depth.saturating_add(1),
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some((open_idx, abs + ch.len_utf8()));
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_loose_json_tool_calls(raw: &str) -> Vec<ToolCall> {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) {
        let strict = tool_calls_from_json_value(&value);
        if !strict.is_empty() {
            return strict;
        }
    }

    let mut calls = Vec::new();
    let mut cursor = 0usize;
    while cursor < raw.len() {
        let Some(name_rel) = raw[cursor..].find("\"name\"") else {
            break;
        };
        let name_key_idx = cursor + name_rel;
        let Some(name) = extract_json_string_value_from_key(raw, name_key_idx) else {
            cursor = name_key_idx + 6;
            continue;
        };
        let Some(args_key_rel) = raw[name_key_idx..].find("\"arguments\"") else {
            cursor = name_key_idx + 6;
            continue;
        };
        let args_key_idx = name_key_idx + args_key_rel;
        let Some(open_rel) = raw[args_key_idx..].find('{') else {
            cursor = args_key_idx + 11;
            continue;
        };
        let open_idx = args_key_idx + open_rel;
        let Some((_, end_idx)) = find_balanced_json_object_bounds(raw, open_idx) else {
            cursor = open_idx + 1;
            continue;
        };
        let args_slice = &raw[open_idx..end_idx];
        let arguments = serde_json::from_str::<serde_json::Value>(args_slice)
            .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new()))
            .to_string();
        calls.push(make_tool_call(name, arguments));
        cursor = end_idx;
    }
    calls
}

/// The value of each element in `block` that starts with a match of `open`, by name.
///
/// A value runs to the last `close` before the next element, so text that itself holds a closing
/// tag stays whole. An element that is never closed is left out.
fn named_arguments(
    block: &str,
    open: &Regex,
    close: &str,
) -> serde_json::Map<String, serde_json::Value> {
    let elements: Vec<_> = open.captures_iter(block).collect();
    let mut args = serde_json::Map::new();
    for (i, element) in elements.iter().enumerate() {
        let start = element.get(0).unwrap().end();
        let next = elements.get(i + 1).and_then(|next| next.get(0));
        let value = &block[start..next.map_or(block.len(), |next| next.start())];
        if let Some(end) = value.rfind(close) {
            args.insert(element[1].to_string(), argument_value(&value[..end]));
        }
    }
    args
}

/// `raw` as JSON, or as text when it is not JSON. Text on several lines, such as a file, keeps
/// its indentation and last line break; only the line breaks that set it apart from its tags go.
fn argument_value(raw: &str) -> serde_json::Value {
    let trimmed = raw.trim();
    serde_json::from_str(trimmed).unwrap_or_else(|_| {
        let text = match raw.strip_prefix('\n') {
            _ if !trimmed.contains('\n') => trimmed,
            Some(text) => text.strip_suffix('\n').unwrap_or(text),
            None => raw,
        };
        text.into()
    })
}

#[derive(Clone, Copy, Default)]
struct TagPresence {
    function_calls: bool,
    tool_call: bool,
    tool_use: bool,
    fenced: bool,
}

impl TagPresence {
    fn scan(content: &str) -> Self {
        let fenced = content.contains("```tool_call");
        if !content.as_bytes().contains(&b'<') {
            return Self {
                fenced,
                ..Self::default()
            };
        }
        Self {
            function_calls: content.contains("<function_calls>"),
            tool_call: content.contains("<tool_call"),
            tool_use: content.contains("<tool_use>"),
            fenced,
        }
    }

    fn any(self) -> bool {
        self.function_calls || self.tool_call || self.tool_use || self.fenced
    }
}

fn parse_arguments_tag(block: &str) -> Option<serde_json::Value> {
    let raw = ARGUMENTS_RE.captures(block)?.get(1)?.as_str().trim();
    let parsed =
        serde_json::from_str(raw).unwrap_or_else(|_| serde_json::Value::String(raw.to_string()));
    if let serde_json::Value::Object(map) = parsed {
        Some(serde_json::Value::Object(map))
    } else {
        let mut fallback = serde_json::Map::new();
        fallback.insert("value".to_string(), parsed);
        Some(serde_json::Value::Object(fallback))
    }
}

fn parse_function_calls_xml(content: &str) -> Vec<ToolCall> {
    let mut calls = Vec::new();
    for fc_caps in FUNC_CALLS_RE.captures_iter(content) {
        let block = fc_caps.get(1).unwrap().as_str();
        for inv_caps in INVOKE_RE.captures_iter(block) {
            let name = inv_caps.get(1).unwrap().as_str().to_string();
            let args =
                named_arguments(inv_caps.get(2).unwrap().as_str(), &PARAM_RE, "</parameter>");
            calls.push(make_tool_call(
                name,
                serde_json::Value::Object(args).to_string(),
            ));
        }
    }
    calls
}

fn parse_named_tool_call_xml(content: &str) -> Vec<ToolCall> {
    let mut calls = Vec::new();
    for call_caps in TOOL_CALL_ATTR_RE.captures_iter(content) {
        let name = call_caps.get(1).unwrap().as_str().to_string();
        let args_block = call_caps.get(2).unwrap().as_str();
        let arguments = parse_arguments_tag(args_block).unwrap_or_else(|| {
            serde_json::Value::Object(named_arguments(args_block, &ARGUMENT_RE, "</argument>"))
        });
        calls.push(make_tool_call(name, arguments.to_string()));
    }
    calls
}

fn parse_tool_use_xml(content: &str) -> Vec<ToolCall> {
    let mut calls = Vec::new();
    for use_caps in TOOL_USE_RE.captures_iter(content) {
        let block = use_caps.get(1).unwrap().as_str();
        let Some(name_caps) = TOOL_USE_NAME_RE.captures(block) else {
            continue;
        };
        let name = name_caps.get(1).unwrap().as_str().trim().to_string();
        if name.is_empty() {
            continue;
        }
        let arguments = parse_arguments_tag(block)
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
        calls.push(make_tool_call(name, arguments.to_string()));
    }
    calls
}

fn parse_bare_tool_call_xml(content: &str) -> Vec<ToolCall> {
    let mut calls = Vec::new();
    for call_caps in BARE_TOOL_CALL_RE.captures_iter(content) {
        let payload = call_caps.get(1).unwrap().as_str().trim();
        calls.extend(parse_loose_json_tool_calls(payload));
    }
    calls
}

fn parse_fenced_tool_calls(content: &str) -> Result<Vec<ToolCall>, AgentError> {
    let mut calls = Vec::new();
    for caps in FENCED_TOOL_CALL_RE.captures_iter(content) {
        let raw = caps.get(1).unwrap().as_str().trim();
        let parsed: serde_json::Value = serde_json::from_str(raw).map_err(|e| {
            AgentError::InvalidToolCall(format!("Invalid JSON in tool_call block: {}", e))
        })?;
        let mut parsed_calls = tool_calls_from_json_value(&parsed);
        if parsed_calls.is_empty() {
            return Err(AgentError::InvalidToolCall(
                "Missing 'name' field in tool_call block".to_string(),
            ));
        }
        calls.append(&mut parsed_calls);
    }
    Ok(calls)
}

fn parse_with_tags(content: &str, tags: TagPresence) -> Result<Vec<ToolCall>, AgentError> {
    if tags.function_calls {
        let calls = parse_function_calls_xml(content);
        if !calls.is_empty() {
            return Ok(calls);
        }
    }
    if tags.tool_call {
        let calls = parse_named_tool_call_xml(content);
        if !calls.is_empty() {
            return Ok(calls);
        }
    }
    if tags.tool_use {
        let calls = parse_tool_use_xml(content);
        if !calls.is_empty() {
            return Ok(calls);
        }
    }
    if tags.tool_call && content.contains("<tool_call>") {
        let calls = parse_bare_tool_call_xml(content);
        if !calls.is_empty() {
            return Ok(calls);
        }
    }
    if tags.fenced {
        return parse_fenced_tool_calls(content);
    }
    Ok(Vec::new())
}

impl ToolCallParser for HermesToolCallParser {
    fn parse(&self, content: &str) -> Result<Vec<ToolCall>, AgentError> {
        let tags = TagPresence::scan(content);
        if !tags.any() {
            return Ok(Vec::new());
        }
        parse_with_tags(content, tags)
    }

    fn clone_box(&self) -> Box<dyn ToolCallParser> {
        Box::new(self.clone())
    }
}

// ---------------------------------------------------------------------------
// Public parsing functions
// ---------------------------------------------------------------------------

/// Parse all tool calls from LLM text content using the default Hermes parser.
pub fn parse_tool_calls(content: &str) -> Result<Vec<ToolCall>, AgentError> {
    let parser = HermesToolCallParser;
    parser.parse(content)
}

fn strip_blocks<'a>(cur: Cow<'a, str>, needle: &str, regex: &Regex) -> Cow<'a, str> {
    if !cur.contains(needle) {
        return cur;
    }
    match regex.replace_all(&cur, "") {
        Cow::Borrowed(_) => cur,
        Cow::Owned(replaced) => Cow::Owned(replaced),
    }
}

/// Separate plain text from tool calls in LLM output content.
///
/// Returns a tuple of (plain_text, tool_calls).
pub fn separate_text_and_calls(content: &str) -> (String, Vec<ToolCall>) {
    let tags = TagPresence::scan(content);
    if !tags.any() {
        return (content.trim().to_string(), Vec::new());
    }
    let calls = parse_with_tags(content, tags).unwrap_or_default();
    let mut result = Cow::Borrowed(content);
    result = strip_blocks(result, "<function_calls>", &FUNC_CALLS_RE);
    result = strip_blocks(result, "```tool_call", &FENCED_TOOL_CALL_RE);
    result = strip_blocks(result, "<tool_call", &TOOL_CALL_ATTR_RE);
    result = strip_blocks(result, "<tool_use>", &TOOL_USE_RE);
    result = strip_blocks(result, "<tool_call>", &BARE_TOOL_CALL_RE);
    (result.trim().to_string(), calls)
}

// ---------------------------------------------------------------------------
// Extensible parser registry
// ---------------------------------------------------------------------------

static PARSER_REGISTRY: LazyLock<Mutex<HashMap<String, Box<dyn ToolCallParser>>>> =
    LazyLock::new(|| {
        let mut map: HashMap<String, Box<dyn ToolCallParser>> = HashMap::new();
        map.insert("hermes".to_string(), Box::new(HermesToolCallParser));
        Mutex::new(map)
    });

/// Register a custom parser by name.
pub fn register_parser(name: impl Into<String>, parser: Box<dyn ToolCallParser>) {
    let mut registry = PARSER_REGISTRY.lock_or_recover();
    registry.insert(name.into(), parser);
}

/// Retrieve a parser by name from the global registry.
pub fn get_parser(name: &str) -> Option<Box<dyn ToolCallParser>> {
    let registry = PARSER_REGISTRY.lock_or_recover();
    registry.get(name).map(|p| p.clone_box())
}

// ---------------------------------------------------------------------------
// Round-trip formatting
// ---------------------------------------------------------------------------

/// Format a list of tool calls back into the Hermes `<function_calls>` XML format.
///
/// This enables round-trip fidelity: parsing then formatting should be
/// semantically equivalent to the original input.
pub fn format_tool_calls(calls: &[ToolCall]) -> String {
    if calls.is_empty() {
        return String::new();
    }

    let mut buf = String::from("<function_calls>\n");
    for tc in calls {
        buf.push_str(&format!("<invoke name=\"{}\">\n", tc.function.name));
        let args: serde_json::Value =
            serde_json::from_str(&tc.function.arguments).unwrap_or(serde_json::Value::Null);
        if let serde_json::Value::Object(map) = &args {
            for (key, val) in map {
                let val_str = match val {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                buf.push_str(&format!(
                    "<parameter name=\"{}\">{}</parameter>\n",
                    key, val_str
                ));
            }
        }
        buf.push_str("</invoke>\n");
    }
    buf.push_str("</function_calls>");
    buf
}

#[cfg(test)]
#[path = "tool_call_parser_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tool_call_parser_parity_tests.rs"]
mod parity_tests;
