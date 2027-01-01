// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Async loopback `hermes-gateway-v1` JSON-RPC client with bounded multiplexing and clean close.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::SinkExt;
use futures_util::StreamExt;
use futures_util::stream::SplitSink;
use futures_util::stream::SplitStream;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::time;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::Utf8Bytes;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use crate::gateway::GATEWAY_PROTOCOL;
use crate::gateway::SHARED_GATEWAY_PROTOCOL;
use crate::rpc::connect;
use crate::rpc::connect::RpcConfig;
use crate::rpc::connect::WsStream;
use crate::rpc::error::RpcError;
use crate::rpc::token::GatewayToken;
use crate::rpc::wire;
use crate::rpc::wire::GatewayNotification;
use crate::rpc::wire::LoopbackTarget;
use crate::rpc::wire::RpcFrame;
use crate::so_far::RepliesSoFar;

type ReplySender = oneshot::Sender<Result<Value, RpcError>>;

/// Asynchronous gateway event delivered to the desktop session bridge.
#[derive(Debug, Clone, PartialEq)]
pub enum RpcEvent {
    Notification(GatewayNotification),
    Disconnected { reason: String },
}

enum ClientCommand {
    Request {
        id: u64,
        method: String,
        params: Value,
        reply: ReplySender,
    },
    Close,
}

// Only a recovered connection needs this shared choice across IPC client clones.
struct RecoveredSession {
    id: Box<str>,
    superseded: AtomicBool,
}

/// Cloneable handle to an active loopback gateway WebSocket session.
#[derive(Clone)]
pub struct RpcClient {
    commands: mpsc::UnboundedSender<ClientCommand>,
    next_id: Arc<AtomicU64>,
    request_timeout: Duration,
    session_authority: bool,
    replay_epoch: Arc<str>,
    recovered: Option<Arc<RecoveredSession>>,
    so_far: RepliesSoFar,
}

impl RpcClient {
    /// Connects to a validated loopback gateway, verifies the handshake and `gateway.ready`
    /// announcement, and spawns the multiplexed I/O loop. Returns the client handle, event
    /// stream, and `replay_epoch`.
    pub async fn connect(
        target: &LoopbackTarget,
        token: Option<&GatewayToken>,
        config: RpcConfig,
    ) -> Result<(Self, mpsc::Receiver<RpcEvent>, String), RpcError> {
        let (socket, ready) = connect::open_websocket(target, token, &config).await?;
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (evt_tx, evt_rx) = mpsc::channel(config.event_capacity.max(1));

        let so_far = RepliesSoFar::default();
        tokio::spawn(io_loop(socket, cmd_rx, evt_tx, so_far.clone(), config));

        let client = Self {
            commands: cmd_tx,
            next_id: Arc::new(AtomicU64::new(1)),
            request_timeout: config.request_timeout,
            session_authority: ready.session_authority,
            replay_epoch: Arc::from(ready.replay_epoch.as_str()),
            recovered: None,
            so_far,
        };
        Ok((client, evt_rx, ready.replay_epoch))
    }

    pub(crate) fn set_recovery(&mut self, id: &str) {
        self.recovered = Some(Arc::new(RecoveredSession {
            id: id.into(),
            superseded: AtomicBool::new(false),
        }));
    }

    pub(crate) fn initial_recovery(&self) -> Option<&str> {
        let recovered = self.recovered.as_ref()?;
        (!recovered.superseded.load(Ordering::Acquire)).then_some(&recovered.id)
    }

    /// The starts of running replies, which this connection's stream needs.
    pub(crate) fn replies_so_far(&self) -> &RepliesSoFar {
        &self.so_far
    }

    pub(crate) fn note_selection(&self) {
        if let Some(recovered) = &self.recovered {
            recovered.superseded.store(true, Ordering::Release);
        }
    }

    /// Returns whether this connection negotiated canonical `session_authority` semantics.
    #[must_use]
    pub fn has_session_authority(&self) -> bool {
        self.session_authority
    }

    /// Returns the `replay_epoch` the gateway announced for this connection.
    #[must_use]
    pub fn replay_epoch(&self) -> &str {
        &self.replay_epoch
    }

