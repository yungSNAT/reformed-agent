// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use hermes_core::Message;

use super::repo_report_intent::repo_review_request;
use super::SESSION_OBJECTIVE_PREFIX;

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
