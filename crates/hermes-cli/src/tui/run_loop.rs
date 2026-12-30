// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

// ---------------------------------------------------------------------------
// Main TUI run loop
// ---------------------------------------------------------------------------

/// The TUI event for a terminal event, if it needs one. Windows also reports
/// each key's release, which must not act as a second press.
pub(super) fn tui_event(event: CrosstermEvent) -> Option<TerminalEvent> {
    match event {
        CrosstermEvent::Key(key) if key.kind != KeyEventKind::Release => {
            Some(TerminalEvent::Key(key))
        }
        CrosstermEvent::Resize(..) => Some(TerminalEvent::Resize),
        CrosstermEvent::Mouse(mouse) => Some(TerminalEvent::Mouse(mouse)),
        CrosstermEvent::Paste(text) => Some(TerminalEvent::Paste(text)),
        _ => None,
    }
}

/// The longest pause between the keys of a paste. Nobody types 2 keys this fast.
pub(super) const PASTED_KEY_GAP: Duration = Duration::from_millis(8);
/// Upper bound on events coalesced in one burst so a runaway stream cannot grow unboundedly.
pub(super) const MAX_PASTED_KEY_EVENTS: usize = 65_536;

/// The next terminal events, if there are any. With a `gap`, keys that follow each other within it
/// are read together, to find a paste that arrived as keys.
pub(super) fn next_events(
    mut read_within: impl FnMut(Duration) -> Option<CrosstermEvent>,
    gap: Option<Duration>,
) -> Vec<CrosstermEvent> {
    let mut events = Vec::from_iter(read_within(Duration::from_millis(16)));
    if let Some(gap) = gap {
        while events.len() < MAX_PASTED_KEY_EVENTS
            && events
                .last()
                .is_some_and(|event| pasted_char(event).is_some() || is_key_release(event))
        {
            // A key without an event of its own, such as the Ctrl of a line feed, can use up the
            // gap whilst more keys are ready. Those need no wait.
            let waits = [gap, Duration::ZERO, Duration::ZERO, Duration::ZERO];
            let Some(event) = waits.into_iter().find_map(&mut read_within) else {
                break;
            };
            events.push(event);
        }
    }
    join_pasted_lines(events)
}

/// Turns keys that were read together into one paste when they hold a line break with text behind
/// it. As keys, the line break would submit the first line on its own.
fn join_pasted_lines(mut events: Vec<CrosstermEvent>) -> Vec<CrosstermEvent> {
    let raw: String = events.iter().filter_map(pasted_char).collect();
    let text = raw.replace("\r\n", "\n").replace('\r', "\n");
    if text.trim_end_matches('\n').contains('\n') {
        events.retain(|event| pasted_char(event).is_none() && !is_key_release(event));
        events.insert(0, CrosstermEvent::Paste(text));
    } else {
        // 1 pasted line that ends in CRLF is 1 Enter.
        let mut last = None;
        events.retain(|event| {
            pasted_char(event).is_none_or(|c| last.replace(c) != Some('\r') || c != '\n')
        });
    }
    events
}

fn pasted_char(event: &CrosstermEvent) -> Option<char> {
    let CrosstermEvent::Key(key) = event else {
        return None;
    };
    match key.code {
        _ if key.kind == KeyEventKind::Release => None,
        // Windows reports a pasted CR as Enter and a pasted LF as Ctrl+Enter.
        KeyCode::Enter if key.modifiers == KeyModifiers::CONTROL => Some('\n'),
        KeyCode::Enter | KeyCode::Char('\r') if key.modifiers.is_empty() => Some('\r'),
        KeyCode::Char('\n') if key.modifiers.is_empty() => Some('\n'),
        KeyCode::Tab if key.modifiers.is_empty() => Some('\t'),
        _ => typed_char(key),
    }
}

pub(super) fn forward_terminal_events(
    shutdown: &std::sync::atomic::AtomicBool,
    mut poll_and_read: impl FnMut(Duration) -> Option<CrosstermEvent>,
    gap: Option<Duration>,
    event_sender: &mpsc::UnboundedSender<TimedEvent>,
) -> bool {
    let read_within = |wait| {
        (!shutdown.load(std::sync::atomic::Ordering::Relaxed))
            .then(|| poll_and_read(wait))
            .flatten()
    };
    let events = next_events(read_within, gap).into_iter();
    !message_box::join_typed(events.filter_map(tui_event))
        .into_iter()
        .any(|event| event_sender.send((event, Instant::now())).is_err())
}

fn is_key_release(event: &CrosstermEvent) -> bool {
    matches!(event, CrosstermEvent::Key(key) if key.kind == KeyEventKind::Release)
}

