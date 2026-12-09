//! Compact per-turn resource accounting meter (C2C-1).
//!
//! Records input, output and cached tokens, tool-call counts and elapsed wall
//! time for a single turn and renders a one-line summary when
//! `display.turn_resource_meter` is enabled.

use std::time::Duration;

/// Deterministic per-turn resource usage snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurnResourceMeter {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub tool_calls: u32,
    pub elapsed_ms: u64,
}

impl TurnResourceMeter {
    /// Creates an empty meter for a new turn.
    pub const fn new() -> Self {
        Self {
            input_tokens: 0,
            output_tokens: 0,
            cached_tokens: 0,
            tool_calls: 0,
            elapsed_ms: 0,
        }
    }

    /// Accumulates token counts from a provider response.
    pub fn record_tokens(&mut self, input: u64, output: u64, cached: u64) {
        self.input_tokens = self.input_tokens.saturating_add(input);
        self.output_tokens = self.output_tokens.saturating_add(output);
        self.cached_tokens = self.cached_tokens.saturating_add(cached);
    }

    /// Records a completed tool invocation.
    pub fn record_tool_call(&mut self) {
        self.tool_calls = self.tool_calls.saturating_add(1);
    }

    /// Records elapsed turn duration.
    pub fn set_elapsed(&mut self, duration: Duration) {
        self.elapsed_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
    }

    /// Total non-cached + output tokens processed on this turn.
    pub const fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    /// Renders a concise one-line status string, or `None` when disabled.
    pub fn format_if_enabled(&self, enabled: bool) -> Option<String> {
        if !enabled {
            return None;
        }
        let secs = self.elapsed_ms as f64 / 1000.0;
        let tool_word = if self.tool_calls == 1 {
            "tool"
        } else {
            "tools"
        };
        if self.cached_tokens > 0 {
            Some(format!(
                "[meter] {} in / {} out ({} cached) | {} {} | {:.1}s",
                self.input_tokens,
                self.output_tokens,
                self.cached_tokens,
                self.tool_calls,
                tool_word,
                secs
            ))
        } else {
            Some(format!(
                "[meter] {} in / {} out | {} {} | {:.1}s",
                self.input_tokens, self.output_tokens, self.tool_calls, tool_word, secs
            ))
        }
    }
}
