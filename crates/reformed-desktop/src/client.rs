//! The app's client of its private local gateway: JSON-RPC over a loopback WebSocket.
//!
//! One I/O thread runs the connection so the UI thread never waits: it sends [`Client`]
//! calls and polls [`Events`] and [`Reply`] each frame. The caller that starts the engine
//! (the supervisor) gives each new address and token to [`Client::connect`] and owns the
//! backoff between attempts.

mod connect;
mod token;
mod wire;

use std::collections::HashMap;
use std::marker::PhantomData;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;

pub use token::Token;

use connect::Socket;
use wire::Frame;

/// The canonical subprotocol the gateway must select.
pub const PROTOCOL: &str = "hermes-gateway-v1";

/// What can go wrong. Each message is a plain sentence and none contains the token.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("The engine is not on this computer's loopback address, so the app will not send it its token.")]
    NotLoopback,
    #[error("The engine's token has characters the app cannot send.")]
    BadToken,
    #[error("Couldn't reach the engine ({0}).")]
    Connect(String),
    #[error("The engine refused the connection (HTTP {0}).")]
    Refused(u16),
    #[error(
        "The engine is version {gateway} but this app is version {app}. Install matching versions."
    )]
    VersionMismatch { gateway: String, app: String },
    #[error("The engine did not speak the protocol the app expects: {0}.")]
    Protocol(&'static str),
    #[error("The engine sent more data in one message than the app accepts.")]
    FrameTooLarge,
    #[error("The connection to the engine closed.")]
    Closed,
    #[error("Too many requests are waiting for the engine.")]
    Busy,
    #[error("The engine took too long to answer.")]
    Timeout,
    /// The gateway's own JSON-RPC error reply.
    #[error("{message}")]
    Rpc { code: i64, message: String },
}

/// Limits. The defaults suit the app; tests use small ones.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Events waiting for the UI. When full, the I/O thread stops reading the socket until
    /// the UI polls: nothing is dropped and order is kept.
    pub event_queue: usize,
    /// Requests waiting for a reply; the next gets [`Error::Busy`].
    pub max_pending: usize,
    /// Largest message accepted from the gateway, in bytes.
    pub frame_bytes: usize,
    /// How long each step of connecting may take.
    pub handshake: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            event_queue: 1024,
            max_pending: 64,
            frame_bytes: 16 << 20,
            handshake: Duration::from_secs(10),
        }
    }
}

/// A gateway event, as the gateway sent it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Notification {
    #[serde(rename = "type")]
    pub kind: String,
    pub session_id: Option<String>,
    pub seq: Option<u64>,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The version check passed and the gateway announced itself on the canonical wire.
    Connected {
        version: String,
    },
    Gateway(Notification),
    /// The connection ended, or could not be made: one after each `Connected`, and one for
    /// each failed attempt.
    Disconnected(Error),
}

type Settle = oneshot::Sender<Result<Value, Error>>;

enum Command {
    Connect(SocketAddr, Token),
    Request {
        id: u64,
        method: String,
        params: Value,
        reply: Settle,
    },
    Close,
}

/// The sending side. Clones share one connection; the I/O thread ends, closing the socket,
/// when the last one is dropped.
#[derive(Clone)]
pub struct Client {
    commands: mpsc::UnboundedSender<Command>,
    next_id: Arc<AtomicU64>,
}

/// The receiving side, kept by the UI.
pub struct Events(mpsc::Receiver<Event>);

impl Events {
    /// The next event, if one is waiting. Never blocks.
    pub fn poll(&mut self) -> Option<Event> {
        self.0.try_recv().ok()
    }
}

/// A request's answer, typed as `T`.
pub struct Reply<T> {
    receiver: oneshot::Receiver<Result<Value, Error>>,
    kind: PhantomData<fn() -> T>,
}

impl<T: DeserializeOwned> Reply<T> {
    /// The answer once it has come, `None` until then. Take it once: a second call after
    /// the answer reports the connection closed.
    pub fn poll(&mut self) -> Option<Result<T, Error>> {
        match self.receiver.try_recv() {
            Ok(result) => Some(result.and_then(typed)),
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(oneshot::error::TryRecvError::Closed) => Some(Err(Error::Closed)),
        }
    }

    /// Waits for the answer. Never on the UI thread, and not inside an async runtime.
    pub fn wait(self) -> Result<T, Error> {
        let result = self.receiver.blocking_recv().unwrap_or(Err(Error::Closed));
        result.and_then(typed)
    }
}

fn typed<T: DeserializeOwned>(value: Value) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|_| Error::Protocol("a reply of an unexpected shape"))
}

impl Client {
    /// Starts the I/O thread. `wake` runs on it after each event queued and each reply
    /// settled; give it the UI's repaint request.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> (Client, Events) {
        Client::with_options(Options::default(), wake)
    }

    pub fn with_options(
        options: Options,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> (Client, Events) {
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::channel(options.event_queue.max(1));
        let out = Out {
            events: event_tx,
            wake: Arc::new(wake),
        };
        std::thread::Builder::new()
            .name("gateway-client".into())
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("the gateway client's runtime starts")
                    .block_on(run(command_rx, out, options));
            })
            .expect("the gateway client's thread starts");
        let client = Client {
            commands,
            next_id: Arc::new(AtomicU64::new(1)),
        };
        (client, Events(event_rx))
    }

    /// Starts a connection, closing any open one first (its waiting replies fail with
    /// [`Error::Closed`]). Never blocks: the outcome is [`Event::Connected`] or
    /// [`Event::Disconnected`]. Requests made meanwhile wait for it.
    pub fn connect(&self, addr: SocketAddr, token: Token) {
        let _ = self.commands.send(Command::Connect(addr, token));
    }

    /// Sends a JSON-RPC request; `Value` as `T` leaves the result untyped. With no connection
    /// open or being made it fails at once with [`Error::Closed`].
    pub fn request<T: DeserializeOwned>(&self, method: &str, params: Value) -> Reply<T> {
        let (reply, receiver) = oneshot::channel();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let method = method.to_owned();
        // A failed send means the I/O thread is gone, and dropping `reply` says so.
        let _ = self.commands.send(Command::Request {
            id,
            method,
            params,
            reply,
        });
        Reply {
            receiver,
            kind: PhantomData,
        }
    }

    /// Closes the connection with a WebSocket close frame; [`Event::Disconnected`] follows.
    pub fn close(&self) {
        let _ = self.commands.send(Command::Close);
    }
}