pub(super) enum TerminalEvent {
    Key(KeyEvent),
    Resize,
    Mouse(MouseEvent),
    Paste(String),
    /// 2 or more typed characters that were read together.
    Typed(String),
    /// Ctrl+C from outside the interface.
    Interrupt,
    Shutdown,
}

/// An event and when it was read. The interface can handle it much later.
type TimedEvent = (TerminalEvent, Instant);

pub(crate) fn can_submit_input(app: &mut App, state: &mut TuiState) -> bool {
    if state.processing {
        queued_messages::submit_during_reply(app, state);
        return false;
    }
    let nothing_typed = state.backtrack_edit.is_none() && state.input.trim().is_empty();
    if nothing_typed && state.queued.send_oldest() {
        return false;
    }
    state.backtrack_settle_submit(app)
}

pub(crate) fn draw_slash_command_frame(
    app: &mut App,
    state: &mut TuiState,
    input: &str,
    draw: impl FnOnce(&App, &mut TuiState) -> Result<(), AgentError>,
) -> Result<Option<String>, AgentError> {
    // Before the command runs, which can take minutes.
    app.push_ui_user(input.trim());
    let key = crate::billing::prepare_tui_charge_key(input);
    if let Some(key) = &key {
        app.push_ui_assistant(format!("Billing charge idempotency key: {key}"));
        state.jump_to_latest();
    }
    draw(app, state)?;
    Ok(key)
}

/// Whether a Ctrl+C read at `read_at` was for an editor that closed at `closed`. The terminal sends
/// it to both programs.
pub(super) fn was_for_editor(closed: Option<Instant>, read_at: Instant) -> bool {
    closed.is_some_and(|closed| read_at.saturating_duration_since(closed) < STOP_COOLDOWN)
}

/// Waits for a signal that ends the interface. `interrupted` runs for each Ctrl+C.
#[cfg(unix)]
pub(super) async fn wait_for_unix_signal(
    sigint: std::io::Result<tokio::signal::unix::Signal>,
    sigterm: std::io::Result<tokio::signal::unix::Signal>,
    sighup: std::io::Result<tokio::signal::unix::Signal>,
    interrupted: impl Fn(),
) {
    if let (Ok(mut sigint), Ok(mut sigterm), Ok(mut sighup)) = (sigint, sigterm, sighup) {
        loop {
            tokio::select! {
                Some(()) = sigint.recv() => interrupted(),
                _ = sigterm.recv() => break,
                _ = sighup.recv() => break,
            }
        }
    }
}

/// Runs `interrupted` for each Ctrl+C until `ctrl_c`, which waits for one, fails.
#[cfg(any(not(unix), test))]
pub(super) async fn wait_for_ctrl_c(
    ctrl_c: impl AsyncFn() -> std::io::Result<()>,
    interrupted: impl Fn(),
) {
    while ctrl_c().await.is_ok() {
        interrupted();
    }
}

pub(super) async fn shutdown_event(interrupted: impl Fn()) -> TerminalEvent {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        wait_for_unix_signal(
            signal(SignalKind::interrupt()),
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
            interrupted,
        )
        .await;
    }
    #[cfg(not(unix))]
    wait_for_ctrl_c(tokio::signal::ctrl_c, interrupted).await;
    TerminalEvent::Shutdown
}

