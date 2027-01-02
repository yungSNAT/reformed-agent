// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

fn ref_slack_matches(text: &str, configured: &[String]) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    let sources: Vec<String> = configured
        .iter()
        .flat_map(|pattern| parse_slack_mention_pattern_values(pattern))
        .collect();
    sources.into_iter().any(|pattern| {
        RegexBuilder::new(&pattern)
            .case_insensitive(true)
            .build()
            .is_ok_and(|re| re.is_match(text))
    })
}

#[test]
fn slack_cached_mentions_match_reference_over_1000_messages_and_100kb() {
    let configured = vec![
        "[invalid".to_string(),
        r"^\s*chompy\b".to_string(),
        r"@hermes".to_string(),
        "カフェ".to_string(),
        r"\bassistant\b".to_string(),
    ];

    for i in 0..1_000 {
        let text = match i % 5 {
            0 => format!("Routine Slack thread message #{i}"),
            1 => format!("  CHOMPY status #{i}"),
            2 => format!("ping @HeRmEs #{i}"),
            3 => format!("lunch at カフェ #{i}"),
            _ => "   ".to_string(),
        };
        assert_eq!(
            slack_message_matches_mention_patterns(&text, &configured),
            ref_slack_matches(&text, &configured),
            "mismatch at iteration {i}"
        );
    }

    let huge_miss = "ordinary slack channel update ".repeat(3_500);
    assert!(!slack_message_matches_mention_patterns(
        &huge_miss,
        &configured
    ));
    let huge_hit = format!("{huge_miss} ASSISTANT");
    assert!(slack_message_matches_mention_patterns(
        &huge_hit,
        &configured
    ));
}

#[test]
fn slack_mention_cache_handles_env_fallback_invalidation_and_configured_isolation() {
    let configured = vec!["wake_word_isolated".to_string()];
    let compiled = cached_slack_mention_patterns_with(&configured, || {
        panic!("configured patterns must not consult env fallback")
    });
    assert_eq!(compiled.len(), 1);
    let hit = cached_slack_mention_patterns_with(&configured, || {
        panic!("cached configured patterns must not consult env fallback")
    });
    assert!(Arc::ptr_eq(&compiled, &hit));

    // Use a distinct empty-parsing configured slice to avoid contending with &[] env tests.
    let empty_json = vec!["[]".to_string()];
    let first = cached_slack_mention_patterns_with(&empty_json, || Some("alpha, beta".into()));
    let second = cached_slack_mention_patterns_with(&empty_json, || Some("alpha, beta".into()));
    assert!(Arc::ptr_eq(&first, &second));
    assert!(first.iter().any(|re| re.is_match("BETA")));

    let updated = cached_slack_mention_patterns_with(&empty_json, || Some("gamma".into()));
    assert!(!Arc::ptr_eq(&first, &updated));
    assert!(updated.iter().any(|re| re.is_match("GAMMA")));
    assert!(!updated.iter().any(|re| re.is_match("BETA")));

    let cleared = cached_slack_mention_patterns_with(&empty_json, || None);
    assert!(cleared.is_empty());
}

#[test]
fn slack_mention_cache_evicts_cleanly_past_capacity() {
    for i in 0..(SLACK_MENTION_CACHE_CAPACITY + 8) {
        let patterns = vec![format!(r"\buniq_slack_pat_{i}\b")];
        assert!(slack_message_matches_mention_patterns(
            &format!("say uniq_slack_pat_{i} now"),
            &patterns
        ));
        assert!(!slack_message_matches_mention_patterns(
            "unrelated text",
            &patterns
        ));
    }
    let cache_len = SLACK_MENTION_PATTERN_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    assert!(cache_len <= SLACK_MENTION_CACHE_CAPACITY);
}

#[test]
fn slack_message_is_addressed_handles_bot_mentions_and_overlap() {
    let patterns = vec!["wakebot".to_string()];
    assert!(slack_message_is_addressed("hi <@U123>!", Some("U123"), &[]));
    assert!(slack_message_is_addressed(
        "nested <@<@U123> ok",
        Some("U123"),
        &[]
    ));
    assert!(!slack_message_is_addressed(
        "prefix <@U1234> mismatch",
        Some("U123"),
        &[]
    ));
    assert!(slack_message_is_addressed(
        "hey WAKEBOT",
        Some("   "),
        &patterns
    ));
    assert!(!slack_message_is_addressed("   ", Some("U123"), &patterns));
}
