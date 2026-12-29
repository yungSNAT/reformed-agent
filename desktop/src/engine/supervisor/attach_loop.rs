// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Attaching to a shared persistent gateway without taking ownership of its process, ported
//! from the legacy desktop's `AttachLoop`.
//!
//! It reuses the child supervisor's backoff [`Policy`], [`Clock`] and stop/lost events, finds a
//! fresh one-use ticket for every attempt, and refuses a non-loopback address fail-closed.
//! Stopping it ends only this loop: the shared gateway keeps running.

use std::net::SocketAddr;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use super::Shared;
use super::Supervisor;
use super::stopped;
use crate::attach::OTHER_VERSION;
use crate::attach::PERMANENT;
use crate::attach::claimed;
use crate::engine::Attached;
use crate::engine::Clock;
use crate::engine::Config;
use crate::engine::Decision;
use crate::engine::EngineState;
use crate::engine::Event;
use crate::engine::Policy;
use crate::engine::Resolve;
use crate::engine::ensure;
use crate::engine::launch::check_admissions_lock;
use crate::engine::launch::resolve_config_home;
use crate::rpc::GatewayToken;

const DETACHED: &str = "Disconnected from the shared gateway.";
const LOST: &str = "The connection to the shared gateway ended";
const NON_LOOPBACK: &str =
    "The shared gateway is not on this computer, so the app did not connect.";

enum Attempt {
    Stop(String),
    /// Trying again cannot help, and the reason does not say what can.
    Refused(String),
    Retry(String, Duration),
}

impl Supervisor {
    /// Attaches to the shared gateway that `resolve` finds for the profile in `home`,
    /// reconnecting with the restart backoff. `on_change` runs on the attach OS thread.
    #[must_use]
    pub fn attach(
        home: Option<PathBuf>,
        resolve: Resolve,
        clock: Arc<dyn Clock>,
        on_change: Arc<dyn Fn(&EngineState) + Send + Sync>,
    ) -> Self {
        Self::spawn(on_change, move |inbox, _, shared| {
            attach_loop(
                home.as_deref(),
                &resolve,
                &*clock,
                inbox,
                shared,
                None,
                None,
            );
        })
    }

    /// Only the initial supervisor can run ensure. Reconnects use attach alone.
    pub(crate) fn background(
        config: Config,
        resolve: Resolve,
        clock: Arc<dyn Clock>,
        on_change: Arc<dyn Fn(&EngineState) + Send + Sync>,
        fallback: Box<dyn FnOnce(&str) + Send>,
    ) -> Self {
        Self::spawn(on_change, move |inbox, events, shared| {
            let initial = ensure::ensure(&config, inbox).and_then(|()| {
                find(&resolve).ok_or(ensure::Failure::Fallback(
                    "The app could not check the shared gateway for this profile.",
                ))
            });
            // Stop can arrive during the version probe or the verified control exchange.
            if matches!(inbox.try_recv(), Ok(Event::Stop)) {
                return;
            }
            let home = Some(config.home.as_path());
            let start_private = |reason: &str| {
                if !matches!(inbox.try_recv(), Ok(Event::Stop)) {
                    fallback(reason);
                    super::supervise(&config, &*clock, inbox, events, shared);
                }
            };
            let reason = match initial {
                Ok(first) => {
                    attach_loop(home, &resolve, &*clock, inbox, shared, Some(first), None);
                    return;
                }
                Err(ensure::Failure::Stop) => return,
                Err(ensure::Failure::Starting) => None,
                Err(ensure::Failure::Fallback(reason)) => Some(reason),
            };
            let profile = resolve_config_home(&config.home);
            let claimed = has_profile(&profile);
            if let Some(reason) = reason
                && !claimed
            {
                start_private(reason);
                return;
            }
            let reason = reason.unwrap_or("The shared gateway did not finish starting.");
            let startup = Startup {
                profile,
                claimed,
                fallback: Box::new(|| start_private(reason)),
            };
            attach_loop(home, &resolve, &*clock, inbox, shared, None, Some(startup));
        })
    }
}

