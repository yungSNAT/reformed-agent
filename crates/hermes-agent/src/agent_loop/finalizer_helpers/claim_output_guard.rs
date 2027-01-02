// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn objective_eval_score(state: &str) -> f64 {
    match state.trim().to_ascii_lowercase().as_str() {
        "advancing" => 1.0,
        "flat" => 0.5,
        "regressing" => 0.0,
        "unproven" => 0.25,
        _ => 0.4,
    }
}

fn assistant_response_has_execution_evidence(lower: &str) -> bool {
    [
        "file=",
        "path=",
        "cmd=",
        "exists_now=",
        "objective_state=",
        "error:",
        "blocked:",
        "blocker:",
        "run finished",
        "tested",
        "verified",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn detect_execution_required_intent(messages: &[Message]) -> bool {
    let user = latest_user_content(messages)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if user.trim().is_empty() {
        return false;
    }
    let objective = extract_session_objective(messages)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let combined = format!("{} {}", user, objective);
    let action_terms = [
        "proceed",
        "implement",
        "fix",
        "debug",
        "diagnose",
        "run",
        "test",
        "patch",
        "sync",
        "rebuild",
        "verify",
        "connect",
        "integrat",
        "investigate",
        "analyze",
        "review",
    ];
    let has_action = action_terms.iter().any(|needle| combined.contains(needle));
    let has_surface = combined.contains("repo")
        || combined.contains("repository")
        || combined.contains("codebase")
        || combined.contains("contextlattice")
        || combined.contains('/')
        || combined.contains(".rs")
        || combined.contains(".py")
        || combined.contains("session");
    has_action && has_surface
}

fn finalizer_action_execution_requires_retry(
    messages: &[Message],
    assistant_text: &str,
    retry_count: u32,
) -> bool {
    if retry_count >= FINALIZER_ACTION_EXECUTION_MAX_RETRIES {
        return false;
    }
    if !detect_execution_required_intent(messages) {
        return false;
    }
    let lower = assistant_text.to_ascii_lowercase();
    if assistant_response_has_execution_evidence(&lower) {
        return false;
    }
    let deferral_markers = [
        "i will",
        "i'll",
        "let me",
        "i can",
        "i'm going to",
        "proceeding",
        "next i",
        "i should",
        "i would",
    ];
    deferral_markers.iter().any(|needle| lower.contains(needle))
}
