// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The login must never cross the network unencrypted, or reach a server that cannot prove its name.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

use super::*;
use crate::platforms::tls_fixture::{client_config, self_signed_localhost, server_config};

const SENDER: &str = "agent@example.invalid";
const RECIPIENT: &str = "reader@example.invalid";
const FIXTURE_PASSWORD: &str = "fixture-local";
// Longer than Windows may take to look up the issuer of an unknown certificate.
const LIMIT: Duration = Duration::from_secs(30);
const OFFER: &str = "250-fixture\r\n250-StartTLS\r\n250 AUTH LOGIN\r\n";

fn request(host: &str) -> SmtpSendRaw<'_> {
    SmtpSendRaw {
        host,
        port: 587,
        username: SENDER,
        password: FIXTURE_PASSWORD,
        from: SENDER,
        to: RECIPIENT,
        subject: "Fixture subject",
        body: "Hello café\n.\nBye",
        content_type_override: None,
    }
}

/// The server's end of the connection. It records every byte as it crossed the network.
struct Wire {
    tcp: TcpStream,
    seen: Arc<Mutex<Vec<u8>>>,
}

impl Read for Wire {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let count = self.tcp.read(buf)?;
        self.seen.lock().unwrap().extend(&buf[..count]);
        Ok(count)
    }
}

impl Write for Wire {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.tcp.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.tcp.flush()
    }
}

/// Send the fixture message to `serve`. Returns the outcome, the bytes that crossed the network
/// and what `serve` returned.
fn deliver_to<T: Send + 'static>(
    security: Security,
    host: &str,
    tls_config: impl FnOnce() -> Result<ClientConfig, rustls::Error>,
    serve: impl FnOnce(BufReader<Wire>) -> T + Send + 'static,
) -> (Result<(), String>, Vec<u8>, T) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let tcp = TcpStream::connect(listener.local_addr().expect("address")).expect("connect");
    tcp.set_read_timeout(Some(LIMIT)).expect("client timeout");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let server = std::thread::spawn(move || {
        let (tcp, _) = listener.accept().expect("accept");
        tcp.set_read_timeout(Some(LIMIT)).expect("server timeout");
        serve(BufReader::new(Wire { tcp, seen: record }))
    });
    let port = if security == Security::Implicit {
        465
    } else {
        587
    };
    let request = SmtpSendRaw {
        port,
        ..request(host)
    };
    // The address that production would read from a socket to a remote server.
    let peer = Ok(SocketAddr::from(([192, 0, 2, 1], port)));
    let result = deliver(tcp, peer, tls_config, &request);
    let served = server.join().expect("server thread");
    let seen = seen.lock().unwrap().clone();
    (result.map_err(|error| error.to_string()), seen, served)
}

fn say(client: &mut BufReader<impl Read + Write>, text: &str) {
    let socket = client.get_mut();
    socket.write_all(text.as_bytes()).expect("server write");
    socket.flush().expect("server flush");
}

/// Expect each command in turn and answer it.
fn answer(client: &mut BufReader<impl Read + Write>, script: &[(&str, &str)]) {
    for (command, reply) in script {
        let mut line = String::new();
        client.read_line(&mut line).expect("client command");
        assert_eq!(line, format!("{command}\r\n"));
        say(client, reply);
    }
}

/// Read until the client hangs up.
fn rest(mut client: impl Read) -> String {
    let mut rest = Vec::new();
    if let Err(error) = client.read_to_end(&mut rest) {
        assert!(
            !matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock),
            "the client kept the connection open"
        );
    }
    String::from_utf8_lossy(&rest).into_owned()
}

fn secure(
    client: BufReader<Wire>,
    config: Arc<ServerConfig>,
) -> BufReader<StreamOwned<ServerConnection, Wire>> {
    let connection = ServerConnection::new(config).expect("server connection");
    BufReader::new(StreamOwned::new(connection, client.into_inner()))
}

