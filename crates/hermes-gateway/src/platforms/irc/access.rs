// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Sender admission by `nick!user@host` mask.

use regex::Regex;

use super::config::IrcConfig;
use super::protocol::extract_nick;

/// Decides which senders may reach the gateway.
///
/// A nickname belongs to whoever holds it at the moment, so entries match the whole
/// server-supplied prefix. Bare nicknames count only with `allow_unverified_nicks`.
pub(super) struct SenderFilter {
    masks: Vec<Regex>,
    nicks: Vec<String>,
    allow_all: bool,
    ignored: usize,
}

impl SenderFilter {
    pub(super) fn from_config(config: &IrcConfig) -> Self {
        let mut filter = Self {
            masks: Vec::new(),
            nicks: Vec::new(),
            allow_all: config.allow_all_users,
            ignored: 0,
        };
        for entry in &config.allowed_users {
            if let Some(mask) = compile_mask(entry) {
                filter.masks.push(mask);
            } else if config.allow_unverified_nicks && !entry.contains(['!', '@']) {
                filter.nicks.push(entry.clone());
            } else {
                filter.ignored += 1;
            }
        }
        filter
    }

    /// Number of configured entries that can never match.
    pub(super) fn ignored(&self) -> usize {
        self.ignored
    }

    pub(super) fn admits(&self, prefix: &str) -> bool {
        if self.allow_all {
            return true;
        }
        let nick = extract_nick(prefix);
        if self.nicks.iter().any(|n| n.eq_ignore_ascii_case(nick)) {
            return true;
        }
        let sender = prefix.to_ascii_lowercase();
        is_full_identity(&sender) && self.masks.iter().any(|mask| mask.is_match(&sender))
    }
}

/// True for exactly `nick!user@host` with every part present.
fn is_full_identity(text: &str) -> bool {
    let Some((nick, address)) = text.split_once('!') else {
        return false;
    };
    let Some((user, host)) = address.split_once('@') else {
        return false;
    };
    [nick, user, host]
        .iter()
        .all(|part| !part.is_empty() && !part.contains(['!', '@']))
}

/// Compile a mask whose wildcards cannot cross the `!` and `@` separators.
fn compile_mask(entry: &str) -> Option<Regex> {
    if !is_full_identity(entry) {
        return None;
    }
    let pattern = regex::escape(&entry.to_ascii_lowercase())
        .replace(r"\*", "[^!@]*")
        .replace(r"\?", "[^!@]");
    Regex::new(&format!("^{pattern}$")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(entries: &[&str], allow_unverified_nicks: bool) -> SenderFilter {
        let config = serde_json::json!({
            "server": "irc.example.test", "channel": "#test",
            "allowed_users": entries, "allow_unverified_nicks": allow_unverified_nicks,
        });
        SenderFilter::from_config(&serde_json::from_value(config).expect("IRC config"))
    }

    #[test]
    fn masks_match_the_whole_prefix_with_wildcards() {
        for (mask, sender, admitted) in [
            ("alice!*@trusted.example", "alice!a@trusted.example", true),
            ("Alice!A@Trusted.Example", "aLICE!a@tRUSTED.example", true),
            ("alice!*@trusted.example", "alice!a@evil.example", false),
            ("alice!*@trusted.example", "malice!a@trusted.example", false),
            (
                "alice!*@trusted.example",
                "alice!a@trusted.example.evil",
                false,
            ),
            ("alice!*@trusted.example", "alice!a@trustedXexample", false),
            ("al?ce!a@*.example", "alice!a@h.example", true),
            ("al?ce!a@*.example", "alce!a@h.example", false),
            (
                "*!*@trusted.example",
                "mallory!alice@evil@trusted.example",
                false,
            ),
            ("*!*@trusted.example", "mallory!a!b@trusted.example", false),
            ("a[b]!u@h", "a[b]!u@h", true),
            ("a[b]!u@h", "ab!u@h", false),
        ] {
            assert_eq!(
                filter(&[mask], false).admits(sender),
                admitted,
                "{mask} {sender}"
            );
        }
    }

    #[test]
    fn missing_or_partial_prefixes_never_match_a_mask() {
        let everyone = filter(&["*!*@*"], true);
        assert!(everyone.admits("alice!a@h"));
        for partial in [
            "", "alice", "alice!a", "alice@h", "!a@h", "alice!@h", "alice!a@",
        ] {
            assert!(!everyone.admits(partial), "{partial:?}");
        }
    }

    #[test]
    fn bare_and_partial_entries_are_counted_and_match_nothing() {
        let entries = ["alice", "bob@h", "carol!c", "dave!d@h", "*"];
        let strict = filter(&entries, false);
        assert_eq!(strict.ignored(), 4);
        for sender in ["alice", "alice!a@h", "bob!b@h", "carol!c@h", "*!a@h"] {
            assert!(!strict.admits(sender), "{sender}");
        }
        assert!(strict.admits("dave!d@h"));

        let relaxed = filter(&entries, true);
        assert_eq!(relaxed.ignored(), 2);
        assert!(relaxed.admits("ALICE!a@anywhere") && relaxed.admits("alice"));
        assert!(!relaxed.admits("bob!b@h") && !relaxed.admits("erin!e@h"));
    }

    #[test]
    fn an_empty_list_denies_everyone() {
        assert!(!filter(&[], true).admits("alice!a@h"));
        assert!(!filter(&[], false).admits(""));
    }
}
