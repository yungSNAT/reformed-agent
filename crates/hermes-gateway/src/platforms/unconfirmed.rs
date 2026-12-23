//! Failed sends that may have reached the chat all the same.

use hermes_core::errors::GatewayError;

/// Report whether a failed send may have reached the chat all the same.
///
/// Adapters say so with one of 2 wordings in their error text, and only those count. The kind of
/// error proves nothing: some adapters also return `ConnectionFailed` after connecting.
pub(crate) fn may_have_arrived(error: &GatewayError) -> bool {
    let text = error.to_string();
    text.contains("already delivered") || text.contains("may have been delivered")
}

/// Build the error for a message that was handed over but not confirmed.
#[cfg(any(feature = "email", feature = "weixin"))]
pub(super) fn unconfirmed_send(reason: &str) -> GatewayError {
    GatewayError::SendFailed(format!("{reason}; the message may have been delivered"))
}