/// Accept the login and one message. Returns the message as it was sent.
fn accept_message(client: &mut BufReader<impl Read + Write>) -> String {
    answer(
        client,
        &[
            ("AUTH LOGIN", "334 VXNlcm5hbWU6\r\n"),
            (STANDARD.encode(SENDER).as_str(), "334 UGFzc3dvcmQ6\r\n"),
            (
                STANDARD.encode(FIXTURE_PASSWORD).as_str(),
                "235 Authenticated\r\n",
            ),
            (
                format!("MAIL FROM:<{SENDER}>").as_str(),
                "250 Sender accepted\r\n",
            ),
            (
                format!("RCPT TO:<{RECIPIENT}>").as_str(),
                "250 Accepted\r\n",
            ),
            ("DATA", "354 Send message\r\n"),
        ],
    );
    let mut message = String::new();
    while !message.ends_with("\r\n.\r\n") {
        assert_ne!(client.read_line(&mut message).expect("message line"), 0);
    }
    say(client, "250 Queued\r\n");
    answer(client, &[("QUIT", "221 Goodbye\r\n")]);
    message
}

fn expected_message() -> String {
    format!(
        "From: {SENDER}\r\nTo: {RECIPIENT}\r\nSubject: Fixture subject\r\n\
         Content-Type: text/plain; charset=utf-8\r\nMIME-Version: 1.0\r\n\r\n\
         Hello café\r\n..\r\nBye\r\n.\r\n"
    )
}

fn assert_login_not_in(seen: &[u8]) {
    for secret in [
        SENDER.to_owned(),
        FIXTURE_PASSWORD.to_owned(),
        STANDARD.encode(SENDER),
        STANDARD.encode(FIXTURE_PASSWORD),
    ] {
        assert!(
            !seen
                .windows(secret.len())
                .any(|part| part == secret.as_bytes()),
            "{secret} crossed the network"
        );
    }
}

#[test]
fn starttls_protects_the_login_and_the_message() {
    let (certificate, key) = self_signed_localhost();
    let config = server_config(certificate.clone(), key);
    let trusted = || Ok(client_config(certificate));
    let (result, seen, message) =
        deliver_to(Security::StartTls, "localhost", trusted, |mut client| {
            say(&mut client, "220 fixture\r\n");
            answer(&mut client, &[(EHLO, OFFER), ("STARTTLS", "220 Ready\r\n")]);
            let mut client = secure(client, config);
            answer(&mut client, &[(EHLO, "250 fixture\r\n")]);
            accept_message(&mut client)
        });
    assert_eq!(result, Ok(()));
    assert_eq!(message, expected_message());
    assert!(seen.starts_with(b"EHLO hermes-agent\r\nSTARTTLS\r\n\x16\x03"));
    assert_login_not_in(&seen);
}

#[test]
fn implicit_tls_protects_the_whole_session() {
    let (certificate, key) = self_signed_localhost();
    let config = server_config(certificate.clone(), key);
    let trusted = || Ok(client_config(certificate));
    let (result, seen, message) = deliver_to(Security::Implicit, "localhost", trusted, |client| {
        let mut client = secure(client, config);
        say(&mut client, "220 fixture\r\n");
        answer(&mut client, &[(EHLO, "250 fixture\r\n")]);
        accept_message(&mut client)
    });
    assert_eq!(result, Ok(()));
    assert_eq!(message, expected_message());
    assert!(seen.starts_with(b"\x16\x03"));
    assert_login_not_in(&seen);
}

#[test]
fn a_server_without_starttls_never_gets_the_login() {
    let tls_config = hermes_tools::tls::platform_tls_client_config;
    let (result, seen, extra) =
        deliver_to(Security::StartTls, "localhost", tls_config, |mut client| {
            say(&mut client, "220 fixture\r\n");
            let extensions = "250-fixture\r\n250-XSTARTTLS\r\n250 AUTH LOGIN PLAIN\r\n";
            answer(&mut client, &[(EHLO, extensions)]);
            rest(client)
        });
    assert_eq!(
        result.unwrap_err(),
        "Send failed: SMTP server localhost:587 does not offer STARTTLS, so the login was not \
         sent. Set smtp_port to 465, or use a server that offers STARTTLS"
    );
    assert_eq!(extra, "");
    assert_login_not_in(&seen);
    assert_eq!(String::from_utf8_lossy(&seen), "EHLO hermes-agent\r\n");
}

