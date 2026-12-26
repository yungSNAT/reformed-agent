// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Same-origin HTTP redirect enforcement for provider clients.
//!
//! Prevents credential headers (`Authorization`, `ChatGPT-Account-ID`, `x-api-key`,
//! `x-amz-security-token`, custom `extra_headers`) and request bodies from crossing
//! origins on HTTP redirects.

pub(crate) const CROSS_ORIGIN_REDIRECT_ERR_PREFIX: &str = "Refused cross-origin redirect";
pub(crate) const CROSS_ORIGIN_REDIRECT_ERR_LOWER: &str = "refused cross-origin redirect";

pub(crate) fn same_origin(first: &reqwest::Url, next: &reqwest::Url) -> bool {
    first.host().is_some()
        && first.scheme() == next.scheme()
        && first.host() == next.host()
        && first.port_or_known_default() == next.port_or_known_default()
}

pub(crate) fn format_origin(url: &reqwest::Url) -> String {
    let host = url.host_str().unwrap_or("<no-host>");
    match url.port_or_known_default() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    }
}

pub(crate) fn validate_redirect_target(
    previous: &[reqwest::Url],
    next: &reqwest::Url,
) -> Result<(), String> {
    let Some(first) = previous.first() else {
        return Err(format!(
            "{CROSS_ORIGIN_REDIRECT_ERR_PREFIX}: missing initial origin for target {}",
            format_origin(next)
        ));
    };
    if same_origin(first, next) {
        Ok(())
    } else {
        Err(format!(
            "{CROSS_ORIGIN_REDIRECT_ERR_PREFIX} from {} to {}",
            format_origin(first),
            format_origin(next)
        ))
    }
}

pub(crate) fn same_origin_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        match validate_redirect_target(attempt.previous(), attempt.url()) {
            Ok(()) => reqwest::redirect::Policy::default().redirect(attempt),
            Err(message) => attempt.error(message),
        }
    })
}

/// How [`format_reqwest_error`] words a request that ran out of time. Each new try could take
/// as long again, so the retry rules look for it.
pub(crate) const NO_REPLY_IN_TIME: &str = "connection gave no reply in time";

/// How [`format_reqwest_error`] words a request that never reached the server. Another try at
/// once would fail the same way, so the retry rules look for it.
pub(crate) const NO_CONNECTION: &str = "connection could not be opened";

/// How [`format_reqwest_error`] words a request whose host could not be reached at all: no
/// network, no address for its name, or nothing listening there.
const HOST_UNREACHABLE: &str = "connection could not be opened, host unreachable";

/// Whether the host could not be reached at all, so that only its return can help. An answer from a server never counts, whatever its text says.
pub(crate) fn host_unreachable(error: &hermes_core::AgentError) -> bool {
    let hermes_core::AgentError::LlmApi(message) = error else {
        return false;
    };
    message
        .split_once(HOST_UNREACHABLE)
        .is_some_and(|(before, _)| !before.contains("API error "))
}

/// Leads the text of a second failure when the first try had already reached a server.
const FIRST_TRY_CUT_OFF: &str = "the first try was cut off; ";

/// The text for a request that failed twice in a row on new connections.
pub(crate) fn format_reconnect_error(first: &reqwest::Error, second: &reqwest::Error) -> String {
    let lead = if first.is_connect() {
        ""
    } else {
        FIRST_TRY_CUT_OFF
    };
    format!("{lead}{}", format_reqwest_error(second))
}

/// Whether no try of the request reached a server, so it cannot have been charged for.
pub(crate) fn never_sent(error: &hermes_core::AgentError) -> bool {
    host_unreachable(error) && !error.to_string().contains(FIRST_TRY_CUT_OFF)
}

/// Whether 1 cause of a failed connection says that the host was not reached. A failure after
/// that, such as a refused certificate, is not one: waiting would not mend it.
pub(crate) fn names_unreachable_host(cause: &(dyn std::error::Error + 'static)) -> bool {
    use std::io::ErrorKind;
    cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
        matches!(
            io.kind(),
            ErrorKind::ConnectionRefused
                | ErrorKind::HostUnreachable
                | ErrorKind::NetworkUnreachable
                | ErrorKind::NetworkDown
        )
    }) || cause.to_string().starts_with("dns error")
}

/// The error's text, led by what happened to the connection: reqwest's own text leaves that out,
/// and the retry rules read the text.
pub(crate) fn format_reqwest_error(err: &reqwest::Error) -> String {
    let mut source = std::error::Error::source(err);
    let mut unreachable = false;
    while let Some(cause) = source {
        let detail = cause.to_string();
        if detail.starts_with(CROSS_ORIGIN_REDIRECT_ERR_PREFIX) {
            return detail;
        }
        unreachable |= names_unreachable_host(cause);
        source = cause.source();
    }
    let happened = if err.is_timeout() {
        NO_REPLY_IN_TIME
    } else if err.is_connect() && unreachable {
        HOST_UNREACHABLE
    } else if err.is_connect() {
        NO_CONNECTION
    } else if err.is_request() {
        "connection lost"
    } else {
        return err.to_string();
    };
    format!("{happened}: {err}")
}
