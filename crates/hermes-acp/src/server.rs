//! ACP server (JSON-RPC over stdin/stdout).
//!
//! Full implementation with:
//! - Agent capabilities declaration
//! - Session state machine (create/resume/complete/cancel)
//! - Message streaming support
//! - Tool approval callback integration
//! - MCP server config block generation
//! - Progress events (thinking, tool_call, tool_result steps)

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use tokio::io::AsyncRead;
use tokio::io::AsyncWrite;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinError;
use tokio::task::JoinSet;

use crate::events::AcpEvent;
use crate::events::EventSink;
use crate::handler::AcpHandler;
use crate::permissions::PermissionStore;
use crate::protocol::AcpMethod;
use crate::protocol::AcpRequest;
use crate::protocol::AcpResponse;
use crate::session::SessionManager;
use crate::session::SessionPhase;

mod frame_reader;
use frame_reader::BoundedFrameReader;
use frame_reader::FrameReadOutcome;
use frame_reader::MAX_ACP_LINE_BYTES;

/// Requests whose session updates are written before their response: a load
/// or resume replays the history first, and no update for a closed session
/// follows the close's answer (unless the close gave up waiting for its turn).
fn flush_events_before_response(method: &str) -> bool {
    use AcpMethod::{CloseSession as Close, LoadSession as Load, ResumeSession as Resume};
    matches!(AcpMethod::from(method), Load | Resume | Close)
}

/// ACP JSON-RPC server with full protocol support.
pub struct AcpServer {
    handler: Arc<dyn AcpHandler>,
    event_sink: Arc<EventSink>,
    session_manager: Arc<SessionManager>,
    permission_store: Arc<PermissionStore>,
}

impl AcpServer {
    pub fn new(handler: Arc<dyn AcpHandler>) -> Self {
        Self {
            handler,
            event_sink: Arc::new(EventSink::default()),
            session_manager: Arc::new(SessionManager::new()),
            permission_store: Arc::new(PermissionStore::new()),
        }
    }

    /// Create a server with shared session manager and event sink.
    pub fn with_components(
        handler: Arc<dyn AcpHandler>,
        session_manager: Arc<SessionManager>,
        event_sink: Arc<EventSink>,
        permission_store: Arc<PermissionStore>,
    ) -> Self {
        Self {
            handler,
            event_sink,
            session_manager,
            permission_store,
        }
    }

    /// Get a reference to the event sink.
    pub fn event_sink(&self) -> &Arc<EventSink> {
        &self.event_sink
    }

    /// Get a reference to the session manager.
    pub fn session_manager(&self) -> &Arc<SessionManager> {
        &self.session_manager
    }

    /// Get a reference to the permission store.
    pub fn permission_store(&self) -> &Arc<PermissionStore> {
        &self.permission_store
    }

    /// Run the server, reading JSON-RPC requests from stdin and writing
    /// responses to stdout.
    pub async fn run(&self) -> Result<(), Box<dyn std::error::Error>> {
        tracing::info!("ACP server started, listening on stdin");
        self.run_on(tokio::io::stdin(), tokio::io::stdout()).await
    }

