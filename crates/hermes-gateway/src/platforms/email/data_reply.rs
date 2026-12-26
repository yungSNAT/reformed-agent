// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The server's answer to a message body.

use hermes_core::errors::GatewayError;
use tracing::debug;

use crate::platforms::unconfirmed::unconfirmed_send;

/// Check the reply that ends DATA.
///
/// The server already has the whole message, so a reply that cannot be read proves nothing.
pub(super) fn check(reply: Result<String, GatewayError>) -> Result<(), GatewayError> {
    let reply = reply.map_err(|error| {
        debug!(%error, "SMTP DATA reply not read");
        unconfirmed_send("SMTP DATA: the reply could not be read")
    })?;
    if !reply.starts_with("250") {
        let reply = reply.trim();
        return Err(GatewayError::SendFailed(format!(
            "SMTP DATA rejected: {reply}"
        )));
    }
    Ok(())
}
