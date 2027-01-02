// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Whether a request names repository work and a path.

use hermes_core::Message;

use super::{extract_session_objective, latest_user_content};

const RESEARCH_TERMS: &[&str] = &[
    "research",
    "analyze",
    "analysis",
    "assess",
    "read-only",
    "readonly",
];

/// The lowercased user text and session objective, when either names repo
/// work and either names a path.
pub(super) fn repo_review_request(messages: &[Message]) -> Option<(String, String)> {
    let user = latest_user_content(messages)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let objective = extract_session_objective(messages)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let review_terms = [
        "repo",
        "repository",
        "codebase",
        "review",
        "audit",
        "inspect",
        "diagnose",
        "debug",
        "patch",
        "implement",
        "fix",
        "report",
    ];
    let has_review_signal = review_terms
        .iter()
        .chain(RESEARCH_TERMS)
        .any(|needle| user.contains(needle) || objective.contains(needle));
    let has_path_signal = [&user, &objective]
        .iter()
        .any(|text| text.contains('/') || text.contains(".rs") || text.contains(".py"));
    (has_review_signal && has_path_signal).then_some((user, objective))
}
