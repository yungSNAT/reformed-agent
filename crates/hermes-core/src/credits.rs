// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Nous credits telemetry captured from inference response headers.
//!
//! This module is intentionally shared from `hermes-core` so providers can
//! capture headers at the HTTP boundary while CLI and gateway surfaces can render
//! the last-known state without depending on `hermes-agent`.

use serde::{Deserialize, Serialize};
use std::sync::{Mutex, OnceLock};

static LAST_NOUS_CREDITS: OnceLock<Mutex<Option<NousCreditsState>>> = OnceLock::new();
static YIELDED_FLASH_NOTICES: OnceLock<Mutex<YieldedFlashNotices>> = OnceLock::new();

#[derive(Debug, Default)]
struct YieldedFlashNotices {
    usage_band: Option<u8>,
    grant_spent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NousCreditsState {
    pub version: i64,
    pub remaining_micros: i64,
    pub remaining_usd: String,
    pub subscription_micros: i64,
    pub subscription_usd: String,
    pub subscription_limit_micros: Option<i64>,
    pub subscription_limit_usd: Option<String>,
    pub rollover_micros: i64,
    pub purchased_micros: i64,
    pub purchased_usd: String,
    pub tool_pool_micros: i64,
    pub tool_pool_gated_off: bool,
    pub denominator_kind: String,
    pub paid_access: bool,
    pub disabled_reason: Option<String>,
    pub as_of_ms: Option<i64>,
    pub captured_at_ms: i64,
}

impl NousCreditsState {
    pub fn depleted(&self) -> bool {
        !self.paid_access
    }

    pub fn used_fraction(&self) -> Option<f64> {
        let limit = self.subscription_limit_micros?;
        if limit <= 0 {
            return None;
        }
        let used = limit.saturating_sub(self.subscription_micros);
        Some(((used as f64) / (limit as f64)).clamp(0.0, 1.0))
    }
}

pub fn capture_nous_credits_from_pairs<I, K, V>(headers: I) -> Option<NousCreditsState>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let state = parse_nous_credits_headers(headers)?;
    reconcile_yielded_flash_notices(&state);
    let store = LAST_NOUS_CREDITS.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = store.lock() {
        *guard = Some(state.clone());
    }
    Some(state)
}

pub fn last_nous_credits_state() -> Option<NousCreditsState> {
    LAST_NOUS_CREDITS
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
}

pub fn clear_last_nous_credits_state() {
    if let Ok(mut guard) = LAST_NOUS_CREDITS.get_or_init(|| Mutex::new(None)).lock() {
        *guard = None;
    }
    if let Ok(mut guard) = YIELDED_FLASH_NOTICES
        .get_or_init(|| Mutex::new(YieldedFlashNotices::default()))
        .lock()
    {
        *guard = YieldedFlashNotices::default();
    }
}

pub fn render_last_nous_credits_lines() -> Vec<String> {
    let Some(state) = last_nous_credits_state() else {
        return Vec::new();
    };
    render_nous_credits_lines(&state)
}

pub fn last_nous_credits_notice_line() -> Option<String> {
    last_nous_credits_state().and_then(|state| {
        let notice = nous_credits_notice(&state)?;
        if notice_is_yielded(&notice) {
            return None;
        }
        Some(notice.line)
    })
}

pub fn nous_credits_notice_line(state: &NousCreditsState) -> Option<String> {
    nous_credits_notice(state).map(|notice| notice.line)
}

