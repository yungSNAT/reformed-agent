// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The profile's named pipe, verified by the shared `hermes-config` pipe client: the server
//! must run as the same user in the same logon, elevation and integrity context.

use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use hermes_config::owner_only::local_pipe;
use serde_json::Value;

use crate::attach::CONTROL_TIMEOUT;
use crate::attach::PERMANENT;
use crate::attach::health;
use crate::attach::resolve_local;
use crate::rpc::GatewayToken;

/// Finds the gateway serving `home` over its named pipe and mints a fresh one-use ticket.
pub fn resolve(home: &Path) -> Result<(SocketAddr, GatewayToken), String> {
    let home = local_pipe::canonical_home(home)
        .map_err(|err| format!("The app could not open the profile folder: {err}"))?;
    resolve_local(
        &home,
        |payload| query(&home, payload),
        |addr| health::require_same_version(addr, CONTROL_TIMEOUT),
    )
}

/// Whether a gateway has claimed `home`, as it does before it is ready: the profile's pipe exists.
pub(crate) fn claimed(home: &Path) -> bool {
    // Opening a missing pipe fails at once, so there is no answer to wait for.
    local_pipe::canonical_home(home).is_ok_and(|home| {
        local_pipe::exchange(&home, b"\n", Duration::ZERO)
            .err()
            .is_none_or(|err| err.kind() != ErrorKind::NotFound)
    })
}

/// One bounded exchange; `identify` must name the process that verifiably serves the pipe.
fn query(home: &Path, payload: &Value) -> Result<Value, String> {
    let request = format!("{payload}\n");
    let reply = local_pipe::exchange(home, request.as_bytes(), CONTROL_TIMEOUT)
        .map_err(|err| format!("The app could not connect to the shared gateway: {err}"))?;
    let value: Value = serde_json::from_slice(&reply.line)
        .map_err(|_| "The shared gateway sent an answer that this app cannot read".to_owned())?;
    if payload["verb"] == "identify" && value["result"]["pid"] != reply.server.pid {
        return Err(format!(
            "{PERMANENT}The program that answered is not the shared gateway, so the app did not connect"
        ));
    }
    Ok(value)
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