/// Run the interactive TUI with the given App.
///
/// This is the main entry point for the interactive TUI mode.
/// It sets up the terminal, renders frames, and handles events.
pub async fn run(mut app: App) -> Result<(), AgentError> {
    crate::runtime_tool_wiring::wire_tui_clarify_backend(&app.tool_registry);
    let mut tui = Tui::new().map_err(|e| AgentError::Config(e.to_string()))?;
    let mut tab = tab_status::TabStatus::new(std::io::stdout(), |key| std::env::var(key).ok());
    let mut state = TuiState {
        show_timestamps: app.config.display.timestamps,
        ..TuiState::default()
    };
    restore_tui_composer_draft(&app, &mut state);
    app.load_input_history();
    let mut last_jobs_refresh = Instant::now()
        .checked_sub(Duration::from_secs(2))
        .unwrap_or_else(Instant::now);
    let mut last_pet_tick = Instant::now();
    app.set_stream_handle(Some(StreamHandle::from(tui.stream_sender())));
    let (approval_sender, mut approval_requests) = mpsc::unbounded_channel();
    if let Some(reason) = crate::skin_engine::active_skin_refusal() {
        app.push_ui_assistant(reason);
    }
    session_notes::show_setup_notice(&mut app);

    // Spawn crossterm event reader on a dedicated thread. Crossterm polling and
    // reads are synchronous; running them on the Tokio runtime can make abort
    // + await hang during TUI shutdown if the task is inside a terminal read.
    let (event_sender, mut terminal_events) = mpsc::unbounded_channel();
    let signal_sender = event_sender.clone();
    let mut pending_events = std::collections::VecDeque::new();
    let event_shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let event_shutdown_for_thread = std::sync::Arc::clone(&event_shutdown);
    let event_thread = std::thread::spawn(move || {
        while !event_shutdown_for_thread.load(std::sync::atomic::Ordering::Relaxed) {
            let Some(_reader) = crate::checklist::tui_event_reader() else {
                std::thread::sleep(Duration::from_millis(16));
                continue;
            };
            let poll_and_read = |wait| {
                crossterm::event::poll(wait)
                    .unwrap_or(false)
                    .then(|| crossterm::event::read().ok())
                    .flatten()
            };
            // Only Windows reports a paste as keys. Others report it as a paste.
            let gap = cfg!(windows).then_some(PASTED_KEY_GAP);
            if !forward_terminal_events(
                &event_shutdown_for_thread,
                poll_and_read,
                gap,
                &event_sender,
            ) {
                break;
            }
        }
    });
    // Spawn OS signal bridge so terminal close / signal-driven shutdowns
    // unwind the TUI and return control cleanly.
    let signal_task = tokio::spawn(async move {
        let interrupted = || {
            let _ = signal_sender.send((TerminalEvent::Interrupt, Instant::now()));
        };
        let shutdown = shutdown_event(interrupted).await;
        let _ = signal_sender.send((shutdown, Instant::now()));
    });
    let mut editor_closed = None;

    let mut frame_tick = tokio::time::interval(Duration::from_millis(60));
    frame_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut needs_redraw = true;
    let mut active_agent_task: Option<JoinHandle<()>> = None;

    // Main event loop
    'main_loop: while app.running {
        // Here, as the frame tick can wait for as long as other events keep coming.
        state.draft_saver.tick(Instant::now());
        needs_redraw |= start_day(&mut state, jiff::Zoned::now().date());
        needs_redraw |= show_provider_lists(&mut state).await;
        needs_redraw |= show_provider_models(&mut state, &app).await;
        needs_redraw |= state.workspace.poll(&app);
        needs_redraw |= sub_agent_list::show(&mut state).await;
        app.command_approval
            .ask_through(Some(approval_sender.clone()));
        tui.set_mouse_capture(app.mouse_enabled())
            .map_err(|e| AgentError::Config(e.to_string()))?;

        if let Some(theme_name) = app.take_pending_theme_change() {
            let applied = crate::skin_engine::resolve_theme(&theme_name);
            tui.set_theme(applied);
            // Clears the screen, so that the next frame draws every cell.
            let area = tui.terminal.get_frame().area();
            tui.terminal
                .resize(area)
                .map_err(|e| AgentError::Config(e.to_string()))?;
            state.transcript_cache = TranscriptCache::default();
            needs_redraw = true;
        }

        // Before the next message is sent, as that one arrives now.
        forget_redone_times(&mut state, &mut app);
        if let Some(task) = queued_messages::send_next(&mut app, &mut state, tui.stream_sender()) {
            active_agent_task = Some(task);
        }

        if needs_redraw {
            draw_frame_now(&mut tui, &mut tab, &app, &mut state)?;
            needs_redraw = false;
        }

        tokio::select! {
            biased;
            Some((event, read_at)) = next_terminal_event(&mut pending_events, &mut terminal_events) => {
                let Some(event) = approval_prompt::intercept(event, &mut state, read_at) else {
                    needs_redraw = true;
                    continue;
                };
                match event {
                    TerminalEvent::Paste(_) | TerminalEvent::Typed(_) => {
                        state.add_text(event, &mut app, read_at);
                        needs_redraw = true;
                    }
                    TerminalEvent::Key(key) => {
                        if is_ctrl_c(&key) {
                            handle_ctrl_c(
                                &mut app,
                                &mut state,
                                &mut active_agent_task,
                                &mut tui.stream_events,
                                read_at,
                            )
                            .await;
                            needs_redraw = true;
                            continue;
                        }
                        if state.modal_active() {
                            let action = state.handle_modal_key(key);
                            dispatch_modal_action(action, &mut app, &mut state).await?;
                            needs_redraw = true;
                            continue;
                        }
                        let input_before_key = state.input.clone();
                        let quit_reason = state.handle_key(key, &mut app).then_some("tui_quit");
                        if maybe_finish_tui_quit(quit_reason, &mut app, &mut state, &mut active_agent_task).await {
                            break 'main_loop;
                        }
                        let input_changed_by_key = state.input != input_before_key;

                        let is_submit = is_submit_shortcut(&key, &state.input);

                        if is_submit {
                            if queued_messages::submit_stop(
                                &mut app,
                                &mut state,
                                &mut active_agent_task,
                                &mut tui.stream_events,
                            )
                            .await
                            {
                                needs_redraw = true;
                                continue;
                            }
                            if !can_submit_input(&mut app, &mut state) {
                                needs_redraw = true;
                                continue;
                            }
                            let mut input = state.take_message(&mut app);
                            state.jump_to_latest();
                            let mut draft_saved = persist_tui_composer_draft(&app, &mut state);

                            if let Some(draft) = message_box::editor_draft(&app, &input) {
                                let edited = tui
                                    .hand_over(|| commands::compose_prompt_in_editor(&draft))
                                    .map_err(|e| AgentError::Config(e.to_string()))?;
                                editor_closed = Some(Instant::now());
                                input = state.edited_prompt(&app, &input, edited);
                                draft_saved = persist_tui_composer_draft(&app, &mut state);
                            }

                            if !input.is_empty() {
                                let handled_by_tui =
                                    try_handle_tui_slash_command(&mut app, &mut state, &input).await;

                                if !handled_by_tui {
                                    let trimmed = input.trim().to_string();
                                    if commands::is_slash_command(&trimmed, Some(&app.config)) {
                                        let command_name =
                                            trimmed.split_whitespace().next().unwrap_or("/");
                                        if command_name.eq_ignore_ascii_case("/quit")
                                            || command_name.eq_ignore_ascii_case("/exit")
                                        {
                                            app.push_ui_user(trimmed.clone());
                                            app.push_ui_assistant("Goodbye!");
                                            app.running = false;
                                            state.status_message.clear();
                                            state.completions.clear();
                                            state.completion_index = None;
                                            break 'main_loop;
                                        }
                                        state.begin_processing_cycle(&app.current_model);
                                        state.mark_blocking_action(format!(
                                            "running {command_name} command"
                                        ));
                                        state.status_message =
                                            format!("Running {command_name}…");
                                        let draw_fn = |a: &App, s: &mut TuiState| {
                                            draw_frame_now(&mut tui, &mut tab, a, s)
                                        };
                                        let prepared_charge_key = draw_slash_command_frame(&mut app, &mut state, &input, draw_fn)?;
                                        let conversation = queued_messages::Conversation::of(&app);
                                        let stop = app.interrupt_controller.clone();
                                        // No prompt can be drawn or answered until the command ends.
                                        app.command_approval.ask_through(None);
                                        let command = app.handle_input_with_charge_key(&input, prepared_charge_key.as_deref());
                                        let result = run_command_until_stopped(command, &stop, &mut terminal_events, &mut pending_events, &mut state.stopped_at).await;
                                        finish_slash_command(&mut app, &mut state, result, &conversation, draft_saved, Instant::now());
                                    } else if !trimmed.is_empty() {
                                        active_agent_task = send_typed(
                                            &mut app,
                                            &mut state,
                                            &trimmed,
                                            tui.stream_sender(),
                                        );
                                    }
                                }
                            }
                        }
                        else if input_changed_by_key {
                            persist_typed_composer_draft(&app, &mut state);
                        }
                        needs_redraw = true;
                    }
                    TerminalEvent::Resize => {
                        let _ = tui.terminal.autoresize();
                        state.transcript_cache = TranscriptCache::default();
                        if state.auto_follow_transcript {
                            state.scroll_offset = 0;
                        }
                        needs_redraw = true;
                    }
                    TerminalEvent::Mouse(mouse) => {
                        if !app.mouse_enabled() {
                            continue;
                        }
                        use crossterm::event::MouseEventKind;
                        match mouse.kind {
                            MouseEventKind::ScrollUp => {
                                state.scroll_history_up(1);
                            }
                            MouseEventKind::ScrollDown => {
                                state.scroll_history_down(1);
                            }
                            _ => {}
                        }
                        needs_redraw = true;
                    }
                    TerminalEvent::Interrupt if was_for_editor(editor_closed, read_at) => {}
                    TerminalEvent::Interrupt | TerminalEvent::Shutdown => {
                        queued_messages::interrupt(&app, &mut state);
                        abort_and_join_task(&mut active_agent_task).await;
                        finalize_interrupted_tui_session(&mut app, &mut state, "shutdown_signal");
                        state.finish_processing_cycle(INTERRUPTED_ACTIVITY);
                        state.stream_buffer.clear();
                        state.stream_muted = false;
                        state.stream_needs_break = false;
                        state.active_tools.clear();
                        app.running = false;
                        break 'main_loop;
                    }
                }
            }
            Some(request) = approval_requests.recv() => {
                state.approvals.push(request);
                needs_redraw = true;
            }
            Some(first) = tui.stream_events.recv() => {
                let (drain_cap, drain_budget) =
                    stream_lane_budget(state.processing, state.stream_chunk_count);
                let (task_completed, redraw) = drain_stream_lane_events(
                    &mut app,
                    &mut state,
                    &mut tui.stream_events,
                    first,
                    drain_cap,
                    drain_budget,
                );
                if task_completed {
                    active_agent_task = None;
                }
                if redraw {
                    needs_redraw = true;
                }
            }
            _ = frame_tick.tick() => {
                let previous_jobs = state.background_jobs_running;
                let previous_subagents = state.active_subagents_running;
                if last_jobs_refresh.elapsed() >= Duration::from_secs(1) {
                    state.background_jobs_running = app.running_background_job_count();
                    state.active_subagents_running = app.active_subagent_count();
                    last_jobs_refresh = Instant::now();
                }
                if state.processing {
                    state.tick_spinner();
                    state.maybe_emit_progress_pulse();
                    needs_redraw = true;
                }
                if app.pet_settings().enabled
                    && last_pet_tick.elapsed()
                        >= Duration::from_millis(app.pet_settings().tick_ms.clamp(120, 2000))
                {
                    state.tick_pet();
                    last_pet_tick = Instant::now();
                    needs_redraw = true;
                }
                if previous_jobs != state.background_jobs_running
                    || previous_subagents != state.active_subagents_running
                {
                    needs_redraw = true;
                }
            }
        }
    }

    app.interrupt_controller.interrupt(None);
    abort_and_join_task(&mut active_agent_task).await;
    app.discard_current_session_if_empty();
    log_disk_cleanup_session_end(app.tool_registry.disk_cleanup_session_end());
    event_shutdown.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = event_thread.is_finished().then(|| event_thread.join());
    signal_task.abort();
    let _ = signal_task.await;

    // Restore terminal
    drop(tab);
    tui.restore()
        .map_err(|e| AgentError::Config(e.to_string()))?;
    // The terminal may be gone by now.
    let _ = write!(std::io::stdout(), "{}", session_notes::resume_hint(&app));

    Ok(())
}

