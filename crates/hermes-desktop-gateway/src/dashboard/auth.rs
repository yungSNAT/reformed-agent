// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The dashboard's sign-in state: sessions a launch ticket buys, named by a cookie and held in
//! memory only.

use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use axum::http::{header, HeaderMap};
use subtle::ConstantTimeEq;

use crate::webapp::handoff::random_token;

/// A session ends after this long without a request.
pub const IDLE: Duration = Duration::from_secs(30 * 60);
/// A session ends this long after sign-in, however often it is used.
pub const LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
/// Most sessions held at once; a new one past it ends the oldest.
pub const MAX_SESSIONS: usize = 16;

/// The `Set-Cookie` value for session `id`: no `Max-Age`, so the browser drops it on exit.
pub fn cookie(name: &str, id: &str) -> String {
    format!("{name}={id}; HttpOnly; SameSite=Strict; Path=/")
}

pub fn cleared(name: &str) -> String {
    format!("{}; Max-Age=0", cookie(name, ""))
}

/// The session id the request's `Cookie` headers carry.
pub fn session_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(name)?.strip_prefix('='))
}

fn same(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

/// One moment on 2 clocks: on Linux and macOS `Instant` stops whilst the computer sleeps, and the
/// system clock can be set back.
#[derive(Clone, Copy)]
pub struct Moment {
    pub steady: Instant,
    pub wall: SystemTime,
}

impl Moment {
    pub fn now() -> Self {
        Moment {
            steady: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    /// The time since `earlier`, by whichever clock counted more.
    fn since(self, earlier: Moment) -> Duration {
        let wall = self.wall.duration_since(earlier.wall).unwrap_or_default();
        self.steady.duration_since(earlier.steady).max(wall)
    }
}

struct Session {
    id: String,
    started: Moment,
    seen: Moment,
}

impl Session {
    fn alive(&self, now: Moment) -> bool {
        now.since(self.seen) < IDLE && now.since(self.started) < LIFETIME
    }
}

/// Live sessions, oldest first.
#[derive(Default)]
pub struct Sessions {
    live: Mutex<Vec<Session>>,
}

impl Sessions {
    /// A new session's id.
    pub fn start(&self, now: Moment) -> String {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.retain(|s| s.alive(now));
        if live.len() >= MAX_SESSIONS {
            live.remove(0);
        }
        let id = random_token();
        live.push(Session {
            id: id.clone(),
            started: now,
            seen: now,
        });
        id
    }

    /// Whether `id` names a live session, compared in constant time; using it restarts its idle
    /// clock.
    pub fn check(&self, id: &str, now: Moment) -> bool {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.retain(|s| s.alive(now));
        match live.iter_mut().find(|s| same(&s.id, id)) {
            Some(session) => {
                session.seen = now;
                true
            }
            None => false,
        }
    }

    pub fn end(&self, id: &str) {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.retain(|s| !same(&s.id, id));
    }
}