struct Out {
    events: mpsc::Sender<Event>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Out {
    /// Queues `event`, waiting whilst the queue is full.
    async fn event(&self, event: Event) {
        // A dropped `Events` means nobody is listening.
        let _ = self.events.send(event).await;
        (self.wake)();
    }

    fn settle(&self, reply: Settle, result: Result<Value, Error>) {
        let _ = reply.send(result);
        (self.wake)();
    }
}

/// The I/O thread: one connection at a time, until every [`Client`] is dropped.
async fn run(mut commands: mpsc::UnboundedReceiver<Command>, out: Out, options: Options) {
    let mut next = None;
    loop {
        let (addr, token) = match next.take() {
            Some(target) => target,
            None => match commands.recv().await {
                Some(Command::Connect(addr, token)) => (addr, token),
                Some(Command::Request { reply, .. }) => {
                    out.settle(reply, Err(Error::Closed));
                    continue;
                }
                Some(Command::Close) => continue,
                None => return,
            },
        };
        match connect::open(addr, token, &options).await {
            Err(err) => out.event(Event::Disconnected(err)).await,
            Ok((socket, version)) => {
                out.event(Event::Connected { version }).await;
                let (end, again) = session(socket, &mut commands, &out, &options).await;
                out.event(Event::Disconnected(end)).await;
                next = again;
            }
        }
    }
}

/// Serves one open connection. Returns why it ended and the connection to make next, if a
/// new `connect` ended it.
async fn session(
    socket: Socket,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    out: &Out,
    options: &Options,
) -> (Error, Option<(SocketAddr, Token)>) {
    let (mut sink, mut stream) = socket.split();
    let mut pending: HashMap<u64, Settle> = HashMap::new();
    let served = serve(&mut sink, &mut stream, &mut pending, commands, out, options).await;
    let (end, again) = match served {
        Ok(again) => (Error::Closed, again),
        Err(err) => (err, None),
    };
    for (_, reply) in pending {
        out.settle(reply, Err(end.clone()));
    }
    let normal = CloseFrame {
        code: CloseCode::Normal,
        reason: "".into(),
    };
    let _ = sink.send(Message::Close(Some(normal))).await;
    (end, again)
}

/// Runs until the connection ends: `Ok` for a close or a new `connect` the caller asked for
/// (with its target), `Err` for the connection's own end.
async fn serve(
    sink: &mut SplitSink<Socket, Message>,
    stream: &mut SplitStream<Socket>,
    pending: &mut HashMap<u64, Settle>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    out: &Out,
    options: &Options,
) -> Result<Option<(SocketAddr, Token)>, Error> {
    loop {
        // Commands first, so a request is sent before more events are read.
        tokio::select! {
            biased;
            command = commands.recv() => match command {
                Some(Command::Request { id, method, params, reply }) => {
                    if pending.len() >= options.max_pending {
                        out.settle(reply, Err(Error::Busy));
                        continue;
                    }
                    let mut request = json!({"jsonrpc": "2.0", "id": id, "method": method});
                    if !params.is_null() {
                        request["params"] = params;
                    }
                    // Kept first, so that a failed write settles it with the cause.
                    pending.insert(id, reply);
                    sink.send(Message::text(request.to_string())).await.map_err(connect::error)?;
                }
                Some(Command::Connect(addr, token)) => return Ok(Some((addr, token))),
                Some(Command::Close) | None => return Ok(None),
            },
            frame = stream.next() => incoming(frame, pending, out).await?,
        }
    }
}

/// Handles one frame from the gateway; an error ends the connection.
async fn incoming(
    frame: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    pending: &mut HashMap<u64, Settle>,
    out: &Out,
) -> Result<(), Error> {
    let text = match frame {
        None | Some(Ok(Message::Close(_))) => return Err(Error::Closed),
        Some(Err(err)) => return Err(connect::error(err)),
        Some(Ok(Message::Text(text))) => text,
        Some(Ok(Message::Ping(_) | Message::Pong(_))) => return Ok(()),
        Some(Ok(_)) => return Err(wire::malformed()),
    };
    match wire::parse(text.as_str())? {
        // An answer to an abandoned or unknown request is dropped.
        Frame::Reply { id, result } => {
            if let Some(reply) = pending.remove(&id) {
                out.settle(reply, result);
            }
        }
        Frame::Event(event) => out.event(Event::Gateway(event)).await,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reply whose I/O thread is gone (its sender dropped) reports a closed connection.
    #[test]
    fn a_reply_with_no_thread_behind_it_is_closed() {
        let gone = || {
            let (sender, receiver) = oneshot::channel();
            drop(sender);
            Reply::<Value> {
                receiver,
                kind: PhantomData,
            }
        };
        assert_eq!(gone().poll(), Some(Err(Error::Closed)));
        assert_eq!(gone().wait(), Err(Error::Closed));
    }
}
