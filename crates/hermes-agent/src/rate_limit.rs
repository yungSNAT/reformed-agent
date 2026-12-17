//! Rate limit tracking for LLM providers.
//!
//! Parses `x-ratelimit-*`, `anthropic-ratelimit-*`, and `retry-after` headers
//! from HTTP responses and tracks bounded rate limit state per provider.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jiff::fmt::rfc2822::DateTimeParser as Rfc2822Parser;
use jiff::Timestamp;
use reqwest::header::HeaderMap;

/// Default wait when remaining requests reach zero without a reset header.
const DEFAULT_EXHAUSTED_BACKOFF: Duration = Duration::from_secs(1);
/// Upper bound on any parsed wait duration (7 days) to prevent overflow or stalls.
const MAX_RESET_WAIT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

const NANOS_PER_SEC: u128 = 1_000_000_000;
const EPOCH_SECS_THRESHOLD: u128 = 1_000_000_000;

/// `(upper_exclusive, unit_nanos)` tiers for Unix epoch s / ms / us / ns detection.
const EPOCH_SCALES: &[(u128, u128)] = &[
    (1_000_000_000_000, 1_000_000_000),
    (1_000_000_000_000_000, 1_000_000),
    (1_000_000_000_000_000_000, 1_000),
    (1_000_000_000_000_000_000_000, 1),
];

const DURATION_UNITS: &[(&str, u8, u128)] = &[
    ("d", 1 << 0, 86_400_000_000_000),
    ("h", 1 << 1, 3_600_000_000_000),
    ("m", 1 << 2, 60_000_000_000),
    ("s", 1 << 3, 1_000_000_000),
    ("ms", 1 << 4, 1_000_000),
    ("us", 1 << 5, 1_000),
    ("\u{00b5}s", 1 << 5, 1_000),
    ("\u{03bc}s", 1 << 5, 1_000),
    ("ns", 1 << 6, 1),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum BucketKey<'a> {
    Generic,
    XRequests,
    XTokens,
    Anthropic(&'a str),
}

#[derive(Debug, Clone, Copy)]
enum HeaderField<'a> {
    Remaining(BucketKey<'a>),
    Status(BucketKey<'a>),
    Reset(BucketKey<'a>),
}

#[derive(Default)]
struct BucketInfo {
    remaining: Option<u64>,
    rejected: bool,
    has_status: bool,
    reset: Option<Duration>,
    has_raw_reset: bool,
}

impl BucketInfo {
    fn is_exhausted(&self) -> bool {
        self.rejected || self.remaining == Some(0)
    }

    fn record_remaining(&mut self, rem: u64) {
        self.remaining = Some(self.remaining.map_or(rem, |cur| cur.min(rem)));
    }

    fn record_status(&mut self, status: &str) {
        self.has_status = true;
        self.rejected |= status.eq_ignore_ascii_case("rejected");
    }

    fn record_reset(&mut self, wait: Option<Duration>) {
        self.has_raw_reset = true;
        if let Some(dur) = wait {
            self.reset = Some(self.reset.map_or(dur, |cur| cur.max(dur)));
        }
    }
}

enum RemainingOutcome {
    Set(u64),
    Clear,
    Unchanged,
}

enum ResetOutcome {
    Set(Duration),
    Clear,
    KeepIfActive,
    Unchanged,
}

/// Tracks rate limit state for a single provider endpoint.
#[derive(Debug)]
pub struct RateLimitTracker {
    state: Mutex<RateLimitState>,
}

#[derive(Debug, Clone)]
struct RateLimitState {
    /// Number of remaining requests or tokens before hitting the limit.
    remaining: Option<u64>,
    /// When the rate limit window resets (as an Instant).
    reset_at: Option<Instant>,
    /// Explicit retry-after deadline from the server.
    retry_after: Option<Instant>,
}

impl RateLimitTracker {
    /// Create a new rate limit tracker with no initial state.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(RateLimitState {
                remaining: None,
                reset_at: None,
                retry_after: None,
            }),
        }
    }

    /// Check if we should wait before making the next request.
    ///
    /// Returns `Some(duration)` if we need to wait, `None` if we can proceed.
    pub fn should_wait(&self) -> Option<Duration> {
        self.should_wait_at(Instant::now())
    }

    fn should_wait_at(&self, now: Instant) -> Option<Duration> {
        let state = self.state.lock().ok()?;
        if let Some(wait) = remaining_wait(state.retry_after, now) {
            return Some(wait);
        }
        if state.remaining == Some(0) {
            return match state.reset_at {
                Some(reset_at) => remaining_wait(Some(reset_at), now),
                None => Some(DEFAULT_EXHAUSTED_BACKOFF),
            };
        }
        None
    }

    /// Update rate limit state from HTTP response headers.
    ///
    /// Pairs each bucket's remaining/status header with its corresponding reset header:
    /// - `x-ratelimit-remaining` / `x-ratelimit-reset`
    /// - `x-ratelimit-remaining-requests` / `x-ratelimit-reset-requests`
    /// - `x-ratelimit-remaining-tokens` / `x-ratelimit-reset-tokens`
    /// - `anthropic-ratelimit-*-remaining` or `anthropic-ratelimit-*-status` /
    ///   `anthropic-ratelimit-*-reset`
    /// - `retry-after`: delay seconds, compound duration, HTTP-date, or RFC 3339 timestamp
    pub fn update_from_headers(&self, headers: &HeaderMap) {
        self.update_from_headers_at(headers, Instant::now(), SystemTime::now());
    }

    fn update_from_headers_at(&self, headers: &HeaderMap, now: Instant, now_system: SystemTime) {
        let _ = self.state.lock().ok().map(|mut state| {
            let buckets = collect_buckets(headers, now_system);
            let (remaining_outcome, reset_outcome) = resolve_buckets(&buckets);
            apply_remaining_outcome(&mut state, remaining_outcome);
            apply_reset_outcome(&mut state, reset_outcome, now);
            if let Some(deadline) = parse_retry_after_headers(headers, now_system)
                .and_then(|wait| now.checked_add(wait))
            {
                state.retry_after = Some(deadline);
            }
        });
    }

    /// Reset the rate limit state (e.g., after switching API keys).
    pub fn reset(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.remaining = None;
            state.reset_at = None;
            state.retry_after = None;
        }
    }

    /// Get the current remaining request count, if known.
    pub fn remaining(&self) -> Option<u64> {
        self.state.lock().ok().and_then(|s| s.remaining)
    }
}

