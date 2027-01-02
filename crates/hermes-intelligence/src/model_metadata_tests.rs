// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Exhaustive parity, edge-case, and concurrency tests for cached model
//! metadata lookups in [`super`].

use std::thread;

use super::*;

fn reference_get_model_info(model_name: &str) -> Option<ModelInfo> {
    let lower = model_name.to_lowercase();
    let models = known_models();
    let mut best: Option<&ModelInfo> = None;
    let mut best_len = 0;
    for info in &models {
        let key = info.name.to_lowercase();
        if lower.contains(&key) && key.len() > best_len {
            best = Some(info);
            best_len = key.len();
        }
    }
    best.cloned()
}

fn reference_get_model_context_length(model: &str) -> u64 {
    let model_lower = model.to_lowercase();
    if let Some(info) = reference_get_model_info(model) {
        return info.context_window;
    }
    let mut entries: Vec<_> = DEFAULT_CONTEXT_LENGTHS.to_vec();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.0.len()));
    for (key, length) in entries {
        if model_lower.contains(key) {
            return length;
        }
    }
    DEFAULT_FALLBACK_CONTEXT
}

fn assert_full_parity(model: &str) {
    let expected_info = reference_get_model_info(model);
    let actual_info = get_model_info(model);
    assert_eq!(
        actual_info
            .as_ref()
            .map(|m| (&m.name, &m.provider, m.context_window, m.max_output_tokens)),
        expected_info.as_ref().map(|m| (
            &m.name,
            &m.provider,
            m.context_window,
            m.max_output_tokens
        )),
        "get_model_info mismatch for {model:?}"
    );
    assert_eq!(
        get_model_context_length(model),
        reference_get_model_context_length(model),
        "get_model_context_length mismatch for {model:?}"
    );
    assert_eq!(
        supports_vision(model),
        expected_info.as_ref().is_some_and(|m| m.supports_vision),
        "supports_vision mismatch for {model:?}"
    );
    assert_eq!(
        supports_tools(model),
        expected_info.as_ref().is_none_or(|m| m.supports_tools),
        "supports_tools mismatch for {model:?}"
    );
    assert_eq!(
        max_output_tokens(model),
        expected_info.and_then(|m| m.max_output_tokens),
        "max_output_tokens mismatch for {model:?}"
    );
}

#[test]
fn cached_lookup_matches_reference_for_all_known_and_default_entries() {
    for info in known_models() {
        assert_full_parity(&info.name);
        assert_full_parity(&info.name.to_uppercase());
        assert_full_parity(&format!("provider/{}:latest", info.name));
    }
    for &(key, _) in DEFAULT_CONTEXT_LENGTHS {
        assert_full_parity(key);
        assert_full_parity(&key.to_uppercase());
        assert_full_parity(&format!("vendor/{key}-preview"));
    }
}

#[test]
fn handles_ascii_stack_limit_unicode_and_mask_false_positives() {
    let long_upper_hit = format!("{}/GPT-4O", "A".repeat(STACK_LOWER_LIMIT + 16));
    let long_upper_miss = format!("{}/UNKNOWN-XYZ", "Z".repeat(STACK_LOWER_LIMIT + 16));
    let exact_stack_hit = format!("{}/GPT-4O", "X".repeat(STACK_LOWER_LIMIT - 7));

    for case in [
        "",
        "unknown-model-xyz",
        "UNKNOWN-MODEL-XYZ",
        // Contains every byte of "gpt-4o" in scrambled order (exercises bitmask false-positive path).
        "4o-gpt",
        "4O-GPT",
        "MiniMax-M3.1-Flash",
        "GROK-4-1-FAST",
        "solar-pro3",
        "SOLAR-PRO3",
        // Non-ASCII: Kelvin sign U+212A lowercases to ASCII 'k', matching "kimi".
        "\u{212A}imi-preview",
        "ÜBER/GPT-4O",
        "ÜBER/UNKNOWN-MODEL",
        exact_stack_hit.as_str(),
        long_upper_hit.as_str(),
        long_upper_miss.as_str(),
    ] {
        assert_full_parity(case);
    }
    assert_eq!(get_model_context_length("\u{212A}imi-preview"), 262_144);
    assert_eq!(get_model_context_length("4o-gpt"), DEFAULT_FALLBACK_CONTEXT);
}

#[test]
fn concurrent_metadata_lookups_are_consistent_across_threads() {
    let handles: Vec<_> = (0..8)
        .map(|_| {
            thread::spawn(|| {
                for _ in 0..250 {
                    assert_eq!(get_model_context_length("gpt-4o"), 128_000);
                    assert_eq!(get_model_context_length("GROK-4-1-FAST"), 2_000_000);
                    assert_eq!(
                        get_model_context_length("unknown-model"),
                        DEFAULT_FALLBACK_CONTEXT
                    );
                    assert!(supports_vision("CLAUDE-OPUS-4-6"));
                    assert!(!supports_vision("solar-pro3"));
                    assert_eq!(max_output_tokens("o3-mini"), Some(100_000));
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("thread finished");
    }
}