    /// Run the server on a reader and writer (stdio, tests or another
    /// transport).
    ///
    /// A prompt runs in the background: its `session/update` notifications
    /// are written as they are pushed and before its response, and
    /// `session/cancel`, `/steer` and other requests are handled whilst it
    /// runs. A request that starts a session (new, load, resume or fork)
    /// also runs in the background, as starting the MCP servers it names
    /// can be slow, and so does `session/close`, as it waits up to 10 s for
    /// the session's turn to end. Other requests are handled one at a time in arrival
    /// order. A notification (a request without an `id`) gets no response.
    /// Returns once the reader ends and every background request has
    /// answered.
    pub async fn run_on<R, W>(&self, reader: R, writer: W) -> Result<(), Box<dyn std::error::Error>>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        self.run_on_with_max_line_bytes(reader, writer, MAX_ACP_LINE_BYTES)
            .await
    }

    pub(crate) async fn run_on_with_max_line_bytes<R, W>(
        &self,
        reader: R,
        writer: W,
        max_line_bytes: usize,
    ) -> Result<(), Box<dyn std::error::Error>>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let (tx, rx) = mpsc::unbounded_channel::<String>();
        let mut state = RunLoopState {
            frames: BoundedFrameReader::new(reader, max_line_bytes),
            writer,
            rx,
            outbox: Arc::new(Mutex::new(tx)),
            prompts: Prompts::default(),
            reading: true,
            max_line_bytes,
        };

        loop {
            if !state.reading && state.prompts.tasks.is_empty() {
                self.flush_remaining(&mut state).await?;
                return Ok(());
            }
            self.run_select_step(&mut state).await?;
        }
    }

    async fn run_select_step<R, W>(
        &self,
        state: &mut RunLoopState<R, W>,
    ) -> Result<(), Box<dyn std::error::Error>>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        // Unbiased, so a stream of updates cannot hold off reading a cancel.
        tokio::select! {
            Some(line) = state.rx.recv() => {
                write_and_maybe_flush(&mut state.writer, &line, state.rx.is_empty()).await?;
            }
            Some(joined) = state.prompts.tasks.join_next_with_id(), if !state.prompts.tasks.is_empty() => {
                self.handle_task_join(&mut state.prompts, joined, &state.outbox);
            }
            frame = state.frames.next_frame(), if state.reading => {
                state.reading = self
                    .handle_frame(frame?, &state.outbox, &mut state.prompts, state.max_line_bytes)
                    .await;
            }
        }
        Ok(())
    }

    async fn flush_remaining<R, W>(&self, state: &mut RunLoopState<R, W>) -> std::io::Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        send_events(&lock(&state.outbox), self.event_sink.drain_all());
        while let Ok(line) = state.rx.try_recv() {
            write_line(&mut state.writer, &line).await?;
        }
        state.writer.flush().await
    }

    fn handle_task_join(
        &self,
        prompts: &mut Prompts,
        joined: Result<(tokio::task::Id, ()), JoinError>,
        outbox: &Outbox,
    ) {
        match joined {
            Ok((id, ())) => {
                prompts.requests.remove(&id);
            }
            Err(error) => self.request_failed(prompts, error, outbox),
        }
    }

    async fn handle_frame(
        &self,
        outcome: FrameReadOutcome,
        outbox: &Outbox,
        prompts: &mut Prompts,
        max_line_bytes: usize,
    ) -> bool {
        match outcome {
            FrameReadOutcome::Line(line) => {
                self.dispatch(&line, outbox, prompts).await;
                true
            }
            FrameReadOutcome::Oversized { dropped_bytes } => {
                tracing::warn!(dropped_bytes, max_line_bytes, "ACP line exceeds max size");
                let error = AcpResponse::error(None, -32600, "Request line exceeds maximum size");
                send(&lock(outbox), &error);
                true
            }
            FrameReadOutcome::Eof => false,
        }
    }

    /// A background request (a prompt, a session start or a close) whose task
    /// panicked: answer it with an error, mark a prompt's session failed,
    /// and keep serving the others.
    fn request_failed(
        &self,
        prompts: &mut Prompts,
        error: tokio::task::JoinError,
        outbox: &Outbox,
    ) {
        tracing::error!("ACP request task failed: {error}");
        let (request_id, session_id, seq) =
            prompts.requests.remove(&error.id()).unwrap_or_default();
        // Ends the session's turn only if it was this prompt's.
        if let Some(seq) = seq {
            self.session_manager
                .finish_turn(&session_id, seq, SessionPhase::Failed);
        }
        if request_id.is_some() {
            send(
                &lock(outbox),
                &AcpResponse::error(request_id, -32603, "Internal error: the request failed"),
            );
        }
    }

    async fn dispatch(&self, line: &str, outbox: &Outbox, prompts: &mut Prompts) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let request: AcpRequest = match serde_json::from_str(line) {
            Ok(request) => request,
            Err(e) => {
                let error = AcpResponse::error(None, -32700, format!("Parse error: {}", e));
                send(&lock(outbox), &error);
                return;
            }
        };

        if AcpMethod::from(request.method.as_str()) == AcpMethod::Prompt {
            self.spawn_prompt(request, outbox, prompts);
            return;
        }
        if answers_in_background(&request.method) {
            self.spawn_in_background(request, outbox, prompts);
            return;
        }
        answer(
            self.handler.clone(),
            self.event_sink.clone(),
            outbox.clone(),
            request,
        )
        .await;
    }

    fn spawn_prompt(&self, request: AcpRequest, outbox: &Outbox, prompts: &mut Prompts) {
        let session_id = prompt_session_id(&request);
        // Numbered before anything else is read, so a cancel that follows
        // covers this prompt even if its turn has not started.
        let seq = self.session_manager.prompt_received(&session_id);
        let request_id = request.id.clone();
        let task = prompts.tasks.spawn(run_prompt(
            self.handler.clone(),
            self.event_sink.clone(),
            outbox.clone(),
            session_id.clone(),
            seq,
            request,
        ));
        prompts
            .requests
            .insert(task.id(), (request_id, session_id, seq));
    }

    fn spawn_in_background(&self, request: AcpRequest, outbox: &Outbox, prompts: &mut Prompts) {
        // Starting a client's MCP servers can take up to their connect
        // timeout, and a close waits up to 10 s for the session's turn to
        // end, so neither may hold off a cancel or other requests.
        let request_id = request.id.clone();
        let task = prompts.tasks.spawn(answer(
            self.handler.clone(),
            self.event_sink.clone(),
            outbox.clone(),
            request,
        ));
        prompts
            .requests
            .insert(task.id(), (request_id, String::new(), None));
    }
}