impl Default for RateLimitTracker {
    fn default() -> Self {
        Self::new()
    }
}

fn remaining_wait(deadline: Option<Instant>, now: Instant) -> Option<Duration> {
    deadline
        .and_then(|until| until.checked_duration_since(now))
        .filter(|wait| !wait.is_zero())
}

fn classify_header(name: &str) -> Option<HeaderField<'_>> {
    use BucketKey::{Generic, XRequests, XTokens};
    use HeaderField::{Remaining, Reset};
    const X_HEADERS: &[(&str, HeaderField<'static>)] = &[
        ("x-ratelimit-remaining", Remaining(Generic)),
        ("x-ratelimit-remaining-requests", Remaining(XRequests)),
        ("x-ratelimit-remaining-tokens", Remaining(XTokens)),
        ("x-ratelimit-reset", Reset(Generic)),
        ("x-ratelimit-reset-requests", Reset(XRequests)),
        ("x-ratelimit-reset-tokens", Reset(XTokens)),
    ];
    if let Some(rest) = name.strip_prefix("anthropic-ratelimit-") {
        return classify_anthropic_header(rest);
    }
    X_HEADERS
        .iter()
        .find(|(header, _)| *header == name)
        .map(|(_, field)| *field)
}

fn classify_anthropic_header(rest: &str) -> Option<HeaderField<'_>> {
    if let Some(scope) = rest.strip_suffix("-remaining").filter(|s| !s.is_empty()) {
        return Some(HeaderField::Remaining(BucketKey::Anthropic(scope)));
    }
    if let Some(scope) = rest.strip_suffix("-status").filter(|s| !s.is_empty()) {
        return Some(HeaderField::Status(BucketKey::Anthropic(scope)));
    }
    rest.strip_suffix("-reset")
        .filter(|s| !s.is_empty())
        .map(|scope| HeaderField::Reset(BucketKey::Anthropic(scope)))
}

