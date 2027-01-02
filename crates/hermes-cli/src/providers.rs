// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

pub use hermes_core::providers::*;
use hermes_core::AgentError;

/// Format provider failures only after retry and sign-in decisions have been made.
pub fn agent_error_message(error: &AgentError) -> String {
    match error {
        AgentError::LlmApi(_) | AgentError::AuthFailed(_) => run_error_message(error.to_string()),
        _ => error.to_string(),
    }
}

pub(crate) fn run_error_message(error: String) -> String {
    let detail = error.trim_start_matches("LLM API error: ");
    let Some(response) = detail
        .strip_prefix("API error ")
        .or_else(|| detail.strip_prefix("Bedrock API error "))
    else {
        if detail.starts_with("Authentication failed: Bedrock authorization failed:") {
            return "Bedrock denied access. Check your credentials and model permissions.".into();
        }
        if detail.starts_with("HTTP request failed") {
            if detail.contains("Refused cross-origin redirect") {
                return "The model provider redirected to another site. Check its address.".into();
            }
            return "Could not reach the model provider. Check its address and your connection."
                .into();
        }
        let includes_body = [
            "response failed:",
            "No choices in response (",
            "Empty choices array (",
            "Invalid Bedrock response shape:",
            "Invalid Bedrock ConverseStream shape:",
            "Bedrock model overloaded:",
        ]
        .into_iter()
        .any(|prefix| detail.starts_with(prefix));
        if includes_body || detail.contains(" | failover attempts failed:") {
            return "The model provider could not finish the response. Try again.".into();
        }
        return error;
    };

    // The status is useful, but the response body can contain a whole page or private data.
    let code = response.split([' ', ':']).next().unwrap_or_default();
    let Ok(status) = reqwest::StatusCode::from_bytes(code.as_bytes()) else {
        return "The model provider rejected the request. Check your provider settings.".into();
    };
    let hint = match status.as_u16() {
        401 | 403 => "Check your sign-in and access to this model.",
        429 => "Wait a moment before trying again.",
        500..=599 => "Try again shortly.",
        _ => "Check the model name and provider settings.",
    };
    format!("Model provider returned HTTP {code}. {hint}")
}

#[test]
fn auth_errors_hide_bedrock_response_text_and_keep_sign_in_instructions() {
    use hermes_core::AgentError::AuthFailed;

    let denied = AuthFailed("Bedrock authorization failed: <html>denied</html>".into());
    assert_eq!(
        agent_error_message(&denied),
        "Bedrock denied access. Check your credentials and model permissions."
    );
    let expired = AuthFailed("Run reformed portal to reconnect.".into());
    assert_eq!(agent_error_message(&expired), expired.to_string());
}