impl Supervisor {
    /// Starts a private gateway. When another gateway already holds the lock that a private one
    /// needs and `resolve` can verify it, this window joins that gateway instead and calls
    /// `joined` first. It refuses to join a gateway of another version, and says so.
    ///
    /// A shared gateway has the profile before it takes that lock and after it lets go of it. A
    /// private one must not take the lock in between, so this waits until the other is ready or gone.
    pub(crate) fn private_or_join(
        config: Config,
        resolve: Resolve,
        clock: Arc<dyn Clock>,
        on_change: Arc<dyn Fn(&EngineState) + Send + Sync>,
        joined: Box<dyn FnOnce() + Send>,
    ) -> Self {
        Self::spawn(on_change, move |inbox, events, shared| {
            let home = resolve_config_home(&config.home);
            let held = || check_admissions_lock(&home).is_err();
            let mut policy = Policy::default();
            let mut refusal = None;
            while !held() && claimed(&home) {
                match resolve() {
                    Ok(_) => break,
                    Err(reason) if reason.starts_with(PERMANENT) => {
                        refusal = Some(Err(reason));
                        break;
                    }
                    Err(_) => {}
                }
                let Decision::Retry(delay) = policy.after_exit(Duration::ZERO) else {
                    shared.set(stopped(&format!(
                        "The shared gateway did not finish starting. {}",
                        way_out(Some(&home))
                    )));
                    return;
                };
                if matches!(clock.wait(inbox, delay), Some(Event::Stop)) {
                    return;
                }
            }
            let running = refusal.or_else(|| if held() { find(&resolve) } else { None });
            // Stop can arrive whilst the running gateway is being verified.
            if matches!(inbox.try_recv(), Ok(Event::Stop)) {
                return;
            }
            let Some(first) = running else {
                super::supervise(&config, &*clock, inbox, events, shared);
                return;
            };
            if first.is_ok() {
                joined();
            }
            let home = Some(config.home.as_path());
            attach_loop(home, &resolve, &*clock, inbox, shared, Some(first), None);
        })
    }
}

type Peer = (SocketAddr, GatewayToken);

/// The gateway that `resolve` finds, or the refusal of one of another version, which the person
/// has to see. `None` for any other failure, after which a private gateway is tried.
fn find(resolve: &Resolve) -> Option<Result<Peer, String>> {
    let found = resolve();
    match &found {
        Err(reason) if !reason.starts_with(OTHER_VERSION) => None,
        _ => Some(found),
    }
}

fn has_profile(home: &Path) -> bool {
    check_admissions_lock(home).is_err() || claimed(home)
}

/// What to do once the loop has stopped. A gateway that still has the profile keeps the app from
/// starting its own, so it has to stop first.
fn way_out(home: Option<&Path>) -> &'static str {
    if home
        .map(resolve_config_home)
        .as_deref()
        .is_some_and(has_profile)
    {
        "Stop that gateway with `reformed gateway stop`, then close and reopen the app to try again."
    } else {
        "Close and reopen the app to try again."
    }
}

/// Only a background start may switch to a private gateway before the first attachment.
struct Startup<'a> {
    profile: PathBuf,
    claimed: bool,
    fallback: Box<dyn FnOnce() + 'a>,
}

fn attach_loop(
    home: Option<&Path>,
    resolve: &Resolve,
    clock: &dyn Clock,
    inbox: &Receiver<Event>,
    shared: &Shared,
    mut first: Option<Result<Peer, String>>,
    mut startup: Option<Startup<'_>>,
) {
    let mut policy = Policy::default();
    for run in 1_u64.. {
        shared.set(EngineState::Starting);
        let peer = first.take().unwrap_or_else(|| resolve());
        if peer.is_ok() {
            startup = None;
        }
        let (reason, uptime) = match attempt(peer, run, inbox, shared, clock) {
            Attempt::Stop(reason) => {
                shared.set(stopped(&reason));
                return;
            }
            Attempt::Refused(reason) => {
                shared.set(stopped(&format!("{reason}. {}", way_out(home))));
                return;
            }
            Attempt::Retry(reason, uptime) => (reason, uptime),
        };
        let decision = policy.after_exit(uptime);
        if let Some(mut start) = startup {
            // A gateway can report starting before it takes the profile. Give it the normal
            // retries, but stop waiting as soon as a claim we have seen goes away.
            if has_profile(&start.profile) {
                start.claimed = true;
            } else if start.claimed || matches!(decision, Decision::GiveUp { .. }) {
                (start.fallback)();
                return;
            }
            startup = Some(start);
        }
        match decision {
            Decision::GiveUp { failures } => {
                shared.set(stopped(&format!(
                    "Could not connect to the shared gateway after {failures} attempts. Last problem: {reason}. {}",
                    way_out(home)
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
    peer: Result<Peer, String>,
    run: u64,
    inbox: &Receiver<Event>,
    shared: &Shared,
    clock: &dyn Clock,
) -> Attempt {
    match peer {
        Ok((addr, _)) if !addr.ip().is_loopback() => Attempt::Stop(NON_LOOPBACK.to_owned()),
        Ok((addr, ticket)) => {
            shared.set(EngineState::Attached(Attached { addr, ticket, run }));
            wait_until_lost(inbox, run, clock)
        }
        Err(err) => match err.strip_prefix(PERMANENT) {
            Some(advised) if err.starts_with(OTHER_VERSION) => Attempt::Stop(advised.to_owned()),
            Some(permanent) => Attempt::Refused(permanent.to_owned()),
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