#[test]
fn a_failed_switch_to_tls_ends_the_session() {
    for (reply, expected) in [
        ("454 Not available\r\n", "SMTP STARTTLS rejected: 454"),
        (
            "220 Ready\r\n250 AUTH LOGIN\r\n",
            "SMTP server sent unexpected data before TLS started",
        ),
    ] {
        let tls_config = hermes_tools::tls::platform_tls_client_config;
        let (result, seen, extra) = deliver_to(
            Security::StartTls,
            "localhost",
            tls_config,
            move |mut client| {
                say(&mut client, "220 fixture\r\n");
                answer(&mut client, &[(EHLO, OFFER), ("STARTTLS", reply)]);
                rest(client)
            },
        );
        assert_eq!(result.unwrap_err(), format!("Send failed: {expected}"));
        assert_eq!(extra, "");
        assert_login_not_in(&seen);
    }
}

#[test]
fn a_server_that_cannot_prove_its_name_is_refused() {
    let (certificate, key) = self_signed_localhost();
    let config = server_config(certificate.clone(), key);
    for security in [Security::StartTls, Security::Implicit] {
        // The first server has an unknown issuer, which each system words in its own way, and the
        // second has a certificate for another name.
        for (host, trust_issuer, expected) in [
            ("localhost", false, "invalid peer certificate"),
            ("127.0.0.1", true, "not valid for name"),
            ("[::1]", true, "not valid for name"),
        ] {
            let certificate = certificate.clone();
            let config = Arc::clone(&config);
            let tls_config = move || {
                if trust_issuer {
                    Ok(client_config(certificate))
                } else {
                    hermes_tools::tls::platform_tls_client_config()
                }
            };
            let (result, seen, extra) =
                deliver_to(security, host, tls_config, move |mut client| {
                    if security == Security::StartTls {
                        say(&mut client, "220 fixture\r\n");
                        answer(&mut client, &[(EHLO, OFFER), ("STARTTLS", "220 Ready\r\n")]);
                    }
                    rest(secure(client, config))
                });
            let error = result.unwrap_err();
            let prefix = format!("Send failed: SMTP TLS handshake with {host}: ");
            assert!(error.starts_with(&prefix), "{error}");
            assert!(error.contains(expected), "{error}");
            assert_eq!(extra, "");
            assert_login_not_in(&seen);
        }
    }
}

#[test]
fn a_greeting_refused_inside_tls_stops_before_the_login() {
    let (certificate, key) = self_signed_localhost();
    let config = server_config(certificate.clone(), key);
    let trusted = || Ok(client_config(certificate));
    let (result, _, extra) = deliver_to(Security::StartTls, "localhost", trusted, |mut client| {
        say(&mut client, "220 fixture\r\n");
        answer(&mut client, &[(EHLO, OFFER), ("STARTTLS", "220 Ready\r\n")]);
        let mut client = secure(client, config);
        answer(&mut client, &[(EHLO, "550 EHLO rejected\r\n")]);
        rest(client)
    });
    assert_eq!(result.unwrap_err(), "Send failed: SMTP EHLO rejected: 550");
    assert_eq!(extra, "");
}

#[test]
fn tls_setup_failures_are_reported() {
    let broken = || Err(rustls::Error::General("fixture".into()));
    let (result, seen, _) = deliver_to(Security::Implicit, "localhost", broken, rest);
    let error = result.unwrap_err();
    assert!(error.contains("TLS init: "), "{error}");
    assert_eq!(seen, b"");

    let tls_config = hermes_tools::tls::platform_tls_client_config;
    let (result, seen, _) = deliver_to(Security::Implicit, "not a host", tls_config, rest);
    let error = result.unwrap_err();
    assert!(error.contains("Invalid server name: "), "{error}");
    assert_eq!(seen, b"");
}

