// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Whether a request asks for research about a repository, or only for a
//! value read from one of its files.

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

const PUNCTUATION: [char; 6] = ['.', ',', ':', ';', '?', '!'];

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

/// Whether a repo review request is research: it uses a shared research
/// term or one of `extra`, or asks for a report about the repository.
pub(super) fn repo_research_matches(messages: &[Message], extra: &[&str]) -> bool {
    let Some((user, objective)) = repo_review_request(messages) else {
        return false;
    };
    let combined = format!("{user} {objective}");
    RESEARCH_TERMS
        .iter()
        .chain(extra)
        .any(|needle| combined.contains(needle))
        || asks_for_repo_report(&user)
        || asks_for_repo_report(&objective)
}

fn scope(word: &str) -> bool {
    matches!(
        word.strip_suffix("-wide")
            .or_else(|| word.strip_suffix("'s"))
            .or_else(|| word.strip_suffix("’s"))
            .unwrap_or(word),
        "repo"
            | "repos"
            | "repository"
            | "repositories"
            | "codebase"
            | "codebases"
            | "project"
            | "projects"
            | "crate"
            | "crates"
            | "workspace"
            | "workspaces"
            | "monorepo"
            | "monorepos"
    )
}

fn scoped(word: &str) -> bool {
    scope(word.trim_end_matches(PUNCTUATION))
}

fn determiner(word: &str) -> bool {
    matches!(word, "the" | "this" | "our" | "whole" | "entire")
}

fn location(word: &str) -> bool {
    matches!(word, "in" | "inside" | "within" | "from" | "under")
}

/// A word between a repository and its report: "repo code quality report".
fn modifier(word: &str) -> bool {
    // Report topics are open-ended. Stop at a new clause or a file path.
    !matches!(
        word,
        "and" | "then" | "but" | "or" | "only" | "just" | "simply"
    ) && !report(word)
        && !location(word)
        && word
            .split('-')
            .all(|part| !part.is_empty() && part.chars().all(char::is_alphabetic))
}

fn report(word: &str) -> bool {
    matches!(
        word.trim_end_matches(PUNCTUATION),
        "report" | "reports" | "reporting"
    )
}

/// A report about a repository needs a plan. Reporting a value from a file
/// does not.
pub(super) fn asks_for_repo_report(text: &str) -> bool {
    let text = text.replace("code base", "codebase");
    let mut words = text.split_whitespace();
    let mut after_location = false;
    let mut named_report = false;
    while let Some(word) = words.next() {
        if report(word) && (named_report || subject_is_repo(words.clone())) {
            return true;
        }
        // "In this repo report the value" names a location, not a repo report.
        // "and" joins modifiers but not clauses: "repo health and quality report".
        let joins_modifier = word == "and" && words.clone().next().is_some_and(modifier);
        named_report = (scope(word) && !after_location)
            || (named_report && (modifier(word) || joins_modifier));
        if !determiner(word) {
            after_location = location(word);
        }
    }
    false
}

/// Whether the words after a report word make the repository its subject.
fn subject_is_repo<'a>(rest: impl Iterator<Item = &'a str> + Clone) -> bool {
    let mut subject =
        rest.filter(|w| !determiner(w) && !matches!(*w, "on" | "about" | "across" | "for"));
    let first = subject.clone().next();
    if first.is_some_and(scoped) {
        return true;
    }
    if first.is_some_and(|w| matches!(w, "how" | "what" | "why" | "whether")) {
        return clause_names_repo(subject);
    }
    // In "report on the overall health of the repo", the subject can
    // contain several words. Stop at the next report or clause.
    let link = subject.find(|w| *w == "of" || report(w) || w.ends_with(PUNCTUATION));
    link == Some("of") && subject.next().is_some_and(scoped)
}

/// In "report how the repo handles errors" the repository is the subject.
/// In "report what the value is in this repo" it is only a location.
fn clause_names_repo<'a>(clause: impl Iterator<Item = &'a str>) -> bool {
    let mut placed = false;
    for word in clause {
        if !placed && scoped(word) {
            return true;
        }
        if report(word) || word.ends_with(PUNCTUATION) {
            return false;
        }
        placed = location(word);
    }
    false
}
