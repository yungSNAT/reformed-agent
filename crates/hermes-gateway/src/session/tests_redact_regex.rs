// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::{
    default_redaction_rules, redact_pii, RedactionRule, CUSTOM_REDACTION_CACHE_CAPACITY,
    CUSTOM_REDACTION_REGEX_CACHE,
};

fn ref_redact_pii(text: &str, rules: &[RedactionRule]) -> String {
    let mut result = text.to_string();
    for rule in rules {
        if let Ok(re) = regex::Regex::new(&rule.pattern) {
            result = re
                .replace_all(&result, rule.replacement.as_str())
                .to_string();
        }
    }
    result
}

#[test]
fn redact_pii_matches_reference_across_clean_pii_unicode_and_near_misses() {
    let rules = default_redaction_rules();
    let sample_email = format!("{}@{}.test", "person", "example");
    let sample_card = format!("{}-{}-{}-{}", "4000", "0000", "0000", "0002");
    let sample_ssn = format!("{}-{}-{}", "000", "00", "0000");
    let sample_ip = format!("{}.{}.{}.{}", "198", "51", "100", "7");
    let sample_phone = format!("+{}-{}-{}-{}", "1", "555", "010", "0199");
    let unicode_card = format!("{}-{}-{}-{}", "١٢٣٤", "٥٦٧٨", "٩٠١٢", "٣٤٥٦");
    let unicode_ssn = format!("{}-{}-{}", "١٢٣", "٤٥", "٦٧٨٩");
    let unicode_ip = format!("{}.{}.{}.{}", "١", "٢", "٣", "٤");
    let unicode_phone = format!("+{}", "١٢٣٤٥٦٧٨٩");

    let cases = [
        String::new(),
        "Completely clean text with zero punctuation or identifiers".to_string(),
        "Near misses @ bare - dash . dot + plus 12-34-567 +123 1.2.3".to_string(),
        format!("email {sample_email} card {sample_card} ssn {sample_ssn}"),
        format!("ip {sample_ip} phone {sample_phone}"),
        format!("unicode {unicode_card} {unicode_ssn} {unicode_ip} {unicode_phone}"),
        "Plain paragraph without secrets. ".repeat(3_000),
    ];

    for input in &cases {
        assert_eq!(
            redact_pii(input, &rules),
            ref_redact_pii(input, &rules),
            "parity mismatch on len={}",
            input.len()
        );
    }
    assert_eq!(redact_pii("keep untouched", &[]), "keep untouched");
}

#[test]
fn redact_pii_supports_custom_replacements_capture_expansion_and_cache_bounds() {
    let mut rules = default_redaction_rules();
    rules[0].replacement = "<MASKED_MAIL>".to_string();
    let mail_text = format!("reach {}@{}.test now", "ops", "example");
    assert_eq!(redact_pii(&mail_text, &rules), "reach <MASKED_MAIL> now");

    let custom = [
        RedactionRule::new("invalid", "[unclosed", "[BROKEN]"),
        RedactionRule::new("capture", r"(REF)-(\d{3})", "$1-XXX"),
    ];
    assert_eq!(redact_pii("id REF-421", &custom), "id REF-XXX");
    assert_eq!(redact_pii("id REF-999", &custom), "id REF-XXX");
    assert_eq!(redact_pii("no match", &custom), "no match");

    for i in 0..(CUSTOM_REDACTION_CACHE_CAPACITY + 8) {
        let rule = [RedactionRule::new(
            "dyn",
            format!(r"CASE-{i}-\d{{2}}"),
            "[CASE]",
        )];
        let text = format!("opened CASE-{i}-42 today");
        assert_eq!(redact_pii(&text, &rule), "opened [CASE] today");
    }
    let cache_len = CUSTOM_REDACTION_REGEX_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    assert!(cache_len <= CUSTOM_REDACTION_CACHE_CAPACITY);
}