fn collect_buckets<'a>(
    headers: &'a HeaderMap,
    now_system: SystemTime,
) -> BTreeMap<BucketKey<'a>, BucketInfo> {
    let mut buckets = BTreeMap::new();
    for (name, value) in headers {
        if let Some(field) = classify_header(name.as_str()) {
            apply_header_field(&mut buckets, field, value.to_str().ok(), now_system);
        }
    }
    buckets
}

fn apply_header_field<'a>(
    buckets: &mut BTreeMap<BucketKey<'a>, BucketInfo>,
    field: HeaderField<'a>,
    raw: Option<&str>,
    now_system: SystemTime,
) {
    match field {
        HeaderField::Remaining(key) => {
            if let Some(rem) = raw.and_then(|s| s.trim().parse::<u64>().ok()) {
                buckets.entry(key).or_default().record_remaining(rem);
            }
        }
        HeaderField::Status(key) => {
            if let Some(status) = raw.map(str::trim).filter(|s| !s.is_empty()) {
                buckets.entry(key).or_default().record_status(status);
            }
        }
        HeaderField::Reset(key) => {
            let wait = raw.and_then(|s| parse_reset_value_at(s, now_system));
            buckets.entry(key).or_default().record_reset(wait);
        }
    }
}

fn resolve_buckets(
    buckets: &BTreeMap<BucketKey<'_>, BucketInfo>,
) -> (RemainingOutcome, ResetOutcome) {
    if buckets.values().any(BucketInfo::is_exhausted) {
        return (RemainingOutcome::Set(0), resolve_exhausted_reset(buckets));
    }
    if let Some(min_rem) = buckets.values().filter_map(|info| info.remaining).min() {
        return (RemainingOutcome::Set(min_rem), ResetOutcome::Clear);
    }
    if buckets.values().any(|info| info.has_status) {
        return (RemainingOutcome::Clear, ResetOutcome::Clear);
    }
    let reset = buckets
        .values()
        .filter_map(|info| info.reset)
        .max()
        .map_or(ResetOutcome::Unchanged, ResetOutcome::Set);
    (RemainingOutcome::Unchanged, reset)
}

fn merge_reset_candidate(
    acc: (Option<Duration>, bool),
    candidate: (Option<Duration>, bool),
) -> (Option<Duration>, bool) {
    let best = match (acc.0, candidate.0) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    (best, acc.1 || candidate.1)
}

fn resolve_exhausted_reset(buckets: &BTreeMap<BucketKey<'_>, BucketInfo>) -> ResetOutcome {
    let (best_reset, saw_raw) = buckets
        .iter()
        .filter(|(_, info)| info.is_exhausted())
        .map(|(&key, info)| exhausted_bucket_reset(key, info, buckets))
        .fold((None, false), merge_reset_candidate);
    if let Some(wait) = best_reset {
        ResetOutcome::Set(wait)
    } else if saw_raw {
        ResetOutcome::KeepIfActive
    } else {
        ResetOutcome::Clear
    }
}

fn exhausted_bucket_reset(
    key: BucketKey<'_>,
    info: &BucketInfo,
    buckets: &BTreeMap<BucketKey<'_>, BucketInfo>,
) -> (Option<Duration>, bool) {
    match key {
        BucketKey::Generic => generic_bucket_reset(buckets),
        BucketKey::XRequests | BucketKey::XTokens => scoped_x_bucket_reset(info, buckets),
        BucketKey::Anthropic(_) => (info.reset, info.has_raw_reset),
    }
}

fn scoped_x_bucket_reset(
    info: &BucketInfo,
    buckets: &BTreeMap<BucketKey<'_>, BucketInfo>,
) -> (Option<Duration>, bool) {
    if let Some(wait) = info.reset {
        return (Some(wait), true);
    }
    let (fallback, fallback_raw) = buckets
        .get(&BucketKey::Generic)
        .map_or((None, false), |g| (g.reset, g.has_raw_reset));
    (fallback, info.has_raw_reset || fallback_raw)
}