pub(super) fn log_disk_cleanup_session_end(
    summary: Option<hermes_tools::tools::disk_cleanup::CleanupSummary>,
) {
    if let Some(summary) = summary {
        let errors = summary.errors.len();
        tracing::debug!(
            deleted = summary.deleted,
            empty_dirs = summary.empty_dirs,
            freed = summary.freed,
            errors,
            "Rust disk-cleanup session-end quick pass completed"
        );
    }
}

/// How long a stopped turn has to end by itself, which keeps its tool calls and results.
const STOP_GRACE: Duration = Duration::from_secs(1);

/// How long Ctrl+C must rest after a stop before it exits, so a double press or a held key only
/// stops the work.
pub(super) const STOP_COOLDOWN: Duration = Duration::from_secs(1);

/// Ctrl+C, read at `read_at`: stops a running turn, or exits when nothing runs and nothing was
/// stopped just before it.
pub(super) async fn handle_ctrl_c(
    app: &mut App,
    state: &mut TuiState,
    active_agent_task: &mut Option<JoinHandle<()>>,
    stream_events: &mut mpsc::UnboundedReceiver<Event>,
    read_at: Instant,
) {
    let pressed_again = state
        .stopped_at
        .is_some_and(|stopped| read_at.saturating_duration_since(stopped) < STOP_COOLDOWN);
    if stop_running_turn(app, state, active_agent_task, stream_events).await {
        state.stopped_at = Some(Instant::now());
    } else if pressed_again {
        state.stopped_at = Some(Instant::now());
        state.status_message = "Stopped. Wait a second, then press Ctrl+C to exit.".to_string();
    } else {
        finish_tui_quit(app, state, active_agent_task, "ctrl_c").await;
    }
}

