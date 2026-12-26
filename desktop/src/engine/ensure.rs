// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Startup only. The verdict never supplies an endpoint or credentials.

use std::sync::mpsc::Receiver;
use std::time::Duration;

use super::Config;
use super::Event;
use super::capture;
use super::capture::Reply;
use super::launch;
use super::launch::Probe;

const MAX_VERDICT: u64 = 16 * 1024;
const TIMEOUT: &str = "The shared gateway did not answer in time.";
const REFUSED: &str = "The shared gateway did not confirm that it was ready.";

#[derive(Debug)]
pub(super) enum Failure {
    Stop,
    Fallback(&'static str),
}

pub(super) fn ensure(config: &Config, inbox: &Receiver<Event>) -> Result<(), Failure> {
    match launch::probe_version(config, inbox) {
        Ok(Probe::Match) => run(config, inbox, Duration::from_secs(45)),
        Ok(Probe::Stop) => Err(Failure::Stop),
        _ => Err(Failure::Fallback(
            "The app could not check the version of the gateway.",
        )),
    }
}

fn run(config: &Config, inbox: &Receiver<Event>, deadline: Duration) -> Result<(), Failure> {
    let command = launch::command(config, &["gateway", "ensure", "--json", "--timeout", "30"]);
    match capture::run(command, inbox, MAX_VERDICT, deadline) {
        Ok(Reply::Stop) => Err(Failure::Stop),
        Ok(Reply::Timeout) => Err(Failure::Fallback(TIMEOUT)),
        Ok(Reply::Output(bytes)) if ready(&bytes) => Ok(()),
        Ok(_) => Err(Failure::Fallback(REFUSED)),
        Err(_) => Err(Failure::Fallback(
            "The app could not start the shared gateway.",
        )),
    }
}

fn ready(bytes: &[u8]) -> bool {
    bytes.len() <= MAX_VERDICT as usize
        && serde_json::from_slice::<serde_json::Value>(bytes)
            .is_ok_and(|value| value["state"] == "ready")
}

#[cfg(test)]
#[path = "ensure_tests.rs"]
mod tests;