fn generic_bucket_reset(buckets: &BTreeMap<BucketKey<'_>, BucketInfo>) -> (Option<Duration>, bool) {
    buckets
        .iter()
        .filter(|(&key, info)| {
            !matches!(key, BucketKey::Anthropic(_)) && !info.remaining.is_some_and(|rem| rem > 0)
        })
        .map(|(_, info)| (info.reset, info.has_raw_reset))
        .fold((None, false), merge_reset_candidate)
}

fn apply_remaining_outcome(state: &mut RateLimitState, outcome: RemainingOutcome) {
    match outcome {
        RemainingOutcome::Set(rem) => state.remaining = Some(rem),
        RemainingOutcome::Clear => state.remaining = None,
        RemainingOutcome::Unchanged => {}
    }
}

fn apply_reset_outcome(state: &mut RateLimitState, outcome: ResetOutcome, now: Instant) {
    match outcome {
        ResetOutcome::Set(wait) => state.reset_at = now.checked_add(wait).or(state.reset_at),
        ResetOutcome::Clear => state.reset_at = None,
        ResetOutcome::KeepIfActive => {
            state.reset_at = state
                .reset_at
                .filter(|&deadline| remaining_wait(Some(deadline), now).is_some());
        }
        ResetOutcome::Unchanged => {}
    }
}

fn parse_retry_after_headers(headers: &HeaderMap, now_system: SystemTime) -> Option<Duration> {
    headers
        .get_all("retry-after")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|raw| parse_retry_after_at(raw, now_system))
        .max()
}

/// Parse a reset header value: relative seconds, Unix epoch (s/ms/us/ns),
/// RFC 3339 / ISO-8601 timestamp, RFC 9110 HTTP-date, or compound duration.
fn parse_reset_value_at(s: &str, now_system: SystemTime) -> Option<Duration> {
    parse_wait_value(s, now_system, true)
}

/// Parse a `retry-after` header value: delay seconds, RFC 9110 HTTP-date,
/// RFC 3339 / ISO-8601 timestamp, or compound duration.
fn parse_retry_after_at(s: &str, now_system: SystemTime) -> Option<Duration> {
    parse_wait_value(s, now_system, false)
}

fn parse_wait_value(s: &str, now_system: SystemTime, epoch_aware: bool) -> Option<Duration> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_plain_decimal(trimmed) {
        return Some(if epoch_aware {
            parse_numeric_reset(trimmed, now_system)
        } else {
            decimal_to_duration(trimmed, NANOS_PER_SEC)
                .unwrap_or(MAX_RESET_WAIT)
                .min(MAX_RESET_WAIT)
        });
    }
    if let Some(ts) = parse_timestamp_str(trimmed) {
        return duration_until_timestamp(ts, now_system);
    }
    parse_duration_string(trimmed).map(|wait| wait.min(MAX_RESET_WAIT))
}

fn parse_timestamp_str(s: &str) -> Option<Timestamp> {
    s.parse::<Timestamp>().ok().or_else(|| parse_http_date(s))
}

fn parse_http_date(s: &str) -> Option<Timestamp> {
    static RFC2822: Rfc2822Parser = Rfc2822Parser::new();
    if let Ok(ts) = RFC2822.parse_timestamp(s) {
        return Some(ts);
    }
    ["%A, %d-%b-%y %H:%M:%S GMT", "%a %b %e %H:%M:%S %Y"]
        .into_iter()
        .find_map(|fmt| {
            let dt = jiff::civil::DateTime::strptime(fmt, s).ok()?;
            jiff::tz::Offset::UTC.to_timestamp(dt).ok()
        })
}

fn duration_until_timestamp(target: Timestamp, now_system: SystemTime) -> Option<Duration> {
    let now = Timestamp::try_from(now_system).ok()?;
    let delta = target.duration_since(now);
    if delta.is_negative() {
        return Some(Duration::ZERO);
    }
    Some(delta.unsigned_abs().min(MAX_RESET_WAIT))
}