/// Mark the current flash-style Nous credits notice as yielded.
///
/// Usage-band and grant-spent notices are heads-ups: they should remain visible
/// until the next prompt starts, then stay quiet until their condition clears or
/// the usage band changes. Depletion is intentionally sticky and is never yielded.
pub fn yield_current_nous_credits_flash_notice() -> bool {
    let Some(state) = last_nous_credits_state() else {
        return false;
    };
    let Some(notice) = nous_credits_notice(&state) else {
        return false;
    };
    let mut guard = match YIELDED_FLASH_NOTICES
        .get_or_init(|| Mutex::new(YieldedFlashNotices::default()))
        .lock()
    {
        Ok(guard) => guard,
        Err(_) => return false,
    };
    match notice.kind {
        NousCreditsNoticeKind::Usage { band } => {
            guard.usage_band = Some(band);
            true
        }
        NousCreditsNoticeKind::GrantSpent => {
            guard.grant_spent = true;
            true
        }
        NousCreditsNoticeKind::Depleted => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NousCreditsNoticeKind {
    Usage { band: u8 },
    GrantSpent,
    Depleted,
}

struct NousCreditsNotice {
    kind: NousCreditsNoticeKind,
    line: String,
}

fn nous_credits_notice(state: &NousCreditsState) -> Option<NousCreditsNotice> {
    if state.depleted() {
        return Some(NousCreditsNotice {
            kind: NousCreditsNoticeKind::Depleted,
            line: "credits: depleted - run /usage".to_string(),
        });
    }
    let used_fraction = state.used_fraction()?;
    if grant_spent_condition(state, used_fraction) {
        let top_up = if state.purchased_usd.trim().is_empty() {
            format!("{} micros", state.purchased_micros)
        } else {
            state.purchased_usd.clone()
        };
        return Some(NousCreditsNotice {
            kind: NousCreditsNoticeKind::GrantSpent,
            line: format!("credits: grant spent - {top_up} top-up left"),
        });
    }
    let band = if used_fraction >= 0.90 {
        90
    } else if used_fraction >= 0.75 {
        75
    } else if used_fraction >= 0.50 {
        50
    } else {
        return None;
    };
    Some(NousCreditsNotice {
        kind: NousCreditsNoticeKind::Usage { band },
        line: format!("credits: {band}% used - run /usage"),
    })
}

fn grant_spent_condition(state: &NousCreditsState, used_fraction: f64) -> bool {
    used_fraction >= 1.0 && state.purchased_micros > 0
}

fn notice_is_yielded(notice: &NousCreditsNotice) -> bool {
    let Ok(guard) = YIELDED_FLASH_NOTICES
        .get_or_init(|| Mutex::new(YieldedFlashNotices::default()))
        .lock()
    else {
        return false;
    };
    match notice.kind {
        NousCreditsNoticeKind::Usage { band } => guard.usage_band == Some(band),
        NousCreditsNoticeKind::GrantSpent => guard.grant_spent,
        NousCreditsNoticeKind::Depleted => false,
    }
}

fn reconcile_yielded_flash_notices(state: &NousCreditsState) {
    let Ok(mut guard) = YIELDED_FLASH_NOTICES
        .get_or_init(|| Mutex::new(YieldedFlashNotices::default()))
        .lock()
    else {
        return;
    };
    if state.depleted() {
        guard.usage_band = None;
        guard.grant_spent = false;
        return;
    }
    let used_fraction = state.used_fraction();
    let current_usage_band = used_fraction.and_then(|used| {
        if used >= 0.90 {
            Some(90)
        } else if used >= 0.75 {
            Some(75)
        } else if used >= 0.50 {
            Some(50)
        } else {
            None
        }
    });
    if guard.usage_band != current_usage_band {
        guard.usage_band = None;
    }
    let current_grant_spent = used_fraction
        .map(|used| grant_spent_condition(state, used))
        .unwrap_or(false);
    if !current_grant_spent {
        guard.grant_spent = false;
    }
}

pub fn render_nous_credits_lines(state: &NousCreditsState) -> Vec<String> {
    let mut lines = vec!["Nous credits".to_string(), "Provider: nous".to_string()];

    if let Some(used_fraction) = state.used_fraction() {
        let used_pct = (used_fraction * 100.0).round().clamp(0.0, 100.0) as u64;
        let remaining_pct = 100u64.saturating_sub(used_pct);
        let detail = match (
            &state.subscription_limit_usd,
            state.subscription_usd.as_str(),
        ) {
            (Some(limit), subscription) if !subscription.is_empty() => {
                format!(" - {subscription} of {limit} left")
            }
            _ => String::new(),
        };
        lines.push(format!(
            "Subscription: {remaining_pct}% remaining ({used_pct}% used){detail}"
        ));
    }

    if !state.remaining_usd.is_empty() {
        lines.push(format!("Total usable: {}", state.remaining_usd));
    } else {
        lines.push(format!("Total usable: {} micros", state.remaining_micros));
    }
    if !state.subscription_usd.is_empty() {
        lines.push(format!("Subscription credits: {}", state.subscription_usd));
    }
    if !state.purchased_usd.is_empty() {
        lines.push(format!("Top-up credits: {}", state.purchased_usd));
    }
    if state.rollover_micros > 0 {
        lines.push(format!("Rollover: {} micros", state.rollover_micros));
    }
    if state.tool_pool_micros > 0 || state.tool_pool_gated_off {
        lines.push(format!(
            "Tool pool: {} micros{}",
            state.tool_pool_micros,
            if state.tool_pool_gated_off {
                " (gated off)"
            } else {
                ""
            }
        ));
    }
    if state.depleted() {
        let reason = state
            .disabled_reason
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("paid access paused");
        lines.push(format!("Status: access depleted - {reason}"));
    }
    if let Some(as_of_ms) = state.as_of_ms {
        lines.push(format!("As of: {as_of_ms} ms"));
    }
    lines
}

/// Parsed scalar slot: `None` = header absent, `Some(None)` = present but
/// invalid, `Some(Some(v))` = present and valid.
type ParsedSlot<T> = Option<Option<T>>;

#[derive(Default)]
struct NousHeaderSlots {
    version: ParsedSlot<i64>,
    remaining_micros: ParsedSlot<i64>,
    subscription_micros: ParsedSlot<i64>,
    rollover_micros: ParsedSlot<i64>,
    purchased_micros: ParsedSlot<i64>,
    denominator_kind: ParsedSlot<&'static str>,
    paid_access: ParsedSlot<bool>,
    remaining_usd: Option<String>,
    subscription_usd: Option<String>,
    purchased_usd: Option<String>,
    limit_micros: ParsedSlot<i64>,
    limit_usd: Option<String>,
    tool_pool_micros: ParsedSlot<i64>,
    tool_pool_gated_off: ParsedSlot<bool>,
    disabled_reason: Option<String>,
    as_of_ms: ParsedSlot<i64>,
}

impl NousHeaderSlots {
    fn insert_nous_field(&mut self, rest: &str, value: &str) {
        if let Some(credits_key) = strip_ascii_prefix(rest, "credits-") {
            self.insert_credits_field(credits_key, value);
        } else if let Some(pool_key) = strip_ascii_prefix(rest, "tool-pool-") {
            if pool_key.eq_ignore_ascii_case("micros") {
                self.tool_pool_micros = Some(parse_nonnegative_i64(value));
            } else if pool_key.eq_ignore_ascii_case("gated-off") {
                self.tool_pool_gated_off = Some(parse_bool_string(value));
            }
        }
    }

    fn insert_credits_field(&mut self, suffix: &str, value: &str) {
        const MAX_LEN: usize = 25;
        if suffix.len() > MAX_LEN {
            return;
        }
        let mut lower = [0u8; MAX_LEN];
        for (dst, &src) in lower.iter_mut().zip(suffix.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        match &lower[..suffix.len()] {
            b"version" => self.version = Some(parse_i64(value)),
            b"remaining-micros" => self.remaining_micros = Some(parse_nonnegative_i64(value)),
            b"subscription-micros" => self.subscription_micros = Some(parse_i64(value)),
            b"rollover-micros" => self.rollover_micros = Some(parse_nonnegative_i64(value)),
            b"purchased-micros" => self.purchased_micros = Some(parse_nonnegative_i64(value)),
            b"denominator-kind" => self.denominator_kind = Some(parse_denominator_kind(value)),
            b"paid-access" => self.paid_access = Some(parse_bool_string(value)),
            b"remaining-usd" => self.remaining_usd = Some(value.to_string()),
            b"subscription-usd" => self.subscription_usd = Some(value.to_string()),
            b"purchased-usd" => self.purchased_usd = Some(value.to_string()),
            b"subscription-limit-micros" => self.limit_micros = Some(parse_nonnegative_i64(value)),
            b"subscription-limit-usd" => self.limit_usd = Some(value.to_string()),
            b"disabled-reason" => {
                self.disabled_reason = (!value.is_empty()).then(|| value.to_string());
            }
            b"as-of-ms" => self.as_of_ms = Some(parse_nonnegative_i64(value)),
            _ => {}
        }
    }

    fn into_state(self) -> Option<NousCreditsState> {
        let version = self.version.flatten()?;
        if version != 1 {
            tracing::warn!(version, "unsupported Nous credits header schema version");
            return None;
        }
        let (subscription_limit_micros, subscription_limit_usd) =
            parse_subscription_limit(self.limit_micros, self.limit_usd)?;
        Some(NousCreditsState {
            version,
            remaining_micros: self.remaining_micros.flatten()?,
            remaining_usd: optional_usd(self.remaining_usd)?,
            subscription_micros: self.subscription_micros.flatten()?,
            subscription_usd: optional_usd(self.subscription_usd)?,
            subscription_limit_micros,
            subscription_limit_usd,
            rollover_micros: self.rollover_micros.flatten()?,
            purchased_micros: self.purchased_micros.flatten()?,
            purchased_usd: optional_usd(self.purchased_usd)?,
            tool_pool_micros: optional_slot(self.tool_pool_micros)?.unwrap_or(0),
            tool_pool_gated_off: optional_slot(self.tool_pool_gated_off)?.unwrap_or(false),
            denominator_kind: self.denominator_kind.flatten()?.to_string(),
            paid_access: self.paid_access.flatten()?,
            disabled_reason: self.disabled_reason,
            as_of_ms: optional_slot(self.as_of_ms)?,
            captured_at_ms: jiff::Timestamp::now().as_millisecond(),
        })
    }
}

pub fn parse_nous_credits_headers<I, K, V>(headers: I) -> Option<NousCreditsState>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut slots = NousHeaderSlots::default();
    for (key, value) in headers {
        if let Some(rest) = strip_ascii_prefix(key.as_ref().trim(), "x-nous-") {
            slots.insert_nous_field(rest, value.as_ref().trim());
        }
    }
    slots.into_state()
}

fn optional_slot<T>(slot: ParsedSlot<T>) -> Option<Option<T>> {
    match slot {
        None => Some(None),
        Some(parsed) => parsed.map(Some),
    }
}

fn strip_ascii_prefix<'a>(text: &'a str, ascii_prefix: &str) -> Option<&'a str> {
    let prefix_bytes = ascii_prefix.as_bytes();
    let head = text.as_bytes().get(..prefix_bytes.len())?;
    head.eq_ignore_ascii_case(prefix_bytes)
        .then(|| &text[prefix_bytes.len()..])
}

