// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

mod assistant_markdown;
mod frame_runtime;
mod header_live_details;
mod inline_markdown;
#[cfg(test)]
mod line_width_tests;
mod message_times;
mod message_window;
mod modals_events;
#[cfg(test)]
mod reply_address_tests;
#[cfg(test)]
mod reply_format_tests;
mod reply_table;
#[cfg(test)]
mod reply_table_tests;
mod tool_messages;
mod transcript_lines;

pub(super) use assistant_markdown::*;
pub use frame_runtime::*;
pub(super) use header_live_details::*;
pub(super) use inline_markdown::*;
pub(super) use message_times::*;
pub(super) use message_window::*;
pub(super) use modals_events::*;
pub(super) use tool_messages::*;
pub(super) use transcript_lines::*;

use super::*;

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

const TRANSCRIPT_HARD_WRAP_COLS: u16 = 80;
const TRANSCRIPT_CONTENT_WRAP_COLS: usize = 76;
pub(super) const OFFSET_ANCHOR_SEARCH_RADIUS: usize = 1200;
const DEFAULT_MAX_ASSISTANT_RENDER_LINES: usize = 260;
const MAX_STREAM_RENDER_LINES: usize = 140;
const DEFAULT_TOOL_OUTPUT_MAX_LINES: usize = 16;
const DEFAULT_TOOL_OUTPUT_MAX_LINE_CHARS: usize = 600;
const DEFAULT_TOOL_OUTPUT_MAX_TOTAL_CHARS: usize = 1_024;