    /// Returns the wire protocol label negotiated for this connection.
    #[must_use]
    pub fn protocol_name(&self) -> &'static str {
        if self.session_authority {
            GATEWAY_PROTOCOL
        } else {
            SHARED_GATEWAY_PROTOCOL
        }
    }

    /// Sends one typed JSON-RPC 2.0 request and awaits its reply within `request_timeout`.
    pub async fn request<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> Result<T, RpcError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.commands
            .send(ClientCommand::Request {
                id,
                method: method.to_owned(),
                params,
                reply: reply_tx,
            })
            .map_err(|_| RpcError::Closed)?;

        let raw = time::timeout(self.request_timeout, reply_rx)
            .await
            .map_err(|_| RpcError::Timeout)?
            .map_err(|_| RpcError::Closed)??;

        serde_json::from_value(raw)
            .map_err(|_| RpcError::Protocol("it is not in the expected form"))
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.commands.is_closed()
    }

    /// Requests a graceful WebSocket close and stops the background I/O loop.
    pub fn close(&self) {
        let _ = self.commands.send(ClientCommand::Close);
    }
}

async fn io_loop(
    socket: WsStream,
    mut commands: mpsc::UnboundedReceiver<ClientCommand>,
    events: mpsc::Sender<RpcEvent>,
    so_far: RepliesSoFar,
    config: RpcConfig,
) {
    let (mut sink, mut stream) = socket.split();
    let mut pending: HashMap<u64, ReplySender> = HashMap::new();
    let outcome = serve_loop(
        &mut sink,
        &mut stream,
        &mut pending,
        &mut commands,
        &events,
        &so_far,
        &config,
    )
    .await;

    // Wake pending callers only after they can see that the socket has closed.
    drop(commands);
    let end_error = outcome.err().unwrap_or(RpcError::Closed);
    for (_, reply) in pending {
        let _ = reply.send(Err(end_error.clone()));
    }
    let close_frame = CloseFrame {
        code: CloseCode::Normal,
        reason: Utf8Bytes::from_static(""),
    };
    let _ = time::timeout(
        config.close_timeout,
        sink.send(Message::Close(Some(close_frame))),
    )
    .await;
    let _ = events
        .send(RpcEvent::Disconnected {
            reason: end_error.to_string(),
        })
        .await;
}

async fn serve_loop(
    sink: &mut SplitSink<WsStream, Message>,
    stream: &mut SplitStream<WsStream>,
    pending: &mut HashMap<u64, ReplySender>,
    commands: &mut mpsc::UnboundedReceiver<ClientCommand>,
    events: &mpsc::Sender<RpcEvent>,
    so_far: &RepliesSoFar,
    config: &RpcConfig,
) -> Result<(), RpcError> {
    loop {
        tokio::select! {
            biased;
            cmd = commands.recv() => {
                if !handle_command(cmd, sink, pending, config).await? {
                    return Ok(());
                }
            }
            frame = stream.next() => {
                let frame = frame.ok_or(RpcError::Closed)?;
                handle_incoming(frame, sink, pending, events, so_far, config.write_timeout).await?;
            }
        }
    }
}

async fn handle_command(
    cmd: Option<ClientCommand>,
    sink: &mut SplitSink<WsStream, Message>,
    pending: &mut HashMap<u64, ReplySender>,
    config: &RpcConfig,
) -> Result<bool, RpcError> {
    let Some(ClientCommand::Request {
        id,
        method,
        params,
        reply,
    }) = cmd
    else {
        return Ok(false);
    };
    if reply.is_closed() {
        return Ok(true);
    }
    if pending.len() >= config.max_pending {
        pending.retain(|_, waiter| !waiter.is_closed());
        if pending.len() >= config.max_pending {
            let _ = reply.send(Err(RpcError::Protocol("too many requests are waiting")));
            return Ok(true);
        }
    }
    let text = wire::encode_request(id, &method, params);
    pending.insert(id, reply);
    write_message(sink, Message::text(text), config.write_timeout).await?;
    Ok(true)
}