fn parse_i64(raw: &str) -> Option<i64> {
    raw.parse::<i64>().ok()
}

fn parse_nonnegative_i64(raw: &str) -> Option<i64> {
    parse_i64(raw).filter(|&value| value >= 0)
}

fn parse_denominator_kind(raw: &str) -> Option<&'static str> {
    match raw {
        "subscription_cap" => Some("subscription_cap"),
        "none" => Some("none"),
        _ => None,
    }
}

fn parse_bool_string(raw: &str) -> Option<bool> {
    match raw {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn parse_subscription_limit(
    limit_micros: ParsedSlot<i64>,
    limit_usd: Option<String>,
) -> Option<(Option<i64>, Option<String>)> {
    match (limit_micros, limit_usd) {
        (Some(Some(parsed)), Some(usd)) => valid_usd(&usd).then_some((Some(parsed), Some(usd))),
        (Some(None), Some(_)) => None,
        _ => Some((None, None)),
    }
}

fn optional_usd(slot: Option<String>) -> Option<String> {
    let Some(value) = slot.filter(|v| !v.is_empty()) else {
        return Some(String::new());
    };
    valid_usd(&value).then_some(value)
}

fn valid_usd(value: &str) -> bool {
    let bytes = value.as_bytes();
    let bytes = bytes.strip_prefix(b"-").unwrap_or(bytes);
    if bytes.len() < 4 {
        return false;
    }
    let dot = bytes.len() - 3;
    bytes[dot] == b'.'
        && bytes[dot + 1].is_ascii_digit()
        && bytes[dot + 2].is_ascii_digit()
        && bytes[..dot].iter().all(u8::is_ascii_digit)
}

#[cfg(test)]
#[path = "credits_tests.rs"]
mod tests;
