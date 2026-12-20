//! Rapid-refill guard: stop electing summaries that buy only a few calls of headroom.
//!
//! A compaction that lands barely under the threshold passes as effective,
//! yet ordinary tool output pushes the context back over within a call or
//! two, and the session pays for a fresh compaction every few calls. This
//! watch scores each completed automatic compaction by the context size seen
//! on the first check after it and by how many provider calls it lasted. 3
//! consecutive marginal, rapid refills trip it; automatic (elective)
//! compaction then pauses with a one-time warning. A context over the hard
//! limit still compacts, manual compaction is not gated, and a refill driven
//! by one large new input (an attachment) is neutral: it neither strikes nor
//! resets the streak.
//!
//! The state is in memory on the agent, so a rebuilt agent (the CLI rebuilds
//! it on a model switch) starts unarmed.

use crate::sub_agent_orchestrator::summary_budget::thousands;

/// Post-compaction headroom under this share of the threshold is marginal.
pub const MARGINAL_HEADROOM_FRACTION: f64 = 0.10;
/// Crossing the threshold again within this many provider calls is an immediate refill.
pub const RAPID_REFILL_CALLS: u32 = 3;
/// Consecutive marginal rapid refills that pause elective compaction.
pub const RAPID_REFILL_STRIKES: u32 = 3;
/// One step this large (share of the threshold) is new input, not refill pressure.
pub const LARGE_INPUT_FRACTION: f64 = 0.25;

/// What the caller should do with a context that is over the threshold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefillGate {
    /// Compact now.
    Compact,
    /// Skip this elective compaction; carries the warning the first time per trip.
    Paused(Option<String>),
}

/// Per-session rapid-refill bookkeeping, measured in context characters.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RefillWatch {
    strikes: u32,
    tripped: bool,
    warned: bool,
    verify: bool,
    armed: bool,
    marginal: bool,
    large_step: bool,
    calls: u32,
    last_reading: usize,
    floor: usize,
    calls_at_trip: u32,
}

impl RefillWatch {
    /// Forget every strike and any pause.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether elective compaction is paused.
    pub fn tripped(&self) -> bool {
        self.tripped
    }

    /// Consecutive marginal rapid refills counted so far.
    pub fn strikes(&self) -> u32 {
        self.strikes
    }

    /// An automatic compaction completed; the next reading is its verdict.
    pub fn note_compacted(&mut self) {
        self.verify = true;
    }

    /// A provider call left `chars` in use, at or under the threshold.
    pub fn note_reading(&mut self, chars: usize, threshold: usize) {
        if self.verify {
            self.verify = false;
            if chars <= threshold {
                self.note_cleared(chars, threshold);
            } else {
                self.note_not_cleared();
            }
        } else if self.armed {
            if is_large_step(self.last_reading, chars, threshold) {
                self.large_step = true;
            }
            self.calls += 1;
            self.last_reading = chars;
        }
    }

    /// First reading after a completed compaction, at or under the threshold.
    pub fn note_cleared(&mut self, chars: usize, threshold: usize) {
        self.armed = true;
        self.calls = 0;
        self.last_reading = chars;
        self.large_step = false;
        // A zero threshold is never marginal: 0 headroom is not under 0.
        self.marginal = (threshold.saturating_sub(chars) as f64)
            < threshold as f64 * MARGINAL_HEADROOM_FRACTION;
        if self.marginal {
            self.floor = chars;
        } else {
            // A compaction with real headroom proves summaries help again.
            self.strikes = 0;
            self.tripped = false;
            self.warned = false;
        }
    }

    /// A compaction that failed to clear the threshold ends the streak (unless already tripped).
    pub fn note_not_cleared(&mut self) {
        self.armed = false;
        if !self.tripped {
            self.strikes = 0;
        }
    }

    /// A threshold crossing at `chars`; scores the compaction it would replace (once).
    pub fn note_over_threshold(&mut self, chars: usize, threshold: usize) {
        if !self.armed {
            return;
        }
        self.armed = false;
        if self.large_step || is_large_step(self.last_reading, chars, threshold) {
            return;
        }
        if !(self.marginal && self.calls <= RAPID_REFILL_CALLS) {
            self.strikes = 0;
            return;
        }
        self.strikes += 1;
        if self.strikes >= RAPID_REFILL_STRIKES && !self.tripped {
            self.tripped = true;
            self.calls_at_trip = self.calls;
        }
    }

    /// Decide a context of `chars` over `threshold`. A context over `limit`
    /// must shrink to be sent at all, so the pause never blocks it.
    pub fn gate(&mut self, chars: usize, threshold: usize, limit: usize) -> RefillGate {
        if self.verify {
            self.verify = false;
            self.note_not_cleared();
        }
        self.note_over_threshold(chars, threshold);
        if !self.tripped || chars > limit {
            return RefillGate::Compact;
        }
        RefillGate::Paused(self.take_warning(threshold))
    }

    /// The warning, once per trip.
    pub fn take_warning(&mut self, threshold: usize) -> Option<String> {
        if self.warned {
            return None;
        }
        self.warned = true;
        Some(self.warning(threshold))
    }

    /// The warning text. It carries only counts, never conversation content.
    pub fn warning(&self, threshold: usize) -> String {
        format!(
            "⚠ Automatic summaries keep refilling: the last {} each left ~{} of {} characters \
             in use (system prompt, tools and recent turns kept verbatim), and context crossed \
             the threshold again within {} call(s). Pausing automatic summaries; overflow \
             recovery still runs. Run /compress <topic> for a narrower summary, or /new for a \
             fresh handoff.",
            RAPID_REFILL_STRIKES,
            thousands(self.floor),
            thousands(threshold),
            self.calls_at_trip,
        )
    }
}

fn is_large_step(from: usize, to: usize, threshold: usize) -> bool {
    threshold > 0 && to.saturating_sub(from) as f64 >= threshold as f64 * LARGE_INPUT_FRACTION
}

#[cfg(test)]
mod tests;