async fn handle_incoming(
    frame: Result<Message, WsError>,
    sink: &mut SplitSink<WsStream, Message>,
    pending: &mut HashMap<u64, ReplySender>,
    events: &mpsc::Sender<RpcEvent>,
    so_far: &RepliesSoFar,
    write_timeout: Duration,
) -> Result<(), RpcError> {
    match frame {
        Ok(Message::Close(_)) => Err(RpcError::Closed),
        Err(err) => Err(connect::map_ws_error(err)),
        Ok(Message::Text(text)) => {
            dispatch_text_frame(text.as_str(), pending, events, so_far).await
        }
        Ok(Message::Ping(payload)) => {
            write_message(sink, Message::Pong(payload), write_timeout).await
        }
        Ok(Message::Pong(_)) => Ok(()),
        Ok(_) => Err(RpcError::Protocol("it is not in the expected form")),
    }
}

async fn dispatch_text_frame(
    text: &str,
    pending: &mut HashMap<u64, ReplySender>,
    events: &mpsc::Sender<RpcEvent>,
    so_far: &RepliesSoFar,
) -> Result<(), RpcError> {
    match wire::parse_frame(text)? {
        RpcFrame::Reply { id, result } => {
            if let Ok(answer) = &result {
                so_far.note(answer);
            }
            if let Some(reply) = pending.remove(&id) {
                let _ = reply.send(result);
            }
        }
        RpcFrame::Event(notification) => {
            let _ = events.send(RpcEvent::Notification(notification)).await;
        }
    }
    Ok(())
}

async fn write_message(
    sink: &mut SplitSink<WsStream, Message>,
    message: Message,
    limit: Duration,
) -> Result<(), RpcError> {
    connect::within(limit, async move {
        sink.send(message).await.map_err(connect::map_ws_error)
    })
    .await
}

#[cfg(test)]
mod unit_tests {
    use std::collections::HashMap;

    use futures_util::StreamExt;
    use serde_json::json;
    use tokio::sync::mpsc;
    use tokio::sync::oneshot;

    use crate::rpc::connect::RpcConfig;
    use crate::rpc::connect::open_websocket;
    use crate::rpc::mock_server::MockBehavior;
    use crate::rpc::mock_server::MockGateway;
    use crate::rpc::mock_server::SetupMode;
    use crate::rpc::wire::resolve_loopback_target;

    use super::ClientCommand;
    use super::RepliesSoFar;
    use super::dispatch_text_frame;
    use super::handle_command;

    #[tokio::test]
    async fn the_start_of_a_reply_is_known_before_the_next_frame_is_read() {
        let row = json!({ "status": "started", "admission_id": "adm-1", "streamed_text": "One" });
        let answer = json!({ "jsonrpc": "2.0", "id": 7, "result": { "pending": [row] } });
        let (events, _received) = mpsc::channel(1);
        let so_far = RepliesSoFar::default();
        // The caller has not taken the answer yet.
        let (reply, _waits) = oneshot::channel();
        let mut pending = HashMap::from([(7, reply)]);
        dispatch_text_frame(&answer.to_string(), &mut pending, &events, &so_far)
            .await
            .expect("reads the answer");
        assert!(pending.is_empty());
        assert_eq!(so_far.finish("adm-1", None), "One");
    }

    #[tokio::test]
    async fn skips_queued_command_whose_caller_already_dropped() {
        let srv = MockGateway::start(MockBehavior::Standard, None, SetupMode::Ready, false).await;
        let tgt = resolve_loopback_target(&srv.url).expect("target");
        let cfg = RpcConfig::default();
        let (ws, _) = open_websocket(&tgt, None, &cfg).await.expect("open ws");
        let (mut sink, _stream) = ws.split();
        let mut pending = HashMap::new();
        let (reply_tx, reply_rx) = oneshot::channel();
        drop(reply_rx);

        let keep_going = handle_command(
            Some(ClientCommand::Request {
                id: 77,
                method: "prompt.submit".to_owned(),
                params: json!({ "session_id": "s1", "text": "must not send" }),
                reply: reply_tx,
            }),
            &mut sink,
            &mut pending,
            &cfg,
        )
        .await
        .expect("closed waiter should be skipped cleanly");

        assert!(keep_going);
        assert!(
            pending.is_empty(),
            "closed waiter must not be inserted into pending"
        );
    }
}
