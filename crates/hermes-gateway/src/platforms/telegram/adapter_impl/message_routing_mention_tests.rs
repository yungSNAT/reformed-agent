// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::super::{TelegramAdapter, TelegramConfig, TelegramMessage};

fn adapter_with_patterns(patterns: &[&str]) -> TelegramAdapter {
    let config: TelegramConfig = serde_json::from_value(serde_json::json!({
        "token": "fixture-telegram-token",
        "require_mention": true,
        "mention_patterns": patterns,
    }))
    .expect("valid telegram fixture config");
    TelegramAdapter::new(config).expect("construct telegram adapter")
}

fn group_msg(text: Option<&str>, caption: Option<&str>) -> TelegramMessage {
    serde_json::from_value(serde_json::json!({
        "message_id": 200,
        "chat": { "id": -100999, "type": "supergroup" },
        "from": { "id": 7, "username": "alice", "is_bot": false },
        "text": text,
        "caption": caption,
    }))
    .expect("valid telegram message")
}

fn ref_matches_mention_pattern(patterns: &[&str], msg: &TelegramMessage) -> bool {
    let text = msg.text.as_deref().or(msg.caption.as_deref()).unwrap_or("");
    patterns.iter().any(|pattern| {
        regex::Regex::new(pattern)
            .map(|re| re.is_match(text))
            .unwrap_or(false)
    })
}

#[test]
fn telegram_precompiled_mentions_handle_empty_invalid_and_case_sensitivity() {
    let empty = adapter_with_patterns(&[]);
    assert!(!empty.matches_mention_pattern(&group_msg(Some("hermes"), None)));

    let invalid_only = adapter_with_patterns(&["[unclosed", "(bad"]);
    assert!(!invalid_only.matches_mention_pattern(&group_msg(Some("hermes"), None)));

    let case_sensitive = adapter_with_patterns(&[r"\bHermes\b", r"(?i)\bchompy\b"]);
    assert!(case_sensitive.matches_mention_pattern(&group_msg(Some("Hey Hermes"), None)));
    assert!(!case_sensitive.matches_mention_pattern(&group_msg(Some("hey hermes"), None)));
    assert!(case_sensitive.matches_mention_pattern(&group_msg(None, Some("CHOMPY go"))));

    let matches_empty = adapter_with_patterns(&[r"^$"]);
    assert!(matches_empty.matches_mention_pattern(&group_msg(None, None)));
}

#[test]
fn telegram_precompiled_mentions_match_reference_over_1000_messages_and_100kb() {
    let patterns = [
        "[invalid-regex",
        r"(?i)\bhermes\b",
        r"^@my_bot\b",
        r"カフェ",
        r"^\s*chompy\b",
    ];
    let adapter = adapter_with_patterns(&patterns);

    for i in 0..1_000 {
        let msg = match i % 5 {
            0 => group_msg(Some(&format!("Normal group chatter #{i}")), None),
            1 => group_msg(Some(&format!("Hey HERMES check #{i}")), None),
            2 => group_msg(None, Some(&format!("Photo from カフェ #{i}"))),
            3 => group_msg(Some(&format!("  chompy run #{i}")), None),
            _ => group_msg(Some(&format!("Near miss my_bot and chompyish #{i}")), None),
        };
        assert_eq!(
            adapter.matches_mention_pattern(&msg),
            ref_matches_mention_pattern(&patterns, &msg),
            "mismatch at iteration {i}"
        );
    }

    let huge_miss = "ordinary group chat message ".repeat(3_600);
    assert!(!adapter.matches_mention_pattern(&group_msg(Some(&huge_miss), None)));
    let huge_hit = format!("{huge_miss} カフェ");
    assert!(adapter.matches_mention_pattern(&group_msg(Some(&huge_hit), None)));
}
