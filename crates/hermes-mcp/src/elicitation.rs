//! MCP form elicitation: a server's `elicitation/create` request asks the
//! person using the client for a few values.
//!
//! A client declares the capability only when an [`ElicitationCallback`] is
//! installed, and one belongs only where a person can answer. Requests are
//! held to the specification's restricted schema (a flat object of primitive
//! fields), fields that look like secrets are refused, and an accepted answer
//! is checked against the request before it is sent back.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{json, Map, Value};

mod answer;
mod format;
mod schema;
mod secret;

pub use format::TextFormat;

// Answers and schema bounds share the range in which each integer is distinct.
fn supported_number(value: &Value) -> Result<f64, &'static str> {
    let number = value.as_f64().ok_or("must be a number")?;
    if number.abs() >= 9_007_199_254_740_992.0 {
        return Err("is outside the supported numeric range");
    }
    Ok(number)
}
pub(crate) use schema::parse_request;

/// How long a person has to answer before the request is cancelled. It is
/// shorter than the default `tools/call` timeout of 300 seconds, so a server
/// still hears `cancel` within the call that asked; with
/// `HERMES_MCP_CALL_TIMEOUT_SECS` at 120 or lower, the call can time out
/// first.
pub const ELICITATION_TIMEOUT_SECS: u64 = 120;

/// Asks a person to answer one request. Install one only where a person can
/// answer: its presence makes the client declare the capability.
pub type ElicitationCallback = Arc<
    dyn Fn(ElicitationRequest) -> Pin<Box<dyn Future<Output = ElicitationResponse> + Send>>
        + Send
        + Sync,
>;

/// A person's answer to one request.
#[derive(Debug, Clone, PartialEq)]
pub enum ElicitationResponse {
    /// The person submitted these values.
    Accept(Map<String, Value>),
    /// The person refused.
    Decline,
    /// The person dismissed the request without choosing, or it timed out.
    Cancel,
}

impl ElicitationResponse {
    pub(crate) fn into_result(self) -> Value {
        match self {
            Self::Accept(content) => json!({"action": "accept", "content": content}),
            Self::Decline => json!({"action": "decline"}),
            Self::Cancel => json!({"action": "cancel"}),
        }
    }
}

/// One `elicitation/create` request, checked and ready to show.
#[derive(Debug, Clone, PartialEq)]
pub struct ElicitationRequest {
    /// The server's configured name, never a name the server supplies.
    pub server_name: String,
    pub message: String,
    pub fields: Vec<ElicitationField>,
}

/// One requested value.
#[derive(Debug, Clone, PartialEq)]
pub struct ElicitationField {
    /// The property name the answer is sent under, exactly as requested.
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub required: bool,
    pub default: Option<Value>,
    pub kind: FieldKind,
}

/// A form pattern compiled once when the schema is accepted.
#[derive(Debug, Clone)]
pub struct TextPattern(regex::Regex);

// Cap the compiled pattern and the DFA cache separately at 256 KiB each.
const PATTERN_LIMIT_BYTES: usize = 256 * 1024;

impl std::str::FromStr for TextPattern {
    type Err = regex::Error;

    fn from_str(pattern: &str) -> Result<Self, Self::Err> {
        regex::RegexBuilder::new(pattern)
            .size_limit(PATTERN_LIMIT_BYTES)
            .dfa_size_limit(PATTERN_LIMIT_BYTES)
            .build()
            .map(Self)
    }
}

impl PartialEq for TextPattern {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_str() == other.0.as_str()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    Text {
        min_length: Option<u64>,
        max_length: Option<u64>,
        format: Option<TextFormat>,
        pattern: Option<TextPattern>,
    },
    Number {
        integer: bool,
        minimum: Option<f64>,
        maximum: Option<f64>,
    },
    Boolean,
    Choice(Vec<ChoiceOption>),
    MultiChoice {
        options: Vec<ChoiceOption>,
        min_items: Option<u64>,
        max_items: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChoiceOption {
    /// The value sent back.
    pub value: String,
    /// The text shown for it.
    pub label: String,
}

#[cfg(test)]
#[path = "elicitation_tests/mod.rs"]
mod tests;
