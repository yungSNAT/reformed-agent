// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

fn env_usize_with_bounds(key: &str, default: usize, min: usize, max: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|v| v.clamp(min, max))
        .unwrap_or(default)
}

pub(super) fn max_assistant_render_lines() -> usize {
    env_usize_with_bounds(
        "HERMES_TUI_MAX_ASSISTANT_RENDER_LINES",
        DEFAULT_MAX_ASSISTANT_RENDER_LINES,
        40,
        4000,
    )
}

pub(in crate::tui) fn max_tool_output_lines() -> usize {
    env_usize_with_bounds(
        "HERMES_TUI_MAX_TOOL_OUTPUT_LINES",
        DEFAULT_TOOL_OUTPUT_MAX_LINES,
        20,
        5000,
    )
}

pub(super) fn max_tool_output_line_chars() -> usize {
    env_usize_with_bounds(
        "HERMES_TUI_MAX_TOOL_OUTPUT_LINE_CHARS",
        DEFAULT_TOOL_OUTPUT_MAX_LINE_CHARS,
        120,
        4000,
    )
}

pub(super) fn max_tool_output_total_chars() -> usize {
    env_usize_with_bounds(
        "HERMES_TUI_MAX_TOOL_OUTPUT_TOTAL_CHARS",
        DEFAULT_TOOL_OUTPUT_MAX_TOTAL_CHARS,
        2000,
        500_000,
    )
}

pub(in crate::tui) fn transcript_wrap_width(viewport_width: u16) -> u16 {
    viewport_width.clamp(1, TRANSCRIPT_HARD_WRAP_COLS)
}

pub(in crate::tui) fn stream_lane_budget(
    processing: bool,
    chunk_count: usize,
) -> (usize, Duration) {
    let profile = std::env::var("HERMES_PERF_AUTOPILOT_PROFILE")
        .ok()
        .map(|v| v.to_ascii_lowercase())
        .unwrap_or_else(|| "balanced".to_string());
    let mode = std::env::var("HERMES_PERF_AUTOPILOT_MODE")
        .ok()
        .map(|v| v.to_ascii_lowercase())
        .unwrap_or_else(|| "advisory".to_string());

    stream_lane_budget_from(mode.as_str(), profile.as_str(), processing, chunk_count)
}

pub(in crate::tui) fn stream_lane_budget_from(
    mode: &str,
    profile: &str,
    processing: bool,
    chunk_count: usize,
) -> (usize, Duration) {
    if mode == "off" {
        return (96, Duration::from_millis(6));
    }

    let mut cap = 96usize;
    let mut budget_ms = 6u64;

    match profile {
        "throughput" => {
            cap = 320;
            budget_ms = 16;
        }
        "quality" => {
            cap = 120;
            budget_ms = 8;
        }
        "reliability" => {
            cap = 192;
            budget_ms = 12;
        }
        "safety" => {
            cap = 96;
            budget_ms = 8;
        }
        _ => {}
    }

    if processing && chunk_count > 40 {
        cap = cap.max(224);
        budget_ms = budget_ms.max(12);
    }

    (cap, Duration::from_millis(budget_ms))
}

/// The nearest line to `expected_index` that shows `anchor_text`.
pub(in crate::tui) fn find_anchor_line_index(
    lines: &[Line<'static>],
    anchor_text: &str,
    expected_index: usize,
) -> Option<usize> {
    (0..lines.len())
        .filter(|index| lines[*index].to_string() == anchor_text)
        .min_by_key(|index| index.abs_diff(expected_index))
}

/// Takes the new size of the window. The rows for the old one stay, as the next frame needs them to
/// find the reader's place.
pub(in crate::tui) fn take_new_size<B: ratatui::backend::Backend>(
    terminal: &mut ratatui::Terminal<B>,
    state: &mut TuiState,
) {
    let _ = terminal.autoresize();
    if state.auto_follow_transcript {
        state.scroll_offset = 0;
    }
}

/// Render the full TUI frame.
pub fn render(frame: &mut Frame, app: &App, state: &mut TuiState, theme: &Theme) {
    let resolved = theme.resolved_styles();
    let colors = theme.colors.to_ratatui_colors();

    let size = frame.area();
    if size.width == 0 || size.height == 0 {
        return;
    }
    frame.render_widget(
        Block::default().style(Style::default().bg(colors.background)),
        size,
    );

    // Layout: header, body, input, status bar
    let header_height = 1;
    state.input_width = message_box::input_text_width(size.width);
    let input_rows = message_box::input_rows(&state.input, state.input_width).len();
    let input_height = input_rows.min(10) as u16 + 2;
    let status_height = 1;

    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height), // header
            Constraint::Min(5),                // body
            Constraint::Length(input_height),  // input
            Constraint::Length(status_height), // status
        ])
        .split(size);

    let header_area = vertical[0];
    let body_area = todo_panel::render(frame, app, state, vertical[1], &colors);
    let input_area = vertical[2];
    let status_area = vertical[3];

    let details_enabled = state.activity_lane_open && body_area.width >= 86;
    let body_split = if details_enabled {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(20), Constraint::Length(38)])
            .split(body_area)
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(20)])
            .split(body_area)
    };
    let messages_area = body_split[0];
    let details_area = if details_enabled {
        Some(body_split[1])
    } else {
        None
    };

    render_header(frame, app, header_area, &colors);

    // --- Render message history ---
    render_messages(frame, app, state, messages_area, &resolved, &colors);

    if let Some(details_area) = details_area {
        render_live_details(frame, &app.current_model, state, details_area, &colors);
    }

    // --- Render input area ---
    if let Some(pos) = render_input(frame, state, input_area, &colors) {
        frame.set_cursor_position(pos);
    }

    // --- Render completions as popup above composer ---
    if should_render_completions_popup(state) {
        render_completions_popup(
            frame,
            &state.completions,
            state.completion_index,
            messages_area,
            input_area,
            &colors,
        );
    }

    if let Some(modal) = state.modal.as_ref() {
        render_picker_modal(frame, modal, &colors);
    }

    // --- Render status bar ---
    render_status(frame, app, state, status_area, &colors);
}

