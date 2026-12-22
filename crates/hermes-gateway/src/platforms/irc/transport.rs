//! TCP and platform-verified TLS line I/O loop for the pure-Rust IRC adapter.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use hermes_core::errors::GatewayError;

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
pub(super) fn connect_tcp(server: &str, port: u16) -> Result<TcpStream, GatewayError> {
    let addrs = (server, port)
        .to_socket_addrs()
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC DNS failed: {e}")))?;
    let attempt = address_timeout(addrs.len());
    let mut last_err = GatewayError::ConnectionFailed("IRC address resolution empty".into());
    for addr in addrs {
        let result = TcpStream::connect_timeout(&addr, attempt).and_then(|stream| {
            stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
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

/// Complete any TLS handshake under `CONNECT_TIMEOUT`, then lower `read_timeout` for polling.
pub(super) fn handshake_and_set_poll(
    mut tcp: TcpStream,
    use_tls: bool,
    server: &str,
) -> Result<(TcpStream, Option<rustls::ClientConnection>), GatewayError> {
    let mut tls_conn = use_tls.then(|| build_tls_connection(server)).transpose()?;
    if let Some(conn) = &mut tls_conn {
        while conn.is_handshaking() {
            conn.complete_io(&mut tcp).map_err(|e| {
                GatewayError::ConnectionFailed(format!("IRC TLS handshake failed: {e}"))
            })?;
        }
    }
    tcp.set_read_timeout(Some(IO_POLL_TIMEOUT))
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC timeout config failed: {e}")))?;
    Ok((tcp, tls_conn))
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

fn forward_irc_message(
    stream: &mut impl Write,
    inbound: &mpsc::Sender<IrcMessage>,
    msg: IrcMessage,
) -> bool {
    if msg.command == "PING" {
        let token = msg.params.first().map(String::as_str).unwrap_or_default();
        let pong = format!("PONG :{}", strip_irc_control_chars(token));
        return write_irc_line(stream, &pong).is_ok();
    }
    if let Err(err) = inbound.try_send(msg) {
        if matches!(err, mpsc::error::TrySendError::Full(_)) {
            tracing::warn!("IRC inbound line queue full; disconnecting");
        }
        return false;
    }
    true
}

/// Poll for server commands between writes. Answer PING here so a busy queue cannot drop PONG.
pub(super) fn drive_irc_io<S: Read + Write>(
    mut stream: S,
    mut outbound_rx: mpsc::Receiver<String>,
    inbound_line_tx: mpsc::Sender<IrcMessage>,
    stop_flag: Arc<AtomicBool>,
) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let stopping = stop_flag.load(Ordering::Acquire);
        if stopping {
            outbound_rx.close();
        }
        while let Ok(line) = outbound_rx.try_recv() {
            if write_irc_line(&mut stream, &line).is_err() {
                return;
            }
            if !stopping {
                break;
            }
        }
        if stopping {
            let _ = write_irc_line(&mut stream, "QUIT :Hermes Agent disconnecting");
            return;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => {
                if buf.len().saturating_add(n) > MAX_LINE_BUFFER_BYTES {
                    return;
                }
                buf.extend_from_slice(&chunk[..n]);
                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let msg = parse_irc_message(&String::from_utf8_lossy(&buf[..pos]));
                    buf.drain(..=pos);
                    if !forward_irc_message(&mut stream, &inbound_line_tx, msg) {
                        return;
                    }
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(_) => return,
        }
    }
}