fn parse_numeric_reset(s: &str, now_system: SystemTime) -> Duration {
    let (int_str, frac_str) = s.split_once('.').unwrap_or((s, ""));
    let Ok(int_val) = int_str.parse::<u128>() else {
        return MAX_RESET_WAIT;
    };
    if int_val < EPOCH_SECS_THRESHOLD {
        let nanos = int_val * NANOS_PER_SEC + fractional_nanos(frac_str, NANOS_PER_SEC);
        return nanos_to_duration(nanos).min(MAX_RESET_WAIT);
    }
    let Some(&(_, unit_nanos)) = EPOCH_SCALES.iter().find(|&&(limit, _)| int_val < limit) else {
        return MAX_RESET_WAIT;
    };
    let target_nanos = int_val * unit_nanos + fractional_nanos(frac_str, unit_nanos);
    let now_epoch = now_system
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    nanos_to_duration(target_nanos)
        .saturating_sub(now_epoch)
        .min(MAX_RESET_WAIT)
}

/// Parse a compound or single-unit duration string such as `1m30s`, `2h5m10s`,
/// `1h2m3.5s`, `500ms`, `250us`, `250µs`, `1d2h`, or plain seconds like `5`.
fn parse_duration_string(s: &str) -> Option<Duration> {
    let mut rest = s.trim();
    if rest.is_empty() {
        return None;
    }
    if is_plain_decimal(rest) {
        return decimal_to_duration(rest, NANOS_PER_SEC);
    }
    let mut total = Duration::ZERO;
    let mut seen_units = 0u8;
    while !rest.is_empty() {
        let (part, bit, next) = parse_duration_segment(rest)?;
        if (seen_units & bit) != 0 {
            return None;
        }
        seen_units |= bit;
        total = total.checked_add(part)?;
        rest = next;
    }
    Some(total)
}

fn parse_duration_segment(rest: &str) -> Option<(Duration, u8, &str)> {
    let num_end = rest
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b'.')
        .count();
    let after_num = &rest[num_end..];
    let unit_end = after_num
        .find(|c: char| c.is_ascii_digit() || c == '.')
        .unwrap_or(after_num.len());
    let (bit, unit_nanos) = lookup_duration_unit(&after_num[..unit_end])?;
    let part = decimal_to_duration(&rest[..num_end], unit_nanos)?;
    Some((part, bit, &after_num[unit_end..]))
}

fn lookup_duration_unit(unit: &str) -> Option<(u8, u128)> {
    DURATION_UNITS
        .iter()
        .find(|(name, _, _)| *name == unit)
        .map(|&(_, bit, nanos)| (bit, nanos))
}

fn decimal_to_duration(num_str: &str, unit_nanos: u128) -> Option<Duration> {
    if !is_plain_decimal(num_str) {
        return None;
    }
    let (int_str, frac_str) = num_str.split_once('.').unwrap_or((num_str, ""));
    let int_nanos = int_str.parse::<u128>().ok()?.checked_mul(unit_nanos)?;
    let frac_nanos = fractional_nanos(frac_str, unit_nanos);
    let total_nanos = int_nanos.checked_add(frac_nanos)?;
    let secs = u64::try_from(total_nanos / NANOS_PER_SEC).ok()?;
    let subsec_nanos = (total_nanos % NANOS_PER_SEC) as u32;
    Some(Duration::new(secs, subsec_nanos))
}

fn fractional_nanos(frac_str: &str, unit_nanos: u128) -> u128 {
    let mut frac_val = 0u128;
    let mut scale = 1u128;
    for byte in frac_str.bytes().take(15) {
        frac_val = frac_val * 10 + u128::from(byte - b'0');
        scale *= 10;
    }
    (frac_val * unit_nanos) / scale
}

fn is_plain_decimal(s: &str) -> bool {
    match s.split_once('.') {
        Some((int_part, frac_part)) => is_ascii_digits(int_part) && is_ascii_digits(frac_part),
        None => is_ascii_digits(s),
    }
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn nanos_to_duration(nanos: u128) -> Duration {
    Duration::new(
        (nanos / NANOS_PER_SEC) as u64,
        (nanos % NANOS_PER_SEC) as u32,
    )
}

#[cfg(test)]
#[path = "rate_limit_tests.rs"]
mod tests;
