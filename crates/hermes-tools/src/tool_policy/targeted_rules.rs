//! Targeted tool policy rules `tool(arg=glob)`, strictest-wins precedence
//! (`deny > ask > allow`) and linear-time RFC 5322 recipient scanning.

use hermes_core::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Decision verb for a targeted tool policy rule.
///
/// Ordering encodes strictest-wins precedence: `Deny > Ask > Allow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolRuleVerb {
    Allow = 0,
    Ask = 1,
    Deny = 2,
}

impl ToolRuleVerb {
    /// Canonical lowercase string representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    /// Parse a case-insensitive policy rule verb (`allow`, `ask` or `deny`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// Parsed targeted tool policy rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRule {
    /// Original rule key as declared in configuration.
    pub key: String,
    /// Lowercased tool glob pattern.
    pub tool: String,
    /// Verdict verb for this rule.
    pub verb: ToolRuleVerb,
    /// Optional exact-case argument name for `tool(arg=glob)` rules.
    pub arg: Option<String>,
    /// Optional lowercased argument value glob pattern.
    pub value: Option<String>,
}

/// Single rule hit recorded whilst explaining a tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MatchedToolRule {
    pub rule: String,
    pub verb: ToolRuleVerb,
}

/// Structured explanation of targeted and baseline policy evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolPolicyExplanation {
    pub tool: String,
    pub verdict: ToolRuleVerb,
    pub deciding_rules: Vec<String>,
    pub matched: Vec<MatchedToolRule>,
    pub detail: String,
    pub unavailable: bool,
}

impl ToolRule {
    /// Parse a single `rule_key -> verb` pair, failing closed on any syntax error.
    pub fn parse(key: &str, verb_val: &Value) -> Result<Self, String> {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return Err("tool policy rule key cannot be empty".to_string());
        }
        let verb_raw = verb_val.as_str().ok_or_else(|| {
            format!("tool policy rule '{trimmed}' verb must be a string ('allow', 'ask' or 'deny')")
        })?;
        let verb = ToolRuleVerb::parse(verb_raw).ok_or_else(|| {
            format!(
                "tool policy rule '{trimmed}' has unknown verb '{verb_raw}' \
                 (expected 'allow', 'ask' or 'deny')"
            )
        })?;

        if !trimmed.contains('(') && !trimmed.contains(')') {
            return Ok(Self {
                key: trimmed.to_string(),
                tool: trimmed.to_ascii_lowercase(),
                verb,
                arg: None,
                value: None,
            });
        }

        parse_targeted_rule(trimmed, verb)
    }

    /// Whether this rule matches `tool_name` and JSON `params`.
    #[must_use]
    pub fn matches(&self, tool_name: &str, params: &Value) -> bool {
        let tool_lower = tool_name.trim().to_ascii_lowercase();
        if !fnmatch_case(&tool_lower, &self.tool) {
            return false;
        }
        let (Some(arg), Some(pattern)) = (self.arg.as_deref(), self.value.as_deref()) else {
            return true;
        };
        let raw = params.as_object().and_then(|map| map.get(arg));
        if let Some(normalized) = normalize_handler_arg(&tool_lower, arg, raw) {
            return fnmatch_case(normalized, pattern);
        }
        arg_texts_match(raw, pattern)
    }
}

fn parse_targeted_rule(trimmed: &str, verb: ToolRuleVerb) -> Result<ToolRule, String> {
    let Some((raw_tool, rest)) = trimmed.split_once('(') else {
        return Err(format!("malformed tool policy rule '{trimmed}'"));
    };
    let Some(inner) = rest.strip_suffix(')') else {
        return Err(format!(
            "malformed tool policy rule '{trimmed}': missing closing ')'"
        ));
    };
    if raw_tool.contains(')') || raw_tool.contains('=') {
        return Err(format!("malformed tool policy rule '{trimmed}'"));
    }
    let tool = raw_tool.trim().to_ascii_lowercase();
    if tool.is_empty() {
        return Err(format!(
            "malformed tool policy rule '{trimmed}': empty tool name"
        ));
    }
    let Some((arg, raw_value)) = inner.split_once('=') else {
        return Err(format!(
            "malformed tool policy rule '{trimmed}': expected tool(arg=glob)"
        ));
    };
    if !is_valid_arg_ident(arg) {
        return Err(format!(
            "malformed tool policy rule '{trimmed}': invalid argument name '{arg}'"
        ));
    }
    Ok(ToolRule {
        key: trimmed.to_string(),
        tool,
        verb,
        arg: Some(arg.to_string()),
        value: Some(raw_value.trim().to_ascii_lowercase()),
    })
}

