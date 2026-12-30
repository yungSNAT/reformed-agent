// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Terminal UI using ratatui + crossterm (Requirement 9.1-9.6).
//!
//! Implements the interactive terminal interface with:
//! - Message history rendering (9.1, 9.4)
//! - Input area with slash command auto-completion (9.2)
//! - Ctrl+C stops the running turn, or exits to the parent terminal when none runs (9.3)
//! - Streaming output display (9.5)
//! - Status bar with model/session info (9.6)
//! - Theme/skin engine support (9.8)

use std::collections::HashSet;
use std::io::{Stdout, Write};
use std::time::{Duration, Instant};

use crossterm::cursor::Show;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event as CrosstermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent,
};
use crossterm::style::ResetColor;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::ExecutableCommand;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
#[cfg(test)]
use ratatui::style::Color;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
};
use ratatui::Frame;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use hermes_agent::InterruptController;
use hermes_auth::FileTokenStore;
use hermes_core::{AgentError, AgentResult, Message, StreamChunk};

use crate::app::App;
use crate::commands;
use crate::model_switch::ProviderCatalogEntry;
use crate::theme::Theme;
use hermes_cli_ui::tool_preview::{build_tool_preview_from_value, tool_emoji};

mod approval_prompt;
pub(crate) use approval_prompt::{enter_is_early, list_usable_from};
mod backtrack;
mod colour_depth;
mod core;
mod draft_saver;
mod message_box;
mod one_line;
mod queued_messages;
mod rendering;
mod run_loop;
mod session_notes;
mod state;
mod state_part2;
mod state_part3;
mod stream;
mod sub_agent_list;
mod tab_status;
mod todo_panel;
mod workspace;

use backtrack::BacktrackEdit;
// `self::`, as `core` alone is ambiguous with the standard crate.
pub use self::core::*;
pub use rendering::*;
pub use run_loop::*;
pub use state::*;
pub use stream::*;

include!("tui/tests.rs");

// Test modules are declared here, so that a test's full name does not depend on the file it covers.
#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "tui/core_coverage_gen.rs"]
mod coverage_gen_tui_core;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "tui/state_coverage_gen.rs"]
mod coverage_gen_tui_state;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "tui/run_loop_coverage_gen.rs"]
mod coverage_gen_tui_run_loop;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "tui/rendering/frame_runtime_coverage_gen.rs"]
mod coverage_gen_tui_rendering_frame_runtime;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "tui/rendering/inline_markdown_coverage_gen.rs"]
mod coverage_gen_tui_rendering_inline_markdown;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "tui/rendering/message_window_coverage_gen.rs"]
mod coverage_gen_tui_rendering_message_window;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "tui/rendering/modals_events/render_helpers_coverage_gen.rs"]
mod coverage_gen_tui_rendering_modals_events_render_helpers;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "tui/rendering/modals_events/modal_runtime_coverage_gen.rs"]
mod coverage_gen_tui_rendering_modals_events_modal_runtime;

#[cfg(all(test, unix))]
#[path = "tui/rendering/tests.rs"]
mod rendering_tests;

#[cfg(test)]
impl Tui {
    pub(crate) fn for_test() -> Self {
        let backend = CrosstermBackend::new(std::io::stdout());
        let terminal = ratatui::Terminal::with_options(
            backend,
            ratatui::TerminalOptions {
                viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 80, 24)),
            },
        )
        .expect("fixed viewport terminal");
        let (event_sender, event_receiver) = mpsc::unbounded_channel();
        let (stream_sender, stream_receiver) = mpsc::unbounded_channel();
        Self {
            terminal,
            events: event_receiver,
            stream_events: stream_receiver,
            event_sender,
            stream_sender,
            theme: crate::theme::default_theme(),
            restored: true,
            mouse_capture_enabled: false,
        }
    }
}
