//! TCP and platform-verified TLS line I/O loop for the pure-Rust IRC adapter.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use hermes_core::errors::GatewayError;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IO_POLL_TIMEOUT: Duration = Duration::from_millis(25);
const MAX_LINE_BUFFER_BYTES: usize = 64 * 1024;

/// Build a platform-verified `rustls::ClientConnection` for `server`.
pub fn build_tls_connection(server: &str) -> Result<rustls::ClientConnection, GatewayError> {
    let tls_cfg = hermes_tools::tls::platform_tls_client_config()
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC TLS config failed: {e}")))?;
    let server_name = rustls::pki_types::ServerName::try_from(server.to_owned())
        .map_err(|e| GatewayError::ConnectionFailed(format!("Invalid IRC TLS server name: {e}")))?;
    rustls::ClientConnection::new(Arc::new(tls_cfg), server_name)
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC TLS init failed: {e}")))
}

/// Connect a TCP socket to `server:port` with a bounded connect timeout and poll timeout.
pub fn connect_tcp(server: &str, port: u16) -> Result<TcpStream, GatewayError> {
    let mut addrs = (server, port)
        .to_socket_addrs()
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC DNS failed: {e}")))?;
    let addr = addrs
        .next()
        .ok_or_else(|| GatewayError::ConnectionFailed("IRC address resolution empty".into()))?;
    let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC TCP connect failed: {e}")))?;
    stream
        .set_read_timeout(Some(IO_POLL_TIMEOUT))
        .map_err(|e| GatewayError::ConnectionFailed(format!("IRC timeout config failed: {e}")))?;
    Ok(stream)
}

fn write_irc_line(stream: &mut impl Write, line: &str) -> std::io::Result<()> {
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\r\n")?;
    stream.flush()
}

/// Pump outbound IRC lines to `stream` and emit complete inbound lines until EOF or stop.
pub fn drive_irc_io<S: Read + Write>(
    mut stream: S,
    mut outbound_rx: mpsc::Receiver<String>,
    inbound_line_tx: mpsc::UnboundedSender<String>,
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
        if stop_flag.load(Ordering::Relaxed) {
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
                    if inbound_line_tx.send(raw).is_err() {
                        return;
                    }
                }
            }
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
    }
}