/// Ctrl+C or `/stop` whilst a turn runs: ends its work and keeps the interface and the conversation.
/// Returns `false` when no turn runs.
pub(super) async fn stop_running_turn(
    app: &mut App,
    state: &mut TuiState,
    active_agent_task: &mut Option<JoinHandle<()>>,
    stream_events: &mut mpsc::UnboundedReceiver<Event>,
) -> bool {
    let Some(mut turn) = active_agent_task.take() else {
        return false;
    };
    let redirect_requeued = queued_messages::interrupt(app, state);
    if tokio::time::timeout(STOP_GRACE, &mut turn).await.is_err() {
        // A quorum voter may have used up the first interrupt.
        app.interrupt_controller.interrupt(None);
        abort_and_join_task(&mut Some(turn)).await;
    }
    while let Ok(event) = stream_events.try_recv() {
        process_stream_lane_event(app, state, event);
    }
    if state.processing {
        // The turn was dropped before it could report what it did.
        keep_managed_prompt(app, state);
        finalize_interrupted_tui_session(app, state, "ctrl_c");
        app.push_ui_assistant(INTERRUPTED_NOTICE);
        state.finish_processing_cycle(INTERRUPTED_ACTIVITY);
        state.status_message.clear();
        state.stream_buffer.clear();
        state.stream_muted = false;
        state.stream_needs_break = false;
        state.active_tools.clear();
    }
    queued_messages::reply_stopped(app, state, redirect_requeued);
    true
}