fn is_valid_arg_ident(arg: &str) -> bool {
    let mut bytes = arg.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Parse an ordered map of rule keys to verbs, preserving declaration order.
pub fn parse_rule_index_map(
    raw: &indexmap::IndexMap<String, Value>,
) -> Result<Vec<ToolRule>, String> {
    let mut rules = Vec::with_capacity(raw.len());
    for (key, val) in raw {
        rules.push(ToolRule::parse(key, val)?);
    }
    Ok(rules)
}

/// Parse a JSON object mapping rule keys to verbs, failing closed on any error.
pub fn parse_rule_map(raw: &Value) -> Result<Vec<ToolRule>, String> {
    let obj = raw.as_object().ok_or_else(|| {
        "tool policy 'rules' must be a JSON object mapping rule to verb".to_string()
    })?;
    let mut rules = Vec::with_capacity(obj.len());
    for (key, val) in obj {
        rules.push(ToolRule::parse(key, val)?);
    }
    Ok(rules)
}

/// Evaluate all rules in declaration order and return strictest-wins verdict.
#[must_use]
pub fn evaluate_rules(
    rules: &[ToolRule],
    tool_name: &str,
    params: &Value,
) -> (Option<ToolRuleVerb>, Vec<String>, Vec<MatchedToolRule>) {
    let mut matched = Vec::new();
    let mut winning: Option<ToolRuleVerb> = None;
    for rule in rules {
        if rule.matches(tool_name, params) {
            winning = Some(match winning {
                Some(prev) => prev.max(rule.verb),
                None => rule.verb,
            });
            matched.push(MatchedToolRule {
                rule: rule.key.clone(),
                verb: rule.verb,
            });
        }
    }
    let deciding = match winning {
        Some(verb) => matched
            .iter()
            .filter(|m| m.verb == verb)
            .map(|m| m.rule.clone())
            .collect(),
        None => Vec::new(),
    };
    (winning, deciding, matched)
}

fn normalize_handler_arg(tool_lower: &str, arg: &str, raw: Option<&Value>) -> Option<&'static str> {
    if tool_lower == "send_message" && arg == "action" {
        return Some(match raw.and_then(Value::as_str) {
            Some("list") => "list",
            Some("react") => "react",
            Some("unreact") => "unreact",
            _ => "send",
        });
    }
    None
}

fn arg_texts_match(value: Option<&Value>, pattern: &str) -> bool {
    match value {
        None | Some(Value::Null) => fnmatch_case("", pattern),
        Some(Value::String(s)) => string_texts_match(s, pattern),
        Some(other) => {
            if serde_json::to_string(other)
                .is_ok_and(|compact| fnmatch_case(&compact.to_ascii_lowercase(), pattern))
            {
                return true;
            }
            nested_texts_match(other, pattern)
        }
    }
}

fn nested_texts_match(value: &Value, pattern: &str) -> bool {
    match value {
        Value::Null => fnmatch_case("", pattern),
        Value::String(s) => string_texts_match(s, pattern),
        Value::Bool(b) => fnmatch_case(if *b { "true" } else { "false" }, pattern),
        Value::Number(n) => fnmatch_case(&n.to_string().to_ascii_lowercase(), pattern),
        Value::Array(items) => items.iter().any(|item| nested_texts_match(item, pattern)),
        Value::Object(map) => map.values().any(|val| nested_texts_match(val, pattern)),
    }
}

fn string_texts_match(text: &str, pattern: &str) -> bool {
    if fnmatch_case(&text.to_ascii_lowercase(), pattern) {
        return true;
    }
    let stripped = text.trim();
    if stripped != text && fnmatch_case(&stripped.to_ascii_lowercase(), pattern) {
        return true;
    }
    if text.contains('@') {
        if scan_at_tokens(text, stripped, pattern) {
            return true;
        }
        let cleaned = without_cfws(text);
        if scan_at_tokens(&cleaned, stripped, pattern) {
            return true;
        }
    }
    if text.contains(',') || text.contains(';') {
        for part in text.split([',', ';']) {
            let item = part.trim();
            if !item.is_empty()
                && item != stripped
                && fnmatch_case(&item.to_ascii_lowercase(), pattern)
            {
                return true;
            }
        }
    }
    false
}

fn is_recipient_delim(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>' | ',' | ';' | ':' | '"' | '(' | ')' | '[' | ']')
}

fn scan_at_tokens(text: &str, stripped: &str, pattern: &str) -> bool {
    for token in text.split(is_recipient_delim) {
        if token.contains('@')
            && token != stripped
            && fnmatch_case(&token.to_ascii_lowercase(), pattern)
        {
            return true;
        }
    }
    false
}

