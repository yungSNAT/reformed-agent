//! Attaching to a shared persistent gateway without taking ownership of its process, ported
//! from the legacy desktop's `AttachLoop`.
//!
//! It reuses the child supervisor's backoff [`Policy`], [`Clock`] and stop/lost events, finds a
//! fresh one-use ticket for every attempt, and refuses a non-loopback address fail-closed.
//! Stopping it ends only this loop: the shared gateway keeps running.

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use super::Shared;
use super::Supervisor;
use super::stopped;
use crate::attach::PERMANENT;
use crate::engine::Attached;
use crate::engine::Clock;
use crate::engine::Decision;
use crate::engine::EngineState;
use crate::engine::Event;
use crate::engine::Policy;
use crate::engine::Resolve;

const DETACHED: &str = "Detached from the shared gateway.";
const LOST: &str = "Connection to the shared gateway ended";
const NON_LOOPBACK: &str = "Refused non-loopback shared gateway address.";

enum Attempt {
    Stop(String),
    Retry(String, Duration),
}

impl Supervisor {
    /// Attaches to the shared gateway that `resolve` finds, reconnecting with the restart
    /// backoff. `on_change` runs on the attach OS thread.
    #[must_use]
    pub fn attach(
        resolve: Resolve,
        clock: Arc<dyn Clock>,
        on_change: Arc<dyn Fn(&EngineState) + Send + Sync>,
    ) -> Self {
        Self::spawn(on_change, move |inbox, _, shared| {
            attach_loop(&resolve, &*clock, inbox, shared);
        })
    }
}

fn attach_loop(resolve: &Resolve, clock: &dyn Clock, inbox: &Receiver<Event>, shared: &Shared) {
    let mut policy = Policy::default();
    for run in 1_u64.. {
        shared.set(EngineState::Starting);
        let (reason, uptime) = match attempt(resolve, run, inbox, shared, clock) {
            Attempt::Stop(reason) => {
                shared.set(stopped(&reason));
                return;
            }
            Attempt::Retry(reason, uptime) => (reason, uptime),
        };
        match policy.after_exit(uptime) {
            Decision::GiveUp { failures } => {
                shared.set(stopped(&format!(
                    "Could not reconnect to the shared gateway after {failures} attempts. Last: {reason}."
                )));
                return;
            }
            Decision::Retry(retry_in) => {
                shared.set(EngineState::Restarting { retry_in, reason });
                if matches!(clock.wait(inbox, retry_in), Some(Event::Stop)) {
                    shared.set(stopped(DETACHED));
                    return;
                }
            }
        }
    }
}

fn attempt(
    resolve: &Resolve,
    run: u64,
    inbox: &Receiver<Event>,
    shared: &Shared,
    clock: &dyn Clock,
) -> Attempt {
    match resolve() {
        Ok((addr, _)) if !addr.ip().is_loopback() => Attempt::Stop(NON_LOOPBACK.to_owned()),
        Ok((addr, ticket)) => {
            shared.set(EngineState::Attached(Attached { addr, ticket, run }));
            wait_until_lost(inbox, run, clock)
        }
        Err(err) => match err.strip_prefix(PERMANENT) {
            Some(permanent) => Attempt::Stop(permanent.to_owned()),
            None => Attempt::Retry(err, Duration::ZERO),
        },
    }
}

fn wait_until_lost(inbox: &Receiver<Event>, run: u64, clock: &dyn Clock) -> Attempt {
    let mut connected = None;
    loop {
        match inbox.recv() {
            Ok(Event::Stop) | Err(_) => return Attempt::Stop(DETACHED.to_owned()),
            Ok(Event::Connected(from)) if from == run && connected.is_none() => {
                connected = Some(clock.now());
            }
            Ok(Event::Lost(lost)) if lost == run => {
                let uptime = connected.map_or(Duration::ZERO, |at| clock.now().saturating_sub(at));
                return Attempt::Retry(LOST.to_owned(), uptime);
            }
            Ok(_) => {}
        }
    }
}

#[cfg(test)]
#[path = "attach_loop_tests.rs"]
mod tests;
