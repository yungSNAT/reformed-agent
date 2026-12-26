// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! TCP and platform-verified TLS line I/O loop for the pure-Rust IRC adapter.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot};

use hermes_core::errors::GatewayError;

use super::pacing::{Keepalive, LinkTiming, Liveness, Pacer};
use super::protocol::{parse_irc_message, strip_irc_control_chars, IrcMessage, MAX_IRC_LINE_BYTES};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const IO_POLL_TIMEOUT: Duration = Duration::from_millis(25);
const MAX_LINE_BUFFER_BYTES: usize = 64 * 1024;

/// Bound the complete setup, including DNS, address retries and the TLS handshake.
pub(super) async fn wait_for_connection<T>(
    task: tokio::task::JoinHandle<Result<T, GatewayError>>,
) -> Result<T, GatewayError> {
    tokio::time::timeout(CONNECT_TIMEOUT, task)
        .await
        .map_err(|_| GatewayError::ConnectionFailed("IRC setup timed out".into()))?
        .map_err(|err| GatewayError::ConnectionFailed(format!("IRC setup failed: {err}")))?
}

/// Build a platform-verified `rustls::ClientConnection` for `server`.
pub(super) fn build_tls_connection(server: &str) -> Result<rustls::ClientConnection, GatewayError> {
    let tls_cfg = hermes_tools::tls::platform_tls_client_config()
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC TLS config failed: {e}")))?;
    let server_name = rustls::pki_types::ServerName::try_from(server.to_owned())
        .map_err(|e| GatewayError::ConnectionFailed(format!("Invalid IRC TLS server name: {e}")))?;
    rustls::ClientConnection::new(Arc::new(tls_cfg), server_name)
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC TLS init failed: {e}")))
}

// Reserve one share of the setup deadline for TLS after trying the resolved addresses.
pub(super) fn address_timeout(count: usize) -> Duration {
    let attempts = u32::try_from(count).unwrap_or(u32::MAX);
    CONNECT_TIMEOUT / attempts.saturating_add(1)
}

/// Connect a TCP socket trying all resolved addresses with bounded connect and write timeouts.
/// `handshake_and_set_poll` sets the read timeout.
pub(super) fn connect_tcp(server: &str, port: u16) -> Result<TcpStream, GatewayError> {
    let addrs = (server, port)
        .to_socket_addrs()
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC DNS failed: {e}")))?;
    let attempt = address_timeout(addrs.len());
    let mut last_err = GatewayError::ConnectionFailed("IRC address resolution empty".into());
    for addr in addrs {
        let result = TcpStream::connect_timeout(&addr, attempt).and_then(|stream| {
            stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
            Ok(stream)
        });
        match result {
            Ok(stream) => return Ok(stream),
            Err(err) => {
                last_err = GatewayError::ConnectionFailed(format!("IRC TCP setup failed: {err}"))
            }
        }
    }
    Err(last_err)
}

/// A socket whose reads all end by `deadline`, however slowly the server sends.
struct DeadlineSocket<'a> {
    tcp: &'a mut TcpStream,
    deadline: Instant,
}

impl Read for DeadlineSocket<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        self.tcp.set_read_timeout(Some(left))?;
        self.tcp.read(buf)
    }
}

impl Write for DeadlineSocket<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.tcp.write(buf)
    }

    /// `TcpStream` does not buffer.
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Complete the TLS handshake, or fail once `limit` has passed.
pub(super) fn complete_handshake(
    conn: &mut rustls::ClientConnection,
    tcp: &mut TcpStream,
    limit: Duration,
) -> std::io::Result<()> {
    let deadline = Instant::now() + limit;
    conn.complete_io(&mut DeadlineSocket { tcp, deadline })?;
    // Unix reports a read timeout as `WouldBlock`, which rustls hides after a partial read.
    if conn.is_handshaking() {
        return Err(ErrorKind::TimedOut.into());
    }
    Ok(())
}

/// Complete any TLS handshake under `CONNECT_TIMEOUT`, then lower `read_timeout` for polling.
pub(super) fn handshake_and_set_poll(
    mut tcp: TcpStream,
    use_tls: bool,
    server: &str,
) -> Result<(TcpStream, Option<rustls::ClientConnection>), GatewayError> {
    let mut tls_conn = use_tls.then(|| build_tls_connection(server)).transpose()?;
    if let Some(conn) = &mut tls_conn {
        complete_handshake(conn, &mut tcp, CONNECT_TIMEOUT).map_err(|e| {
            GatewayError::ConnectionFailed(format!("IRC TLS handshake failed: {e}"))
        })?;
    }
    tcp.set_read_timeout(Some(IO_POLL_TIMEOUT))
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC timeout config failed: {e}")))?;
    Ok((tcp, tls_conn))
}

/// Read decrypted data after at most one socket read. `StreamOwned::read` keeps reading until
/// a record is complete, so a server that dribbles one could hold up the pump.
pub(super) fn poll_tls(
    tls: &mut rustls::StreamOwned<rustls::ClientConnection, TcpStream>,
    buf: &mut [u8],
) -> std::io::Result<usize> {
    tls.conn.complete_io(&mut tls.sock)?;
    tls.conn.reader().read(buf)
}

pub(super) fn write_irc_line(stream: &mut impl Write, line: &str) -> std::io::Result<()> {
    if line.len() > MAX_IRC_LINE_BYTES {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "IRC outbound line exceeds the wire limit",
        ));
    }
    if line.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "IRC outbound line contains CR, LF or NUL",
        ));
    }
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\r\n")?;
    stream.flush()
}

