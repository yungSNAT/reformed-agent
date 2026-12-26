// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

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
