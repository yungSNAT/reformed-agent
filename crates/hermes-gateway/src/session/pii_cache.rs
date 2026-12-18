//! Bounded thread-safe regex compilation cache and default PII redaction rules.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};

use regex::Regex;

use super::RedactionRule;

/// Maximum number of dynamic regex patterns retained in the process-wide cache.
pub(crate) const MAX_CACHED_PATTERNS: usize = 256;

const DEFAULT_RULE_SPECS: &[(&str, &str, &str)] = &[
    (
        "email",
        r"[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}",
        "[EMAIL]",
    ),
    (
        "credit_card",
        r"\b\d{4}[\s-]?\d{4}[\s-]?\d{4}[\s-]?\d{4}\b",
        "[CREDIT_CARD]",
    ),
    ("ssn", r"\b\d{3}-\d{2}-\d{4}\b", "[SSN]"),
    (
        "ip_address",
        r"\b\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}\b",
        "[IP_ADDR]",
    ),
    ("phone", r"\+\d[\d\s\-()]{7,}\d", "[PHONE]"),
];

static DEFAULT_REDACTION_RULES: LazyLock<Vec<RedactionRule>> = LazyLock::new(|| {
    DEFAULT_RULE_SPECS
        .iter()
        .map(|(name, pattern, replacement)| RedactionRule::new(*name, *pattern, *replacement))
        .collect()
});

static DEFAULT_COMPILED_PATTERNS: LazyLock<HashMap<&'static str, Option<Regex>>> =
    LazyLock::new(|| {
        DEFAULT_RULE_SPECS
            .iter()
            .map(|(_, pattern, _)| (*pattern, Regex::new(pattern).ok()))
            .collect()
    });

static PATTERN_CACHE: OnceLock<Mutex<BoundedRegexStore>> = OnceLock::new();

pub(crate) struct BoundedRegexStore {
    max_entries: usize,
    entries: HashMap<String, Option<Regex>>,
    order: VecDeque<String>,
}

impl BoundedRegexStore {
    pub(crate) fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub(crate) fn get(&self, pattern: &str) -> Option<Option<Regex>> {
        self.entries.get(pattern).cloned()
    }

    pub(crate) fn insert(&mut self, pattern: &str, compiled: Option<Regex>) {
        if self.max_entries == 0 || self.entries.contains_key(pattern) {
            return;
        }
        if self.entries.len() >= self.max_entries {
            let _ = self
                .order
                .pop_front()
                .and_then(|oldest| self.entries.remove(&oldest));
        }
        let key = pattern.to_string();
        self.order.push_back(key.clone());
        self.entries.insert(key, compiled);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, pattern: &str) -> bool {
        self.entries.contains_key(pattern)
    }
}

pub(crate) fn get_or_insert_regex(
    store: &Mutex<BoundedRegexStore>,
    pattern: &str,
) -> Option<Regex> {
    {
        let guard = store.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = guard.get(pattern) {
            return cached;
        }
    }
    let compiled = Regex::new(pattern).ok();
    let mut guard = store.lock().unwrap_or_else(PoisonError::into_inner);
    guard.insert(pattern, compiled.clone());
    compiled
}

/// Return a cached compiled regex for `pattern`, or `None` if invalid.
pub(crate) fn cached_regex(pattern: &str) -> Option<Regex> {
    if let Some(default_re) = DEFAULT_COMPILED_PATTERNS.get(pattern) {
        return default_re.clone();
    }
    let store =
        PATTERN_CACHE.get_or_init(|| Mutex::new(BoundedRegexStore::new(MAX_CACHED_PATTERNS)));
    get_or_insert_regex(store, pattern)
}

/// Return the default built-in PII redaction rules in priority order.
pub(super) fn default_rules() -> Vec<RedactionRule> {
    DEFAULT_REDACTION_RULES.clone()
}

/// Apply redaction rules using the shared bounded regex cache.
pub(super) fn redact_pii_with_cache(text: &str, rules: &[RedactionRule]) -> String {
    let mut result = Cow::Borrowed(text);
    for rule in rules {
        if let Some(re) = cached_regex(&rule.pattern) {
            if let Cow::Owned(replaced) = re.replace_all(&result, rule.replacement.as_str()) {
                result = Cow::Owned(replaced);
            }
        }
    }
    result.into_owned()
}