/// After a managed turn that left no copy of the app: moves its prompt from the display into the
/// conversation and the input history.
pub(super) fn keep_managed_prompt(app: &mut App, state: &mut TuiState) {
    if let Some(prompt) = state.managed_prompt.take() {
        app.ui_messages.pop();
        // The copy that failed took the image hint of this prompt with it.
        let message = app.prepare_user_message(&prompt);
        app.messages.push(Message::user(message));
        app.remember_input(&prompt);
        app.abandon_quorum_turn();
    }
}

/// Returns the next held event before reading newer live events from `rx`.
pub(super) async fn next_terminal_event(
    pending: &mut std::collections::VecDeque<TimedEvent>,
    rx: &mut mpsc::UnboundedReceiver<TimedEvent>,
) -> Option<TimedEvent> {
    if let Some(event) = pending.pop_front() {
        return Some(event);
    }
    rx.recv().await
}

/// Runs a slash command, which holds the event loop, and lets Ctrl+C stop a reply it started.
/// Other input waits in `held` until the command ends. `stopped_at` is set when Ctrl+C was pressed.
pub(super) async fn run_command_until_stopped<T>(
    command: impl std::future::Future<Output = T>,
    stop: &InterruptController,
    input: &mut mpsc::UnboundedReceiver<TimedEvent>,
    held: &mut std::collections::VecDeque<TimedEvent>,
    stopped_at: &mut Option<Instant>,
) -> T {
    tokio::pin!(command);
    let mut waiting = Vec::new();
    let mut stopped = false;
    let done = loop {
        tokio::select! {
            biased;
            done = &mut command => break done,
            Some(event) = input.recv() => match event {
                (TerminalEvent::Key(key), _) if is_ctrl_c(&key) => {
                    stopped = true;
                    stop.interrupt(None);
                }
                other => waiting.push(other),
            },
        }
    };
    while let Ok(event) = input.try_recv() {
        match event {
            (TerminalEvent::Key(key), _) if is_ctrl_c(&key) => stopped = true,
            other => waiting.push(other),
        }
    }
    if stopped {
        *stopped_at = Some(Instant::now());
    }
    held.extend(waiting);
    done
}

async fn finish_tui_quit(
    app: &mut App,
    state: &mut TuiState,
    active_agent_task: &mut Option<JoinHandle<()>>,
    reason: &str,
) {
    queued_messages::interrupt(app, state);
    abort_and_join_task(active_agent_task).await;
    if state.processing {
        finalize_interrupted_tui_session(app, state, reason);
    }
    app.running = false;
}

pub(super) async fn maybe_finish_tui_quit(
    reason: Option<&str>,
    app: &mut App,
    state: &mut TuiState,
    active_agent_task: &mut Option<JoinHandle<()>>,
) -> bool {
    if let Some(reason) = reason {
        finish_tui_quit(app, state, active_agent_task, reason).await;
    }
    reason.is_some()
}

pub(super) async fn dispatch_modal_action(
    action: ModalAction,
    app: &mut App,
    state: &mut TuiState,
) -> Result<(), AgentError> {
    match action {
        ModalAction::Close => {
            state.close_modal();
            state.status_message = "Picker closed".to_string();
        }
        ModalAction::Confirm => {
            let input_before_confirm = state.input.clone();
            process_modal_confirm(state, app).await?;
            if state.input != input_before_confirm {
                persist_tui_composer_draft(app, state);
            }
        }
        ModalAction::DisconnectProvider => {
            process_modal_disconnect(state, app).await?;
        }
        ModalAction::None => {}
    }
    // A key that is held or pressed twice in a picker must not send or clear unsent text.
    if !state.modal_active() {
        state.rest_if_filled(Instant::now());
    }
    Ok(())
}

