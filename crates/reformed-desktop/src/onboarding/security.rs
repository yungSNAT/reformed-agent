//! Zeroization-aware credential buffer and WHATWG URL policy validators for onboarding.

use std::any::TypeId;
use std::net::Ipv4Addr;
use std::ops::Range;

use eframe::egui::text::CharIndex;
use eframe::egui::TextBuffer;
use zeroize::{Zeroize as _, Zeroizing};

/// Zeroization-aware `egui::TextBuffer` that explicitly zeroizes the previous
/// backing allocation on every insert, delete, replacement, or clear.
#[derive(Default)]
pub(crate) struct ZeroizingTextBuffer(Zeroizing<String>);

impl ZeroizingTextBuffer {
    pub(crate) fn new() -> Self {
        Self(Zeroizing::new(String::new()))
    }

    pub(crate) fn clear_zeroized(&mut self) {
        self.0.as_mut().zeroize();
        self.0.clear();
    }

    pub(crate) fn replace_zeroized(&mut self, value: &str) {
        let mut next = Zeroizing::new(String::with_capacity(value.len()));
        next.push_str(value);
        self.clear_zeroized();
        self.0 = next;
    }
}

impl TextBuffer for ZeroizingTextBuffer {
    fn is_mutable(&self) -> bool {
        true
    }

    fn as_str(&self) -> &str {
        self.0.as_str()
    }

    fn insert_text(&mut self, text: &str, char_index: CharIndex) -> usize {
        let byte_idx: usize = self.byte_index_from_char_index(char_index).into();
        let mut next = Zeroizing::new(String::with_capacity(self.0.len() + text.len()));
        next.push_str(&self.0[..byte_idx]);
        next.push_str(text);
        next.push_str(&self.0[byte_idx..]);
        self.clear_zeroized();
        self.0 = next;
        text.chars().count()
    }

    fn delete_char_range(&mut self, char_range: Range<CharIndex>) {
        let byte_start: usize = self.byte_index_from_char_index(char_range.start).into();
        let byte_end: usize = self.byte_index_from_char_index(char_range.end).into();
        let mut next = Zeroizing::new(String::with_capacity(
            self.0
                .len()
                .saturating_sub(byte_end.saturating_sub(byte_start)),
        ));
        next.push_str(&self.0[..byte_start]);
        next.push_str(&self.0[byte_end..]);
        self.clear_zeroized();
        self.0 = next;
    }

    fn type_id(&self) -> TypeId {
        TypeId::of::<Self>()
    }
}

/// Strict loopback HTTP(S) URL check (`localhost`, canonical `127.0.0.0/8`, or `[::1]`).
pub fn is_strict_loopback_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some((parsed, raw_authority)) = parse_clean_http_url(trimmed) else {
        return false;
    };
    match parsed.host() {
        Some(url::Host::Domain(dom)) => {
            dom.eq_ignore_ascii_case("localhost")
                && raw_host_without_port(raw_authority).eq_ignore_ascii_case("localhost")
        }
        Some(url::Host::Ipv4(ip)) => {
            let raw_host = raw_host_without_port(raw_authority);
            ip.is_loopback()
                && raw_host
                    .parse::<Ipv4Addr>()
                    .is_ok_and(|raw_ip| raw_ip == ip && raw_host == ip.to_string())
        }
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

pub(crate) fn is_valid_http_endpoint_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some((parsed, _)) = parse_clean_http_url(trimmed) else {
        return false;
    };
    parsed.host().is_some()
}

fn parse_clean_http_url(trimmed: &str) -> Option<(url::Url, &str)> {
    let after_scheme = trimmed
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("http://"))
        .map(|_| &trimmed[7..])
        .or_else(|| {
            trimmed
                .get(..8)
                .filter(|p| p.eq_ignore_ascii_case("https://"))
                .map(|_| &trimmed[8..])
        })?;

    let raw_authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if raw_authority.is_empty()
        || raw_authority.ends_with(':')
        || raw_authority.contains('@')
        || raw_authority.contains('\\')
        || raw_authority.contains('%')
        || raw_authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    Some((parsed, raw_authority))
}

fn raw_host_without_port(authority: &str) -> &str {
    match authority.split_once(':') {
        Some((h, _)) => h,
        None => authority,
    }
}
