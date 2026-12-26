// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use hermes_core::Message;

use super::repo_report_intent::{asks_for_repo_report, repo_research_matches, repo_review_request};
use super::{
    detect_research_evidence_intent, exploratory_problem_solving_system_hint,
    SESSION_OBJECTIVE_PREFIX,
};

fn session(objective: &str, user: &str) -> Vec<Message> {
    vec![
        Message::system(format!("{SESSION_OBJECTIVE_PREFIX}{objective}")),
        Message::user(user),
    ]
}

#[test]
fn a_review_request_needs_a_review_word_and_a_path() {
    let request = |user: &str| repo_review_request(&[Message::user(user)]);
    let lowered = |user: &str, objective: &str| {
        Some((user.to_ascii_lowercase(), objective.to_ascii_lowercase()))
    };
    assert_eq!(request("Review src/lib"), lowered("Review src/lib", ""));
    assert_eq!(request("Review main.rs"), lowered("Review main.rs", ""));
    assert_eq!(request("Assess main.py"), lowered("Assess main.py", ""));
    assert_eq!(request("Review the code"), None);
    assert_eq!(request("Read src/lib.rs"), None);
    assert_eq!(
        repo_review_request(&session("Audit the code.", "Start at src/lib.rs.")),
        lowered("Start at src/lib.rs.", "Audit the code.")
    );
    assert_eq!(
        repo_review_request(&session("Start at src/lib.rs.", "Audit the code.")),
        lowered("Audit the code.", "Start at src/lib.rs.")
    );
}

#[test]
fn research_matches_terms_extras_and_repo_reports() {
    let user = |text: &str, extra: &[&str]| repo_research_matches(&[Message::user(text)], extra);
    assert!(!user("Research the code.", &[]));
    assert!(user("Research src/lib.rs.", &[]));
    assert!(!user("Patch src/lib.rs and explore.", &[]));
    assert!(user("Patch src/lib.rs and explore.", &["explore"]));
    assert!(user("Write a repo report from src/lib.rs.", &[]));
    assert!(repo_research_matches(
        &session("Write a repo report.", "Start at src/lib.rs."),
        &[]
    ));
}

#[test]
fn a_report_on_a_project_crate_or_workspace_is_a_repo_report() {
    for scope in [
        "project",
        "projects",
        "crate",
        "crates",
        "workspace",
        "workspaces",
        "monorepo",
        "monorepos",
        "repos",
        "repositories",
        "codebases",
        "code base",
    ] {
        let prompt = format!("write a report on this {scope}, starting at src/lib.rs.");
        assert!(asks_for_repo_report(&prompt), "{prompt}");
    }
}

#[test]
fn report_word_forms_and_clauses_about_the_repo_are_repo_reports() {
    for prompt in [
        "reporting on the repo's error handling, start at src/lib.rs.",
        "reports on the repo, starting at src/lib.rs.",
        "report: the repo's error handling, from src/lib.rs.",
        "write a repo report: start at src/lib.rs.",
        "write the repo reports from src/lib.rs.",
        "report about how the repo handles errors, from src/lib.rs.",
        "report how the codebase handles errors.",
        "report why the crate panics.",
        "report whether the workspace builds.",
        "report about the repo from src/lib.rs.",
        "report across the codebase from src/lib.rs.",
        "write a report on the whole repo, starting at src/lib.rs.",
        "write a repository code quality report starting at src/lib.rs.",
        "write a repository health and quality report starting at src/lib.rs.",
    ] {
        assert!(asks_for_repo_report(prompt), "{prompt}");
    }
}

#[test]
fn a_value_report_or_a_repo_location_is_not_a_repo_report() {
    for prompt in [
        "read the status report in src/lib.rs.",
        "read the quality report in src/lib.rs.",
        "read the repo and report the value from src/lib.rs.",
        "read the repo health and then report the value from src/lib.rs.",
        "inside the repo report the value from src/lib.rs.",
        "within this repo report the value from src/lib.rs.",
        "under the repo report the value from src/lib.rs.",
        "report what the value is in this repo.",
        "report how the value inside the crate is set.",
        "report how the value is set, then audit the repo.",
        "report how the value is set",
        "report what the report says about the repo.",
    ] {
        assert!(!asks_for_repo_report(prompt), "{prompt}");
    }
}

#[test]
fn value_requests_that_still_count_as_repo_reports() {
    // Known over-matches. Changing one of these should be deliberate.
    for prompt in [
        "report the repository url from src/lib.rs.",
        "report the repo's msrv from src/lib.rs.",
        "read the repo report in docs/report.md and give me the date.",
        "using this repo report the value from src/lib.rs.",
    ] {
        assert!(asks_for_repo_report(prompt), "{prompt}");
    }
}

#[test]
fn a_repo_report_in_other_words_keeps_the_research_plan_and_evidence_checks() {
    for prompt in [
        "Write a report on this project, starting at src/lib.rs.",
        "Reporting on the repo's error handling, start at src/lib.rs.",
        "Report about how the repo handles errors, from src/lib.rs.",
    ] {
        let msgs = [Message::user(prompt)];
        assert!(detect_research_evidence_intent(&msgs), "{prompt}");
        assert!(
            exploratory_problem_solving_system_hint(&msgs).is_some(),
            "{prompt}"
        );
    }
}