/// The picker provider `/model <arg>` names: the argument itself when the
/// curated table lists it, else its canonical id (so `togetherai` opens
/// `together`).
pub(super) fn model_command_provider(arg: &str) -> Option<String> {
    let providers = crate::model_switch::curated_provider_slugs();
    let raw = arg.to_ascii_lowercase();
    let canonical = hermes_core::providers::canonical_provider_id(&raw);
    [raw, canonical]
        .into_iter()
        .find(|candidate| providers.iter().any(|p| p.eq_ignore_ascii_case(candidate)))
}

pub(super) async fn try_handle_tui_slash_command(
    app: &mut App,
    state: &mut TuiState,
    input: &str,
) -> bool {
    let handled = run_tui_slash_command(app, state, input).await;
    state.rest_if_filled(Instant::now());
    handled
}

async fn run_tui_slash_command(app: &mut App, state: &mut TuiState, input: &str) -> bool {
    if sub_agent_list::is_list_command(input) {
        sub_agent_list::open(state, app);
        return true;
    }
    let Some((cmd, args)) = parse_slash_parts(input) else {
        return false;
    };
    if cmd.eq_ignore_ascii_case("/ask") || cmd.eq_ignore_ascii_case("/question") {
        match parse_interactive_question_request(input) {
            Ok(request) => {
                open_interactive_question_modal(state, request);
                state.status_message = "Interactive question ready. Choose an answer.".to_string();
            }
            Err(message) => {
                state.status_message = message.clone();
                app.push_ui_assistant(message);
            }
        }
        return true;
    }
    if cmd.eq_ignore_ascii_case("/timestamps") || cmd.eq_ignore_ascii_case("/ts") {
        let (mut message, persist) = state.apply_timestamps_command(&args);
        if let Some(show_timestamps) = persist {
            let value = if show_timestamps { "true" } else { "false" };
            if let Err(err) =
                hermes_config::set_user_config_value(&app.state_root, "display.timestamps", value)
            {
                message.push_str(&format!("\nFailed to save display.timestamps: {err}"));
            }
        }
        app.push_ui_assistant(message);
        return true;
    }
    if cmd.eq_ignore_ascii_case("/model") {
        if args.is_empty() || (args.len() == 1 && args[0].eq_ignore_ascii_case("list")) {
            open_model_provider_modal(state, app).await;
            state.status_message = "Choose provider, then model".to_string();
            return true;
        }
        if let [arg] = args.as_slice() {
            if let Some(provider) = model_command_provider(arg) {
                open_provider_model_modal(state, &provider);
                state.status_message = format!("Choose {provider} model");
                return true;
            }
        }
        return false;
    }
    if cmd.eq_ignore_ascii_case("/personality")
        && (args.is_empty() || (args.len() == 1 && args[0].eq_ignore_ascii_case("list")))
    {
        open_personality_modal(state, app);
        state.status_message = "Choose personality".to_string();
        return true;
    }
    if (cmd.eq_ignore_ascii_case("/skin") || cmd.eq_ignore_ascii_case("/skins"))
        && (args.is_empty()
            || (args.len() == 1
                && (args[0].eq_ignore_ascii_case("list")
                    || args[0].eq_ignore_ascii_case("status")
                    || args[0].eq_ignore_ascii_case("show"))))
    {
        open_skin_modal(state);
        state.status_message = "Choose skin".to_string();
        return true;
    }
    if cmd.eq_ignore_ascii_case("/toolcards")
        && args
            .first()
            .is_some_and(|a| a.eq_ignore_ascii_case("export"))
    {
        let export_path = hermes_config::hermes_home().join("logs/toolcards-export.txt");
        let mut out = String::new();
        for msg in app
            .transcript_messages()
            .iter()
            .filter(|m| m.role == hermes_core::MessageRole::Tool)
        {
            if let Some(content) = msg.content.as_deref() {
                out.push_str(content);
                out.push_str("\n\n---\n\n");
            }
        }
        if let Err(err) = tokio::fs::write(&export_path, out).await {
            state.status_message = format!("Export failed: {}", err);
        } else {
            state.status_message = format!("Exported tool cards to {}", export_path.display());
            app.push_ui_assistant(format!(
                "Exported tool cards to `{}`.",
                export_path.display()
            ));
        }
        return true;
    }
    false
}

