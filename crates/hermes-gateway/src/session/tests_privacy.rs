use std::sync::{Arc, Mutex};

use super::pii_cache::{cached_regex, get_or_insert_regex, BoundedRegexStore, MAX_CACHED_PATTERNS};
use super::{default_redaction_rules, redact_pii, RedactionRule};

#[test]
fn test_redact_pii() {
    let rules = default_redaction_rules();
    let text = "Contact me at john@example.com or call +1-555-123-4567.";
    let redacted = redact_pii(text, &rules);
    assert!(redacted.contains("[EMAIL]"));
    assert!(redacted.contains("[PHONE]"));
    assert!(!redacted.contains("john@example.com"));
}

#[test]
fn test_redact_pii_ssn() {
    let rules = default_redaction_rules();
    let text = "My SSN is 123-45-6789.";
    let redacted = redact_pii(text, &rules);
    assert!(redacted.contains("[SSN]"));
    assert!(!redacted.contains("123-45-6789"));
}

#[test]
fn redact_pii_covers_all_default_rules_invalid_patterns_and_unmatched_text() {
    let rules = default_redaction_rules();
    let plain = "No sensitive identifiers appear in this note.";
    assert_eq!(redact_pii(plain, &rules), plain);

    let full = "card 4111-2222-3333-4444 ip 192.0.2.15 mail a@b.co";
    let redacted = redact_pii(full, &rules);
    assert!(redacted.contains("[CREDIT_CARD]"));
    assert!(redacted.contains("[IP_ADDR]"));
    assert!(redacted.contains("[EMAIL]"));

    let custom = [
        RedactionRule::new("invalid", "[unclosed", "[BROKEN]"),
        RedactionRule::new("ticket", r"TKT-\d{4}", "[TICKET]"),
    ];
    assert_eq!(redact_pii("see TKT-1234", &custom), "see [TICKET]");
    assert_eq!(redact_pii("see TKT-5678", &custom), "see [TICKET]");
}

#[test]
fn bounded_regex_store_caches_evicts_and_handles_edge_cases() {
    let mut zero = BoundedRegexStore::new(0);
    zero.insert("abc", None);
    assert_eq!(zero.len(), 0);

    let store = Mutex::new(BoundedRegexStore::new(2));
    let first = get_or_insert_regex(&store, r"alpha-\d+").expect("valid alpha regex");
    assert!(first.is_match("alpha-7"));
    let second_hit = get_or_insert_regex(&store, r"alpha-\d+").expect("cached alpha regex");
    assert!(second_hit.is_match("alpha-9"));

    assert!(get_or_insert_regex(&store, "[invalid").is_none());
    assert_eq!(store.lock().expect("store lock").len(), 2);

    // Duplicate insert is a no-op and does not evict existing entries.
    store.lock().expect("store lock").insert("[invalid", None);
    assert_eq!(store.lock().expect("store lock").len(), 2);

    // Inserting a 3rd distinct pattern evicts the oldest entry (alpha-\d+).
    let third = get_or_insert_regex(&store, r"beta-\d+").expect("valid beta regex");
    assert!(third.is_match("beta-3"));
    let guard = store.lock().expect("store lock");
    assert_eq!(guard.len(), 2);
    assert!(!guard.contains(r"alpha-\d+"));
    assert!(guard.contains("[invalid"));
    assert!(guard.contains(r"beta-\d+"));
}

#[test]
fn bounded_regex_store_recovers_from_poisoned_mutex() {
    let store = Arc::new(Mutex::new(BoundedRegexStore::new(4)));
    let poisoned = Arc::clone(&store);
    let handle = std::thread::spawn(move || {
        let _guard = poisoned.lock().expect("lock before panic");
        panic!("intentional poison for recovery test");
    });
    assert!(handle.join().is_err());

    let re = get_or_insert_regex(&store, r"recovered-\d+")
        .expect("cache should recover from poisoned mutex");
    assert!(re.is_match("recovered-42"));
}

#[test]
fn cached_regex_handles_overflow_past_max_capacity_and_multithreading() {
    for idx in 0..(MAX_CACHED_PATTERNS + 16) {
        let pattern = format!(r"overflow_pat_{idx}_\d+");
        let re = cached_regex(&pattern).expect("valid dynamic pattern");
        assert!(re.is_match(&format!("overflow_pat_{idx}_9")));
    }

    let handles = (0..4)
        .map(|worker| {
            std::thread::spawn(move || {
                let rules = default_redaction_rules();
                let custom = [RedactionRule::new(
                    "worker",
                    format!(r"WRK-{worker}-\d+"),
                    "[WRK]",
                )];
                for _ in 0..8 {
                    let out = redact_pii("user@example.com", &rules);
                    assert_eq!(out, "[EMAIL]");
                    let tag = format!("WRK-{worker}-99");
                    assert_eq!(redact_pii(&tag, &custom), "[WRK]");
                }
            })
        })
        .collect::<Vec<_>>();
    for handle in handles {
        handle.join().expect("worker thread should succeed");
    }
}
