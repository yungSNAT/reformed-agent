//! SMTP sender. The login goes over verified TLS, except to a mail bridge on this computer.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use hermes_core::errors::GatewayError;
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use tracing::debug;

use super::{map_tls_init_err, require_email_fields};

const TIMEOUT: Duration = Duration::from_secs(30);
/// The longest reply to read, so that a server cannot fill the memory.
const MAX_REPLY_BYTES: u64 = 65_536;
const EHLO: &str = "EHLO hermes-agent";

pub(super) struct SmtpSendRaw<'a> {
    pub(super) host: &'a str,
    pub(super) port: u16,
    pub(super) username: &'a str,
    pub(super) password: &'a str,
    pub(super) from: &'a str,
    pub(super) to: &'a str,
    pub(super) subject: &'a str,
    pub(super) body: &'a str,
    pub(super) content_type_override: Option<&'a str>,
}

/// How a connection is protected before the login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Security {
    /// TLS from the first byte.
    Implicit,
    /// Plain text until STARTTLS, which the server must offer.
    StartTls,
    /// No TLS: the peer is a mail bridge on this computer.
    Local,
}

impl Security {
    /// Decide from the address that the socket reached, not from the configured host name.
    fn for_peer(port: u16, peer: std::io::Result<SocketAddr>) -> Self {
        if port == 465 {
            Self::Implicit
        } else if peer.is_ok_and(|peer| peer.ip().to_canonical().is_loopback()) {
            Self::Local
        } else {
            Self::StartTls
        }
    }
}

pub(super) fn smtp_send_raw(req: SmtpSendRaw<'_>) -> Result<(), GatewayError> {
    require_email_fields(&[
        ("smtp_host", req.host),
        ("username", req.username),
        ("password", req.password),
    ])?;
    // These would end the address, the SMTP command or the header, and start another one.
    let ends_address = |c: char| c.is_control() || matches!(c, '<' | '>');
    if [req.from, req.to]
        .iter()
        .any(|address| address.contains(ends_address))
    {
        return Err(GatewayError::SendFailed(
            "Email address contains a line break, < or >".into(),
        ));
    }

    let addr = format!("{}:{}", req.host, req.port);
    let tcp = connect(&addr)
        .map_err(|e| GatewayError::SendFailed(format!("SMTP connect {addr}: {e}")))?;
    let peer = tcp.peer_addr();
    let tls_config = hermes_tools::tls::platform_tls_client_config;
    deliver(tcp, peer, tls_config, &req)
}

