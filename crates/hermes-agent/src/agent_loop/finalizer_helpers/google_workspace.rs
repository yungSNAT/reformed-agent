// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn google_workspace_auth_blocker_mutation_guard(
    messages: &[Message],
    tool_calls: &[ToolCall],
) -> Option<&'static str> {
    if !detect_google_workspace_intent(messages)
        || !history_includes_google_workspace_auth_blocker(messages)
    {
        return None;
    }
    let attempts_mutation = tool_calls.iter().any(|call| {
        let name = call.function.name.as_str();
        let args = call.function.arguments.to_ascii_lowercase();
        matches!(
            name,
            "write_file" | "patch" | "apply_patch" | "skill_manage"
        ) || args.contains("--client-secret")
            || args.contains("--auth-url")
            || args.contains("--auth-code")
            || args.contains("google_client_secret.json")
            || args.contains("simulated")
            || args.contains("fake")
            || args.contains("dummy")
    });
    attempts_mutation.then_some(
        "[SYSTEM] Google Workspace auth blocker already observed. This request is a read-only Gmail backfill, not a setup flow. \
         Do not create simulated OAuth clients, write credential files, patch skills, run `--client-secret`, run `--auth-url`, or run `--auth-code`. \
         Report the exact NOT_AUTHENTICATED/no-token command output and next legitimate setup command for the user.",
    )
}