/// The requests that start the MCP servers a client names, and
/// `session/close`.
fn answers_in_background(method: &str) -> bool {
    use AcpMethod::{CloseSession, ForkSession, LoadSession, NewSession, ResumeSession};
    matches!(
        AcpMethod::from(method),
        NewSession | LoadSession | ResumeSession | ForkSession | CloseSession
    )
}

/// Handle a request other than a prompt and write its response with the
/// session updates it generated.
async fn answer(
    handler: Arc<dyn AcpHandler>,
    event_sink: Arc<EventSink>,
    outbox: Outbox,
    request: AcpRequest,
) {
    let flush_before_response = flush_events_before_response(&request.method);
    let notification = request.id.is_none();
    let response = handler.handle_request(request).await;
    let out = lock(&outbox);
    if flush_before_response {
        send_events(&out, event_sink.drain_all());
    }
    if !notification {
        send(&out, &response);
    }
    if !flush_before_response {
        // Most responses are followed by the session/update
        // notifications the handler generated.
        send_events(&out, event_sink.drain_all());
    }
}

/// Requests running in the background (prompts, session starts and closes), with
/// the request and session of each, so one that panics can still be
/// answered.
#[derive(Default)]
struct Prompts {
    tasks: JoinSet<()>,
    requests: HashMap<tokio::task::Id, (Option<serde_json::Value>, String, Option<u64>)>,
}

struct RunLoopState<R, W> {
    frames: BoundedFrameReader<R>,
    writer: W,
    rx: UnboundedReceiver<String>,
    outbox: Outbox,
    prompts: Prompts,
    reading: bool,
    max_line_bytes: usize,
}

fn prompt_session_id(request: &AcpRequest) -> String {
    request
        .params
        .as_ref()
        .and_then(|params| params.get("sessionId").or_else(|| params.get("session_id")))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Output lines waiting for the writer. Holding the lock across a drain of
/// the event sink and its sends keeps updates in the order they were pushed.
type Outbox = Arc<Mutex<UnboundedSender<String>>>;

fn lock(outbox: &Outbox) -> std::sync::MutexGuard<'_, UnboundedSender<String>> {
    outbox
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Run one prompt, writing its session's updates as they are pushed, then
/// the rest of them and its response.
async fn run_prompt(
    handler: Arc<dyn AcpHandler>,
    event_sink: Arc<EventSink>,
    outbox: Outbox,
    session_id: String,
    seq: Option<u64>,
    request: AcpRequest,
) {
    let notification = request.id.is_none();
    let turn = crate::session::PROMPT_SEQ.scope(seq, handler.handle_request(request));
    tokio::pin!(turn);
    let response = loop {
        let pushed = event_sink.pushed();
        tokio::pin!(pushed);
        pushed.as_mut().enable();
        send_events(&lock(&outbox), event_sink.drain_for_session(&session_id));
        tokio::select! {
            response = &mut turn => break response,
            _ = pushed => {}
        }
    };
    let out = lock(&outbox);
    send_events(&out, event_sink.drain_for_session(&session_id));
    if !notification {
        send(&out, &response);
    }
}

fn send(out: &UnboundedSender<String>, value: &impl serde::Serialize) {
    match serde_json::to_string(value) {
        // The receiver lives as long as the read loop; a failed send means
        // the server is returning and nothing more can be written.
        Ok(json) => {
            let _ = out.send(json);
        }
        Err(e) => tracing::error!("ACP output not serialisable: {e}"),
    }
}

/// Send each event that has an ACP form as a `session/update` notification.
fn send_events(out: &UnboundedSender<String>, events: Vec<AcpEvent>) {
    for params in events.iter().filter_map(AcpEvent::session_update_params) {
        send(
            out,
            &serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": params,
            }),
        );
    }
}

async fn write_and_maybe_flush(
    writer: &mut (impl AsyncWrite + Unpin),
    line: &str,
    flush: bool,
) -> std::io::Result<()> {
    write_line(writer, line).await?;
    if flush {
        writer.flush().await?;
    }
    Ok(())
}

async fn write_line(writer: &mut (impl AsyncWrite + Unpin), line: &str) -> std::io::Result<()> {
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await
}

/// Generate an MCP server config block for embedding in an ACP session.
///
/// This creates a stdio-based MCP server entry that points to the hermes
/// binary, suitable for inclusion in the ACP session's `mcp_servers` list.
pub fn generate_mcp_server_config(hermes_binary: &str) -> serde_json::Value {
    serde_json::json!({
        "hermes": {
            "command": hermes_binary,
            "args": ["mcp", "serve"],
            "env": {}
        }
    })
}

#[cfg(test)]
mod frame_reader_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_streaming;