pub(super) fn drain_stream_lane_events(
    app: &mut App,
    state: &mut TuiState,
    rx: &mut mpsc::UnboundedReceiver<Event>,
    first: Event,
    drain_cap: usize,
    drain_budget: Duration,
) -> (bool, bool) {
    let mut task_completed = stream_event_completes_background_task(&first);
    let mut redraw = process_stream_lane_event(app, state, first);
    let drain_started = Instant::now();
    for _ in 0..drain_cap {
        match rx.try_recv() {
            Ok(next) => {
                task_completed |= stream_event_completes_background_task(&next);
                redraw |= process_stream_lane_event(app, state, next);
                if drain_started.elapsed() >= drain_budget {
                    break;
                }
            }
            Err(
                tokio::sync::mpsc::error::TryRecvError::Empty
                | tokio::sync::mpsc::error::TryRecvError::Disconnected,
            ) => break,
        }
    }
    (task_completed, redraw)
}

/// Sends `prompt` as the next turn. Returns `None` when the turn could not start.
pub(super) fn start_turn(
    app: &mut App,
    state: &mut TuiState,
    prompt: &str,
    stream_tx: mpsc::UnboundedSender<Event>,
) -> Option<JoinHandle<()>> {
    if !should_route_prompt_via_managed_agent(app.quorum_armed_once, &app.messages) {
        return spawn_tui_direct_agent_turn(app, state, prompt, stream_tx);
    }
    // Quorum/system-hint turns must run through App::run_agent
    // so fanout orchestration, artifact persistence, and arm/disarm
    // behavior remain correct. Run it on a cloned App so the
    // render loop can keep drawing live activity while the
    // worker mutates/persists the final session state.
    app.interrupt_controller.clear_interrupt();
    let mut worker_app = app.clone();
    worker_app.preserve_interrupt_on_next_run = true;
    app.push_ui_user(prompt);
    state.begin_processing_cycle(&app.current_model);
    state.mark_blocking_action("running managed quorum/system turn");
    state.managed_prompt = Some(prompt.to_string());
    state.status_message = "Running managed agent turn…".to_string();
    let prompt = prompt.to_string();
    Some(tokio::spawn(async move {
        let started = Instant::now();
        let result = worker_app
            .handle_input(&prompt)
            .await
            .map(|_| Box::new(worker_app))
            .map_err(|e| e.to_string());
        let _ = stream_tx.send(Event::ManagedAppRunComplete {
            result,
            elapsed_secs: started.elapsed().as_secs_f64(),
        });
    }))
}

/// Sends a message from the box, which gets it back when its turn cannot start.
pub(super) fn send_typed(
    app: &mut App,
    state: &mut TuiState,
    message: &str,
    stream_tx: mpsc::UnboundedSender<Event>,
) -> Option<JoinHandle<()>> {
    let task = start_turn(app, state, message, stream_tx);
    if task.is_none() {
        state.put_before_message(message.to_string());
        persist_tui_composer_draft(app, state);
        state.rest_if_filled(Instant::now());
    }
    task
}

/// Queue a non-managed interactive prompt on a background Tokio task so stream
/// chunks render live in the TUI event loop.
pub(super) fn spawn_tui_direct_agent_turn(
    app: &mut App,
    state: &mut TuiState,
    trimmed: &str,
    stream_tx: mpsc::UnboundedSender<Event>,
) -> Option<JoinHandle<()>> {
    app.remember_input(trimmed);
    if let Err(err) = app.check_tool_snapshot_sync(true) {
        state.status_message = format!("Error: {err}");
        state.push_activity(format!("✖ {err}"));
        app.push_ui_assistant(format!("Error: {err}"));
        return None;
    }
    let user_message = app.prepare_user_message(trimmed);
    app.messages.push(Message::user(user_message));

    // An earlier stop must not end this turn.
    app.interrupt_controller.clear_interrupt();
    state.begin_processing_cycle(&app.current_model);
    state.status_message = "Processing...".to_string();

    let agent = app.agent.clone();
    agent.set_session_spent_usd(app.session_cost_usd);
    let stream_enabled = app.config.streaming.enabled;
    let tool_schemas = app.tool_schemas.clone();
    let messages = app.messages.clone();
    let stream_handle = app.stream_handle.clone();

    Some(tokio::spawn(async move {
        let started = Instant::now();
        let result = if stream_enabled {
            let stream_cb: Option<Box<dyn Fn(hermes_core::StreamChunk) + Send + Sync>> =
                stream_handle.map(|h| {
                    Box::new(move |chunk: hermes_core::StreamChunk| {
                        h.send_chunk(chunk);
                    }) as Box<dyn Fn(hermes_core::StreamChunk) + Send + Sync>
                });
            agent
                .run_stream(messages, Some(tool_schemas), stream_cb)
                .await
        } else {
            agent.run(messages, Some(tool_schemas)).await
        };
        let _ = stream_tx.send(Event::AgentRunComplete {
            result: result.map_err(|e| e.to_string()),
            elapsed_secs: started.elapsed().as_secs_f64(),
        });
    }))
}
