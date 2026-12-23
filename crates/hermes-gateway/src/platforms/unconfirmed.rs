//! Failed sends that may have reached the chat all the same.

use hermes_core::errors::GatewayError;

/// Report whether a failed send may have reached the chat all the same.
///
/// Adapters say so with one of 2 wordings in their error text, and only those count. The kind of
/// error proves nothing: some adapters also return `ConnectionFailed` after connecting.
pub(crate) fn may_have_arrived(error: &GatewayError) -> bool {
    let text = error.to_string();
    text.contains("messages already delivered")
        || text.contains("; the message may have been delivered")
}

/// Build the error for a message that was handed over but not confirmed.
#[cfg(any(feature = "email", feature = "weixin"))]
pub(super) fn unconfirmed_send(reason: &str) -> GatewayError {
    GatewayError::SendFailed(format!("{reason}; the message may have been delivered"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_in_similar_words_did_not_arrive() {
        for (reason, arrived) in [
            ("550 Rejected content: already delivered", false),
            ("550 It may have been delivered", false),
            ("timed out; 1 of 2 messages already delivered", true),
            ("timed out; the message may have been delivered", true),
        ] {
            let error = GatewayError::SendFailed(reason.into());
            assert_eq!(may_have_arrived(&error), arrived, "{error}");
        }
    }
}
