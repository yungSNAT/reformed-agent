//! Async loopback `hermes-gateway-v1` JSON-RPC client with bounded multiplexing and clean close.

use std::collections::HashMap;
use std::sync::Arc;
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

use crate::rpc::connect;
use crate::rpc::connect::RpcConfig;
use crate::rpc::connect::WsStream;
use crate::rpc::error::RpcError;
use crate::rpc::token::GatewayToken;
use crate::rpc::wire;
use crate::rpc::wire::GatewayNotification;
use crate::rpc::wire::LoopbackTarget;
use crate::rpc::wire::RpcFrame;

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

/// Cloneable handle to an active loopback `hermes-gateway-v1` WebSocket session.
#[derive(Clone)]
pub struct RpcClient {
    commands: mpsc::UnboundedSender<ClientCommand>,
    next_id: Arc<AtomicU64>,
    request_timeout: Duration,
}

impl RpcClient {
    /// Connects to a validated loopback gateway, negotiates `hermes-gateway-v1`, and spawns
    /// the multiplexed I/O loop. Returns the client handle, event stream, and `replay_epoch`.
    pub async fn connect(
        target: &LoopbackTarget,
        token: Option<&GatewayToken>,
        config: RpcConfig,
    ) -> Result<(Self, mpsc::Receiver<RpcEvent>, String), RpcError> {
        let (socket, replay_epoch) = connect::open_websocket(target, token, &config).await?;
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (evt_tx, evt_rx) = mpsc::channel(config.event_capacity.max(1));

        tokio::spawn(io_loop(socket, cmd_rx, evt_tx, config));

        let client = Self {
            commands: cmd_tx,
            next_id: Arc::new(AtomicU64::new(1)),
            request_timeout: config.request_timeout,
        };
        Ok((client, evt_rx, replay_epoch))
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

        serde_json::from_value(raw).map_err(|_| RpcError::Protocol("unexpected reply shape"))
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
        &config,
    )
    .await;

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
                handle_incoming(frame, sink, pending, events, config.write_timeout).await?;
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
    if pending.len() >= config.max_pending {
        pending.retain(|_, waiter| !waiter.is_closed());
        if pending.len() >= config.max_pending {
            let _ = reply.send(Err(RpcError::Protocol("too many pending requests")));
            return Ok(true);
        }
    }
    let text = wire::encode_request(id, &method, params);
    pending.insert(id, reply);
    write_message(sink, Message::text(text), config.write_timeout).await?;
    Ok(true)
}

async fn handle_incoming(
    frame: Option<Result<Message, WsError>>,
    sink: &mut SplitSink<WsStream, Message>,
    pending: &mut HashMap<u64, ReplySender>,
    events: &mpsc::Sender<RpcEvent>,
    write_timeout: Duration,
) -> Result<(), RpcError> {
    match frame {
        None | Some(Ok(Message::Close(_))) => Err(RpcError::Closed),
        Some(Err(err)) => Err(connect::map_ws_error(err)),
        Some(Ok(Message::Text(text))) => dispatch_text_frame(text.as_str(), pending, events).await,
        Some(Ok(Message::Ping(payload))) => {
            write_message(sink, Message::Pong(payload), write_timeout).await
        }
        Some(Ok(Message::Pong(_))) => Ok(()),
        Some(Ok(_)) => Err(RpcError::Protocol("unexpected non-text frame")),
    }
}

async fn dispatch_text_frame(
    text: &str,
    pending: &mut HashMap<u64, ReplySender>,
    events: &mpsc::Sender<RpcEvent>,
) -> Result<(), RpcError> {
    match wire::parse_frame(text)? {
        RpcFrame::Reply { id, result } => {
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