fn connect(addr: &str) -> std::io::Result<TcpStream> {
    let mut last_error = ErrorKind::AddrNotAvailable.into();
    for candidate in addr.to_socket_addrs()? {
        match TcpStream::connect_timeout(&candidate, TIMEOUT) {
            Ok(tcp) => {
                tcp.set_read_timeout(Some(TIMEOUT))?;
                tcp.set_write_timeout(Some(TIMEOUT))?;
                return Ok(tcp);
            }
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

/// Protect the connection as the port and `peer` require, then log in and send the message.
fn deliver(
    tcp: TcpStream,
    peer: std::io::Result<SocketAddr>,
    tls_config: impl FnOnce() -> Result<ClientConfig, rustls::Error>,
    req: &SmtpSendRaw<'_>,
) -> Result<(), GatewayError> {
    let security = Security::for_peer(req.port, peer);
    if security == Security::Implicit {
        let mut stream = start_tls(tcp, req.host, tls_config)?;
        read_greeting(&mut stream)?;
        return submit(&mut stream, req);
    }

    let mut stream = BufReader::new(tcp);
    let extensions = read_greeting(&mut stream)?;
    if security == Security::Local {
        return submit(&mut stream, req);
    }
    if !offers_starttls(&extensions) {
        return Err(GatewayError::SendFailed(format!(
            "SMTP server {}:{} does not offer STARTTLS, so the login was not sent. \
             Set smtp_port to 465, or use a server that offers STARTTLS",
            req.host, req.port
        )));
    }
    require_code("STARTTLS", &send_cmd(&mut stream, "STARTTLS")?, "220")?;
    // Anyone on the network could have added these bytes, so they must not count as TLS replies.
    if !stream.buffer().is_empty() {
        return Err(GatewayError::SendFailed(
            "SMTP server sent unexpected data before TLS started".into(),
        ));
    }
    let mut stream = start_tls(stream.into_inner(), req.host, tls_config)?;
    require_code("EHLO", &send_cmd(&mut stream, EHLO)?, "250")?;
    submit(&mut stream, req)
}

/// Complete a TLS handshake that checks the server's certificate and host name.
fn start_tls(
    mut tcp: TcpStream,
    host: &str,
    config: impl FnOnce() -> Result<ClientConfig, rustls::Error>,
) -> Result<BufReader<StreamOwned<ClientConnection, TcpStream>>, GatewayError> {
    let config = Arc::new(config().map_err(map_tls_init_err)?);
    // An IPv6 address needs its brackets to connect, but a certificate names it without them.
    let name = host.trim_start_matches('[').trim_end_matches(']');
    let server_name = rustls::pki_types::ServerName::try_from(name.to_owned())
        .map_err(|e| GatewayError::SendFailed(format!("Invalid server name: {e}")))?;
    let mut conn = ClientConnection::new(config, server_name).map_err(map_tls_init_err)?;
    conn.complete_io(&mut tcp)
        .map_err(|e| GatewayError::SendFailed(format!("SMTP TLS handshake with {host}: {e}")))?;
    Ok(BufReader::new(StreamOwned::new(conn, tcp)))
}

/// Read the greeting and introduce ourselves. Returns the extensions that the server lists.
fn read_greeting(stream: &mut BufReader<impl Read + Write>) -> Result<String, GatewayError> {
    require_code("greeting", &read_reply(stream)?, "220")?;
    let extensions = send_cmd(stream, EHLO)?;
    require_code("EHLO", &extensions, "250")?;
    Ok(extensions)
}

fn offers_starttls(extensions: &str) -> bool {
    extensions.lines().any(|line| {
        line.get(4..)
            .is_some_and(|keyword| keyword.trim().eq_ignore_ascii_case("STARTTLS"))
    })
}

/// Log in and send the message.
fn submit(
    stream: &mut BufReader<impl Read + Write>,
    req: &SmtpSendRaw<'_>,
) -> Result<(), GatewayError> {
    require_code("AUTH LOGIN", &send_cmd(stream, "AUTH LOGIN")?, "334")?;
    let username = STANDARD.encode(req.username);
    require_code("username", &send_cmd(stream, &username)?, "334")?;
    let auth_resp = send_cmd(stream, &STANDARD.encode(req.password))?;
    if !auth_resp.starts_with("235") {
        return Err(GatewayError::SendFailed(format!(
            "SMTP AUTH failed: {}",
            auth_resp.trim()
        )));
    }

    let _from_resp = send_cmd(stream, &format!("MAIL FROM:<{}>", req.from))?;
    let _to_resp = send_cmd(stream, &format!("RCPT TO:<{}>", req.to))?;
    require_code("DATA", &send_cmd(stream, "DATA")?, "354")?;

    let ct = req
        .content_type_override
        .unwrap_or("text/plain; charset=utf-8");
    let message = format!(
        "From: {}\r\nTo: {}\r\nSubject: {}\r\nContent-Type: {ct}\r\nMIME-Version: 1.0\r\n\r\n{}",
        req.from,
        req.to,
        req.subject.replace(char::is_control, " "),
        req.body
    );
    let data = data_lines(&message) + ".\r\n";
    write_text(stream.get_mut(), "SMTP DATA write", &data)?;
    let data_resp = read_reply(stream)?;
    if !data_resp.starts_with("250") {
        return Err(GatewayError::SendFailed(format!(
            "SMTP DATA rejected: {}",
            data_resp.trim()
        )));
    }

    let _ = send_cmd(stream, "QUIT");
    debug!("Email sent via SMTP to {}", req.to);
    Ok(())
}

/// End every line with CRLF and double a leading dot, as DATA requires.
fn data_lines(message: &str) -> String {
    let message = message.replace("\r\n", "\n").replace('\r', "\n");
    let mut data = String::with_capacity(message.len());
    for line in message.split('\n') {
        if line.starts_with('.') {
            data.push('.');
        }
        data.push_str(line);
        data.push_str("\r\n");
    }
    data
}

/// Read one reply, with every line of a multiline one.
fn read_reply(stream: &mut impl BufRead) -> Result<String, GatewayError> {
    let mut reply = String::new();
    let mut expected_code: Option<[u8; 3]> = None;
    let mut stream = stream.take(MAX_REPLY_BYTES);
    loop {
        let start = reply.len();
        stream
            .read_line(&mut reply)
            .map_err(|e| GatewayError::SendFailed(format!("SMTP read: {e}")))?;
        let line = &reply[start..];
        if !line.ends_with('\n') {
            return Err(GatewayError::SendFailed("SMTP reply ended early".into()));
        }
        let line = line.trim_end_matches(['\r', '\n']).as_bytes();
        let separator = line.get(3).copied();
        let Some(code) = line.first_chunk::<3>().copied().filter(|code| {
            code.iter().all(u8::is_ascii_digit)
                && expected_code.is_none_or(|expected| expected == *code)
                && matches!(separator, None | Some(b' ' | b'-'))
        }) else {
            return Err(GatewayError::SendFailed("Invalid SMTP reply".into()));
        };
        if separator != Some(b'-') {
            return Ok(reply);
        }
        expected_code = Some(code);
    }
}

fn send_cmd(stream: &mut BufReader<impl Read + Write>, cmd: &str) -> Result<String, GatewayError> {
    write_text(stream.get_mut(), "SMTP write", &format!("{cmd}\r\n"))?;
    read_reply(stream)
}

fn write_text(socket: &mut impl Write, step: &str, text: &str) -> Result<(), GatewayError> {
    socket
        .write_all(text.as_bytes())
        .and_then(|()| socket.flush())
        .map_err(|e| GatewayError::SendFailed(format!("{step}: {e}")))
}

fn require_code(step: &str, reply: &str, expected: &str) -> Result<(), GatewayError> {
    let code = &reply[..3];
    if code != expected {
        return Err(GatewayError::SendFailed(format!(
            "SMTP {step} rejected: {code}"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/smtp_tls.rs"]
mod tls_tests;