/// One queued line. `written` resolves once the line is on the wire; dropping the line
/// unsent resolves it as an error.
pub(super) struct OutboundLine {
    pub(super) text: String,
    pub(super) written: Option<oneshot::Sender<()>>,
}

impl From<String> for OutboundLine {
    fn from(text: String) -> Self {
        Self {
            text,
            written: None,
        }
    }
}

/// Whether the connection can carry on after a step.
#[derive(PartialEq, Eq)]
enum Link {
    Open,
    Closed,
}

impl From<std::io::Result<()>> for Link {
    fn from(result: std::io::Result<()>) -> Self {
        if result.is_ok() {
            Self::Open
        } else {
            Self::Closed
        }
    }
}

type ReadFn<S> = fn(&mut S, &mut [u8]) -> std::io::Result<usize>;

/// Owns the socket and moves lines between it and the adapter until either side ends.
pub(super) struct IrcPump<S> {
    stream: S,
    read: ReadFn<S>,
    outbound: mpsc::Receiver<OutboundLine>,
    inbound: mpsc::Sender<IrcMessage>,
    stop: Arc<AtomicBool>,
    pacer: Pacer,
    liveness: Liveness,
    buffer: Vec<u8>,
}

impl<S: Read + Write> IrcPump<S> {
    pub(super) fn new(
        stream: S,
        outbound: mpsc::Receiver<OutboundLine>,
        inbound: mpsc::Sender<IrcMessage>,
        stop: Arc<AtomicBool>,
        timing: LinkTiming,
    ) -> Self {
        let now = Instant::now();
        Self {
            stream,
            read: S::read,
            outbound,
            inbound,
            stop,
            pacer: Pacer::new(timing.line_interval, now),
            liveness: Liveness::new(timing, now),
            buffer: Vec::new(),
        }
    }

    /// Replace `S::read`, for a stream whose own read can outlast one poll.
    pub(super) fn reading_with(self, read: ReadFn<S>) -> Self {
        Self { read, ..self }
    }

    /// Poll for server commands between writes, so a busy queue cannot hold up a PONG.
    pub(super) fn run(mut self) {
        while !self.is_stopping() {
            if self.write_next() == Link::Closed
                || self.keep_alive() == Link::Closed
                || self.read_available() == Link::Closed
            {
                return;
            }
        }
        self.drain_and_quit();
    }

    fn is_stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn write_next(&mut self) -> Link {
        if !self.pacer.is_ready(Instant::now()) {
            return Link::Open;
        }
        match self.outbound.try_recv() {
            Ok(line) => self.write_paced(line),
            Err(_) => Link::Open,
        }
    }

    fn write_paced(&mut self, line: OutboundLine) -> Link {
        if write_irc_line(&mut self.stream, &line.text).is_err() {
            return Link::Closed;
        }
        self.pacer.record_line(Instant::now());
        if let Some(written) = line.written {
            let _ = written.send(());
        }
        Link::Open
    }

    /// Send what flood control still allows. Anything left is dropped with the queue,
    /// which reports a failed send to its caller.
    fn drain_and_quit(mut self) {
        self.outbound.close();
        while self.pacer.is_ready(Instant::now()) {
            let Ok(line) = self.outbound.try_recv() else {
                break;
            };
            if self.write_paced(line) == Link::Closed {
                return;
            }
        }
        let _ = write_irc_line(&mut self.stream, "QUIT :Hermes Agent disconnecting");
    }

    fn keep_alive(&mut self) -> Link {
        match self.liveness.poll(Instant::now()) {
            Keepalive::Healthy => Link::Open,
            Keepalive::PingDue => write_irc_line(&mut self.stream, "PING :keepalive").into(),
            Keepalive::Dead => {
                tracing::warn!("IRC server stopped responding; disconnecting");
                Link::Closed
            }
        }
    }

    fn read_available(&mut self) -> Link {
        let mut chunk = [0u8; 4096];
        match (self.read)(&mut self.stream, &mut chunk) {
            Ok(0) => Link::Closed,
            Ok(n) if self.buffer.len().saturating_add(n) > MAX_LINE_BUFFER_BYTES => Link::Closed,
            Ok(n) => {
                self.liveness.record_traffic(Instant::now());
                self.buffer.extend_from_slice(&chunk[..n]);
                self.forward_buffered_lines()
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                Link::Open
            }
            Err(_) => Link::Closed,
        }
    }

    fn forward_buffered_lines(&mut self) -> Link {
        while let Some(pos) = self.buffer.iter().position(|&b| b == b'\n') {
            let msg = parse_irc_message(&String::from_utf8_lossy(&self.buffer[..pos]));
            self.buffer.drain(..=pos);
            if self.forward(msg) == Link::Closed {
                return Link::Closed;
            }
        }
        Link::Open
    }

    fn forward(&mut self, msg: IrcMessage) -> Link {
        if msg.command == "PING" {
            let token = msg.params.first().map(String::as_str).unwrap_or_default();
            let pong = format!("PONG :{}", strip_irc_control_chars(token));
            return write_irc_line(&mut self.stream, &pong).into();
        }
        let Err(err) = self.inbound.try_send(msg) else {
            return Link::Open;
        };
        if self.is_stopping() {
            // The reader ends before the socket does. Queued replies and QUIT still go out.
            return Link::Open;
        }
        if matches!(err, mpsc::error::TrySendError::Full(_)) {
            tracing::warn!("IRC inbound line queue full; disconnecting");
        }
        Link::Closed
    }
}