#[test]
fn only_a_loopback_peer_is_used_without_tls() {
    let peer =
        |address: &str| -> std::io::Result<SocketAddr> { Ok(address.parse().expect("address")) };
    for (port, peer, expected) in [
        (587, peer("127.0.0.1:587"), Security::Local),
        (1025, peer("[::1]:1025"), Security::Local),
        (1025, peer("[::ffff:127.0.0.1]:1025"), Security::Local),
        (465, peer("127.0.0.1:465"), Security::Implicit),
        (465, peer("192.0.2.1:465"), Security::Implicit),
        (587, peer("192.0.2.1:587"), Security::StartTls),
        (25, peer("192.168.0.2:25"), Security::StartTls),
        (587, Err(ErrorKind::NotConnected.into()), Security::StartTls),
    ] {
        let label = format!("{port} {peer:?}");
        assert_eq!(Security::for_peer(port, peer), expected, "{label}");
    }
}

#[test]
fn a_connection_has_time_limits_and_a_failed_one_names_the_server() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let tcp = connect(&address.to_string()).expect("connect");
    assert_eq!(tcp.read_timeout().expect("read timeout"), Some(TIMEOUT));
    assert_eq!(tcp.write_timeout().expect("write timeout"), Some(TIMEOUT));

    let refused = SmtpSendRaw {
        port: 1,
        ..request("127.0.0.1")
    };
    let error = smtp_send_raw(refused).unwrap_err().to_string();
    assert!(
        error.starts_with("Send failed: SMTP connect 127.0.0.1:1: "),
        "{error}"
    );
}

#[test]
fn an_address_that_could_add_a_command_is_refused_before_connecting() {
    for (from, to) in [
        (SENDER, "reader@example.invalid\r\nDATA"),
        (SENDER, "reader@example.invalid> NOTIFY=NEVER"),
        ("<agent@example.invalid", RECIPIENT),
    ] {
        let request = SmtpSendRaw {
            from,
            to,
            ..request("not a host")
        };
        assert_eq!(
            smtp_send_raw(request).unwrap_err().to_string(),
            "Send failed: Email address contains a line break, < or >"
        );
    }
}

#[test]
fn message_lines_end_with_crlf_and_leading_dots_are_doubled() {
    assert_eq!(
        data_lines(".a\n..b\rc.\r\n.\r\n\r\nend"),
        "..a\r\n...b\r\nc.\r\n..\r\n\r\nend\r\n"
    );
}

#[test]
fn malformed_replies_are_refused() {
    let cases: [(&[u8], &str); 6] = [
        (b"2x0 fixture\r\n", "Invalid SMTP reply"),
        (b"250_fixture\r\n", "Invalid SMTP reply"),
        (b"25\r\n", "Invalid SMTP reply"),
        (b"250-fixture\r\n251 Done\r\n", "Invalid SMTP reply"),
        (b"250 fixture", "SMTP reply ended early"),
        (
            b"250 \xff\r\n",
            "SMTP read: stream did not contain valid UTF-8",
        ),
    ];
    for (mut reply, expected) in cases {
        let error = read_reply(&mut reply).unwrap_err();
        assert_eq!(error.to_string(), format!("Send failed: {expected}"));
    }
    let endless = "250-a\r\n".repeat(20_000) + "250 end\r\n";
    let error = read_reply(&mut endless.as_bytes()).unwrap_err();
    assert_eq!(error.to_string(), "Send failed: SMTP reply ended early");
    let long = "250-a\r\n".repeat(9_000) + "250 end\r\n";
    assert_eq!(read_reply(&mut long.as_bytes()).unwrap(), long);
    let reply = read_reply(&mut &b"250-a\r\n250\r\n250 next\r\n"[..]).unwrap();
    assert_eq!(reply, "250-a\r\n250\r\n");
}

#[test]
fn a_write_that_never_leaves_is_an_error() {
    struct Unflushed;
    impl Write for Unflushed {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("fixture"))
        }
    }
    let error = write_text(&mut Unflushed, "SMTP DATA write", "x").unwrap_err();
    assert_eq!(error.to_string(), "Send failed: SMTP DATA write: fixture");
}
