//! TCP and platform-verified TLS line I/O loop for the pure-Rust IRC adapter.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use hermes_core::errors::GatewayError;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const IO_POLL_TIMEOUT: Duration = Duration::from_millis(25);
const MAX_LINE_BUFFER_BYTES: usize = 64 * 1024;

/// Build a platform-verified `rustls::ClientConnection` for `server`.
pub(super) fn build_tls_connection(server: &str) -> Result<rustls::ClientConnection, GatewayError> {
    let tls_cfg = hermes_tools::tls::platform_tls_client_config()
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC TLS config failed: {e}")))?;
    let server_name = rustls::pki_types::ServerName::try_from(server.to_owned())
        .map_err(|e| GatewayError::ConnectionFailed(format!("Invalid IRC TLS server name: {e}")))?;
    rustls::ClientConnection::new(Arc::new(tls_cfg), server_name)
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC TLS init failed: {e}")))
}

/// Connect a TCP socket trying all resolved addresses with bounded connect and write timeouts.
pub(super) fn connect_tcp(server: &str, port: u16) -> Result<TcpStream, GatewayError> {
    let addrs = (server, port)
        .to_socket_addrs()
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC DNS failed: {e}")))?;
    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => {
                stream
                    .set_read_timeout(Some(CONNECT_TIMEOUT))
                    .map_err(|e| {
                        GatewayError::ConnectionFailed(format!(
                            "IRC read timeout config failed: {e}"
                        ))
                    })?;
                stream.set_write_timeout(Some(WRITE_TIMEOUT)).map_err(|e| {
                    GatewayError::ConnectionFailed(format!("IRC write timeout config failed: {e}"))
                })?;
                return Ok(stream);
            }
            Err(err) => last_err = Some(err),
        }
    }
    match last_err {
        Some(err) => Err(GatewayError::ConnectionFailed(format!(
            "IRC TCP connect failed: {err}"
        ))),
        None => Err(GatewayError::ConnectionFailed(
            "IRC address resolution empty".into(),
        )),
    }
}

/// Complete any TLS handshake under `CONNECT_TIMEOUT`, then lower `read_timeout` for polling.
pub(super) fn handshake_and_set_poll(
    mut tcp: TcpStream,
    use_tls: bool,
    server: &str,
) -> Result<(TcpStream, Option<rustls::ClientConnection>), GatewayError> {
    let tls_conn = if use_tls {
        let mut conn = build_tls_connection(server)?;
        while conn.is_handshaking() {
            conn.complete_io(&mut tcp).map_err(|e| {
                GatewayError::ConnectionFailed(format!("IRC TLS handshake failed: {e}"))
            })?;
        }
        Some(conn)
    } else {
        None
    };
    tcp.set_read_timeout(Some(IO_POLL_TIMEOUT))
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC timeout config failed: {e}")))?;
    Ok((tcp, tls_conn))
}

pub(super) fn write_irc_line(stream: &mut impl Write, line: &str) -> std::io::Result<()> {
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

/// Pump outbound IRC lines to `stream` and emit complete inbound lines until EOF or stop.
pub(super) fn drive_irc_io<S: Read + Write>(
    mut stream: S,
    mut outbound_rx: mpsc::Receiver<String>,
    inbound_line_tx: mpsc::Sender<String>,
    stop_flag: Arc<AtomicBool>,
) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        while let Ok(line) = outbound_rx.try_recv() {
            if write_irc_line(&mut stream, &line).is_err() {
                return;
            }
        }
        if stop_flag.load(Ordering::Acquire) {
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
                    let raw = String::from_utf8_lossy(&buf[..pos]).into_owned();
                    buf.drain(..=pos);
                    if let Err(err) = inbound_line_tx.try_send(raw) {
                        if matches!(err, mpsc::error::TrySendError::Full(_)) {
                            tracing::warn!("IRC inbound line queue full; disconnecting");
                        }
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