pub(in crate::tui) fn draw_frame_now(
    tui: &mut Tui,
    tab: &mut tab_status::TabStatus<Stdout>,
    app: &App,
    state: &mut TuiState,
) -> Result<(), AgentError> {
    state.refresh_sticky_prompt(app);
    tab.update(
        state.processing,
        state.modal.as_ref().map(|modal| &modal.kind),
    );
    let active_theme = tui.theme().clone();
    if crate::checklist::take_drawn_over() {
        // `clear` would ask the terminal for its cursor position and compete with the key reader.
        let size = tui.terminal.size();
        size.and_then(|size| tui.terminal.resize(size.into()))
            .map_err(|e| AgentError::Config(e.to_string()))?;
    }
    tui.terminal
        .draw(|f| {
            colour_depth::draw_screen(f, app, state, &active_theme, |key| std::env::var(key).ok());
        })
        .map_err(|e| AgentError::Config(e.to_string()))?;
    state.approvals.shown(Instant::now());
    tab.set_title(workspace::tab_title(app, state));
    Ok(())
}

pub(in crate::tui) fn stream_event_completes_background_task(event: &Event) -> bool {
    matches!(
        event,
        Event::AgentRunComplete { .. } | Event::ManagedAppRunComplete { .. }
    )
}

pub(in crate::tui) fn should_render_completions_popup(state: &TuiState) -> bool {
    state.mode != InputMode::Normal
        && !state.processing
        && state.modal.is_none()
        && commands::is_slash_command(&state.input, None)
        && !state.input.contains('\n')
        && !state.history_search_active
        && !state.completions.is_empty()
}

pub(in crate::tui) fn restore_tui_composer_draft(app: &App, state: &mut TuiState) -> bool {
    match app.load_current_composer_draft() {
        Ok(Some(draft)) => {
            state.put_before_message(draft);
            state.refresh_completions_for_app(Some(app));
            state.status_message = "Restored unsent composer draft for this session.".to_string();
            true
        }
        Ok(None) => false,
        Err(err) => {
            tracing::warn!(error = %err, "failed to restore composer draft");
            false
        }
    }
}

/// Saves the text that is not sent yet: the waiting messages, then the composer's. Returns whether
/// it is saved.
pub(in crate::tui) fn persist_tui_composer_draft(app: &App, state: &mut TuiState) -> bool {
    let draft = app.composer_draft(queued_messages::unsent_text(state));
    state.draft_saver.save(&draft)
}

/// As `persist_tui_composer_draft`, for text that is still being typed: it is saved a little later.
pub(in crate::tui) fn persist_typed_composer_draft(app: &App, state: &mut TuiState) {
    let draft = app.composer_draft(queued_messages::unsent_text(state));
    state.draft_saver.typed(draft, Instant::now());
}

/// Shows how a slash command ended and settles the composer and the waiting messages. `draft_saved`
/// says whether the draft of the conversation before it, `earlier`, was saved.
pub(in crate::tui) fn finish_slash_command(
    app: &mut App,
    state: &mut TuiState,
    result: Result<(), AgentError>,
    earlier: &queued_messages::Conversation,
    draft_saved: bool,
    now: Instant,
) {
    state.todos.conversation_changed(app);
    let same_session = app.session_id == earlier.session_id;
    if !same_session && draft_saved {
        // Unsent text is the draft of the session it was typed in, and of no other.
        state.start_afresh(String::new());
    }
    // An undone turn leaves the waiting messages where they are.
    let mut keeps_queue = false;
    match result {
        Ok(()) => {
            state.finish_processing_cycle("✔ completed in");
            if let Some(prefill) = app.take_pending_input_prefill() {
                state.put_before_message(prefill);
                persist_tui_composer_draft(app, state);
                state.status_message =
                    "Prompt restored for editing. Press Enter to send.".to_string();
                keeps_queue = same_session;
            } else if same_session || !restore_tui_composer_draft(app, state) {
                state.status_message.clear();
            }
        }
        Err(e) => {
            state.finish_processing_cycle("✖ failed after");
            state.status_message = format!("Error: {}", e);
            state.push_activity(format!("✖ {}", e));
            app.push_ui_assistant(format!("Error: {}", e));
        }
    }
    if !keeps_queue {
        queued_messages::settle_conversation(app, state, earlier, draft_saved);
    }
    if !same_session && !draft_saved && !state.input.is_empty() {
        // The text could not be saved for its own session, so it is now a draft of this one.
        persist_tui_composer_draft(app, state);
    }
    state.rest_if_filled(now);
}

pub(in crate::tui) fn should_route_prompt_via_managed_agent(
    quorum_armed_once: bool,
    messages: &[Message],
) -> bool {
    if quorum_armed_once {
        return true;
    }
    messages.iter().any(|message| {
        message.role == hermes_core::MessageRole::System
            && message
                .content
                .as_deref()
                .unwrap_or_default()
                .starts_with("[QUORUM_MODE] ")
    })
}