/// Strip RFC 5322 comments and folding whitespace around `@` and `.` in O(n) time.
#[must_use]
pub(crate) fn without_cfws(text: &str) -> String {
    let mut no_comments = String::with_capacity(text.len());
    if text.contains('(') {
        let mut depth = 0usize;
        let mut quoted = false;
        let mut escaped = false;
        for ch in text.chars() {
            if escaped || ch == '\\' {
                escaped = !escaped;
                if depth == 0 {
                    no_comments.push(ch);
                }
            } else if quoted {
                no_comments.push(ch);
                quoted = ch != '"';
            } else if ch == '(' {
                depth += 1;
                if depth == 1 {
                    no_comments.push(' ');
                }
            } else if ch == ')' && depth > 0 {
                depth -= 1;
            } else if depth == 0 {
                no_comments.push(ch);
                quoted = ch == '"';
            }
        }
    } else {
        no_comments.push_str(text);
    }
    collapse_spaces_around_at_and_dot(&no_comments)
}

fn collapse_spaces_around_at_and_dot(raw: &str) -> String {
    let mut collapsed = String::with_capacity(raw.len());
    let mut in_ws = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !in_ws {
                collapsed.push(' ');
                in_ws = true;
            }
        } else {
            collapsed.push(ch);
            in_ws = false;
        }
    }
    let chars: Vec<char> = collapsed.chars().collect();
    let mut out = String::with_capacity(collapsed.len());
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == ' ' {
            let prev_sep = i > 0 && matches!(chars[i - 1], '@' | '.');
            let next_sep = i + 1 < chars.len() && matches!(chars[i + 1], '@' | '.');
            if prev_sep || next_sep {
                i += 1;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

/// Pure-Rust bounded `O(n * m)` case-sensitive glob matcher compatible with `fnmatchcase`.
#[must_use]
pub(crate) fn fnmatch_case(text: &str, pattern: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    let (mut ti, mut pi) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == '?' {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '[' {
            if let Some((matched, next_pi)) = match_char_class(&p, pi, t[ti]) {
                if matched {
                    ti += 1;
                    pi = next_pi;
                    continue;
                }
            } else if t[ti] == '[' {
                ti += 1;
                pi += 1;
                continue;
            }
            if let Some((s_pi, s_ti)) = star {
                let next_ti = s_ti + 1;
                star = Some((s_pi, next_ti));
                ti = next_ti;
                pi = s_pi + 1;
            } else {
                return false;
            }
        } else if pi < p.len() && p[pi] == t[ti] {
            ti += 1;
            pi += 1;
        } else if let Some((s_pi, s_ti)) = star {
            let next_ti = s_ti + 1;
            star = Some((s_pi, next_ti));
            ti = next_ti;
            pi = s_pi + 1;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Match `[seq]` or `[!seq]` starting at `p[start] == '['`.
/// Returns `None` if unclosed (treat `'['` as literal).
fn match_char_class(p: &[char], start: usize, ch: char) -> Option<(bool, usize)> {
    let mut i = start + 1;
    if i >= p.len() {
        return None;
    }
    let negate = p[i] == '!';
    if negate {
        i += 1;
    }
    let mut close = i;
    if close < p.len() && p[close] == ']' {
        close += 1;
    }
    while close < p.len() && p[close] != ']' {
        close += 1;
    }
    if close >= p.len() {
        return None;
    }
    let mut matched = false;
    let mut cur = i;
    while cur < close {
        if cur + 2 < close && p[cur + 1] == '-' {
            if ch >= p[cur] && ch <= p[cur + 2] {
                matched = true;
            }
            cur += 3;
        } else {
            if ch == p[cur] {
                matched = true;
            }
            cur += 1;
        }
    }
    Some((if negate { !matched } else { matched }, close + 1))
}

/// Coerce JSON-stringified array/object arguments against the target tool schema
/// before preview evaluation, leaving malformed JSON strings untouched.
#[must_use]
pub(crate) fn coerce_args_against_schema(params: &Value, schema: &JsonSchema) -> Value {
    let Some(obj) = params.as_object() else {
        return params.clone();
    };
    let Some(props) = schema.properties.as_ref() else {
        return params.clone();
    };
    let mut out = obj.clone();
    for (key, prop) in props {
        let Some(Value::String(raw)) = out.get(key) else {
            continue;
        };
        let wants_array = schema_declares_type(prop, "array");
        let wants_object = schema_declares_type(prop, "object");
        if !wants_array && !wants_object {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
            let matches =
                (wants_array && parsed.is_array()) || (wants_object && parsed.is_object());
            if matches {
                out.insert(key.clone(), parsed);
            }
        }
    }
    Value::Object(out)
}

fn schema_declares_type(prop: &Value, expected: &str) -> bool {
    match prop.get("type") {
        Some(Value::String(kind)) => kind == expected,
        Some(Value::Array(kinds)) => kinds.iter().any(|v| v.as_str() == Some(expected)),
        _ => false,
    }
}

#[cfg(test)]
#[path = "targeted_rules_tests.rs"]
mod tests;
