// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Flood control and keepalive timing for the IRC link.

use std::time::{Duration, Instant};

/// Lines that may be sent back to back before pacing starts.
const BURST_LINES: u32 = 5;

/// Timing limits for one connection.
#[derive(Clone, Copy)]
pub(super) struct LinkTiming {
    /// Interval between lines once the burst is used.
    pub(super) line_interval: Duration,
    /// Silence from the server before the client sends its own `PING`.
    pub(super) idle_before_ping: Duration,
    /// Further silence before the link counts as dead.
    pub(super) ping_reply_limit: Duration,
}

impl Default for LinkTiming {
    fn default() -> Self {
        Self {
            line_interval: Duration::from_secs(2),
            idle_before_ping: Duration::from_secs(120),
            ping_reply_limit: Duration::from_secs(60),
        }
    }
}

/// Allows a burst of lines, then one per interval.
pub(super) struct Pacer {
    interval: Duration,
    /// When the lines sent so far would have finished without any burst.
    paid_until: Instant,
}

impl Pacer {
    pub(super) fn new(interval: Duration, now: Instant) -> Self {
        Self {
            interval,
            paid_until: now,
        }
    }

    pub(super) fn is_ready(&self, now: Instant) -> bool {
        self.paid_until.saturating_duration_since(now) <= self.interval * (BURST_LINES - 1)
    }

    pub(super) fn record_line(&mut self, now: Instant) {
        self.paid_until = self.paid_until.max(now) + self.interval;
    }
}

/// What the keepalive needs from the link.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Keepalive {
    Healthy,
    PingDue,
    Dead,
}

/// Tracks how long the server has been silent.
pub(super) struct Liveness {
    timing: LinkTiming,
    last_traffic: Instant,
    pinged_at: Option<Instant>,
}

impl Liveness {
    pub(super) fn new(timing: LinkTiming, now: Instant) -> Self {
        Self {
            timing,
            last_traffic: now,
            pinged_at: None,
        }
    }

    pub(super) fn record_traffic(&mut self, now: Instant) {
        self.last_traffic = now;
        self.pinged_at = None;
    }

    /// Report the next step, assuming the caller sends a `PING` whenever one is due.
    pub(super) fn poll(&mut self, now: Instant) -> Keepalive {
        if let Some(pinged_at) = self.pinged_at {
            if now.saturating_duration_since(pinged_at) >= self.timing.ping_reply_limit {
                return Keepalive::Dead;
            }
        } else if now.saturating_duration_since(self.last_traffic) >= self.timing.idle_before_ping {
            self.pinged_at = Some(now);
            return Keepalive::PingDue;
        }
        Keepalive::Healthy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn five_lines_pass_at_once_then_one_every_two_seconds() {
        let start = Instant::now();
        let mut pacer = Pacer::new(LinkTiming::default().line_interval, start);
        let mut sent = Vec::new();
        for tick in 0..=100 {
            let now = start + SECOND * tick / 10;
            // The cap ends the test if the pacer never says stop.
            while sent.len() < 20 && pacer.is_ready(now) {
                pacer.record_line(now);
                sent.push(tick);
            }
        }
        assert_eq!(sent, [0, 0, 0, 0, 0, 20, 40, 60, 80, 100]);
        // Ten idle seconds restore the whole burst and nothing more.
        let later = start + SECOND * 60;
        let burst = (0..10)
            .take_while(|_| {
                let ready = pacer.is_ready(later);
                pacer.record_line(later);
                ready
            })
            .count();
        assert_eq!(burst, 5);
    }

    #[test]
    fn silence_leads_to_one_ping_and_then_a_dead_link() {
        let start = Instant::now();
        let mut link = Liveness::new(LinkTiming::default(), start);
        assert_eq!(link.poll(start + SECOND * 119), Keepalive::Healthy);
        assert_eq!(link.poll(start + SECOND * 120), Keepalive::PingDue);
        assert_eq!(link.poll(start + SECOND * 179), Keepalive::Healthy);
        assert_eq!(link.poll(start + SECOND * 180), Keepalive::Dead);

        link.record_traffic(start + SECOND * 181);
        assert_eq!(link.poll(start + SECOND * 300), Keepalive::Healthy);
        assert_eq!(link.poll(start + SECOND * 301), Keepalive::PingDue);
    }
}
