//! TLS peer verification against a certificate that no public authority issued, and
//! servers that send a TLS record slowly.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aws_lc_rs::encoding::{AsDer, PublicKeyX509Der};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName};
use tokio::sync::{mpsc, oneshot, watch};

use super::transport::{build_tls_connection, complete_handshake, handshake_and_set_poll};
use super::IrcAdapter;

const SEQUENCE: u8 = 0x30;
const ECDSA_WITH_SHA256: &[u8] = b"\x30\x0a\x06\x08\x2a\x86\x48\xce\x3d\x04\x03\x02";

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let length = u16::try_from(body.len()).expect("short DER value");
    let mut encoded = vec![tag, 0x82];
    encoded.extend(length.to_be_bytes());
    if length < 0x80 {
        encoded = vec![tag, length.to_be_bytes()[1]];
    } else if length < 0x100 {
        encoded = vec![tag, 0x81, length.to_be_bytes()[1]];
    }
    encoded.extend(body);
    encoded
}

/// Self-sign a certificate for `localhost` that is valid apart from its issuer.
fn self_signed_localhost() -> (CertificateDer<'static>, PrivatePkcs8KeyDer<'static>) {
    let random = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random)
        .expect("generate key");
    let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref())
        .expect("load key");
    let public_key: PublicKeyX509Der<'_> = key.public_key().as_der().expect("public key");

    let common_name = der(
        SEQUENCE,
        &[b"\x06\x03\x55\x04\x03", &der(0x0c, &[b"localhost"])],
    );
    let name = der(SEQUENCE, &[&der(0x31, &[&common_name])]);
    let validity = der(
        SEQUENCE,
        &[
            &der(0x17, &[b"250101000000Z"]),
            &der(0x18, &[b"20991231235959Z"]),
        ],
    );
    let alternative_names = der(SEQUENCE, &[&der(0x82, &[b"localhost"])]);
    let extension = der(
        SEQUENCE,
        &[b"\x06\x03\x55\x1d\x11", &der(0x04, &[&alternative_names])],
    );
    let body = der(
        SEQUENCE,
        &[
            b"\xa0\x03\x02\x01\x02\x02\x01\x01", // version 3, serial number 1
            ECDSA_WITH_SHA256,
            &name,
            &validity,
            &name,
            public_key.as_ref(),
            &der(0xa3, &[&der(SEQUENCE, &[&extension])]),
        ],
    );
    let signature = key.sign(&random, &body).expect("sign certificate");
    let signature = der(0x03, &[&[0], signature.as_ref()]);
    let certificate = der(SEQUENCE, &[&body, ECDSA_WITH_SHA256, &signature]);
    let key = PrivatePkcs8KeyDer::from(pkcs8.as_ref().to_vec());
    (certificate.into(), key)
}

fn server_config(
    certificate: CertificateDer<'static>,
    key: PrivatePkcs8KeyDer<'static>,
) -> Arc<rustls::ServerConfig> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key.into())
        .expect("server certificate");
    Arc::new(config)
}

/// Complete a handshake as a client that trusts `certificate` itself.
fn handshake_trusting(
    certificate: CertificateDer<'static>,
    tcp: &mut TcpStream,
) -> rustls::ClientConnection {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate).expect("trust anchor");
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from("localhost").expect("server name");
    let mut client = rustls::ClientConnection::new(Arc::new(config), name).expect("client");
    complete_handshake(&mut client, tcp, Duration::from_secs(10)).expect("trusted handshake");
    client
}

#[test]
fn a_certificate_from_an_untrusted_issuer_is_refused() {
    let (certificate, key) = self_signed_localhost();
    let config = server_config(certificate.clone(), key);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut tcp, _) = listener.accept().expect("accept");
            let mut tls = rustls::ServerConnection::new(Arc::clone(&config)).expect("server");
            while tls.is_handshaking() && tls.complete_io(&mut tcp).is_ok() {}
        }
    });

    // The certificate is sound: only its issuer separates the two outcomes.
    let mut trusted = TcpStream::connect(address).expect("connect");
    handshake_trusting(certificate, &mut trusted);
    let untrusted = TcpStream::connect(address).expect("connect");
    let error = handshake_and_set_poll(untrusted, true, "localhost")
        .map(|_| ())
        .expect_err("untrusted issuer");

    assert!(error.to_string().contains("UnknownIssuer"), "{error}");
    server.join().expect("server thread");
}

/// Try a handshake that the server never completes.
fn unfinished_handshake(tcp: &mut TcpStream, limit: Duration) -> ErrorKind {
    let mut client = build_tls_connection("localhost").expect("client");
    complete_handshake(&mut client, tcp, limit)
        .expect_err("the server never completes the handshake")
        .kind()
}

#[test]
fn a_silent_server_cannot_outlast_the_handshake_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    for limit in [Duration::ZERO, Duration::from_millis(100)] {
        let mut tcp = TcpStream::connect(address).expect("connect");
        tcp.set_read_timeout(Some(Duration::from_secs(8)))
            .expect("fallback timeout");
        let began = Instant::now();
        let kind = unfinished_handshake(&mut tcp, limit);
        assert!(
            matches!(kind, ErrorKind::TimedOut | ErrorKind::WouldBlock),
            "{limit:?}: {kind:?}"
        );
        assert!(began.elapsed() < Duration::from_secs(6), "{limit:?}");
    }
}

#[test]
fn a_dribbling_server_cannot_extend_the_handshake_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let server = std::thread::spawn(move || {
        let (mut tcp, _) = listener.accept().expect("accept");
        tcp.set_nodelay(true).expect("no delay");
        // The header announces 16 KiB. A client that waits for it sees the socket close instead.
        let mut record = vec![0; 1000];
        record[..5].copy_from_slice(b"\x16\x03\x03\x40\x00");
        for byte in record {
            if tcp.write_all(&[byte]).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    let mut tcp = TcpStream::connect(address).expect("connect");
    let kind = unfinished_handshake(&mut tcp, Duration::from_millis(100));
    drop(tcp);
    assert!(
        matches!(kind, ErrorKind::TimedOut | ErrorKind::WouldBlock),
        "{kind:?}"
    );
    server.join().expect("server thread");
}

#[test]
fn a_read_that_stalls_after_part_of_the_handshake_is_an_error() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let mut tcp = TcpStream::connect(listener.local_addr().expect("address")).expect("connect");
    let (mut server, _) = listener.accept().expect("accept");
    server.write_all(b"\x16\x03\x03").expect("part of a header");
    tcp.set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    tcp.peek(&mut [0]).expect("the part has arrived");
    // A non-blocking socket reports `WouldBlock` everywhere, as a Unix read timeout does.
    tcp.set_nonblocking(true).expect("non-blocking");
    let kind = unfinished_handshake(&mut tcp, Duration::from_secs(5));
    assert_eq!(kind, ErrorKind::TimedOut);
}

/// Dribble one record holding `line` until a whole line arrives from the client, then send the
/// rest. The last byte is held back, so the client must answer before the record is complete.
fn dribble_until_answered(
    listener: &TcpListener,
    config: Arc<rustls::ServerConfig>,
    line: &str,
    dribbling: oneshot::Sender<()>,
) -> (TcpStream, Vec<u8>) {
    let (mut tcp, _) = listener.accept().expect("accept");
    tcp.set_nodelay(true).expect("no delay");
    let mut tls = rustls::ServerConnection::new(config).expect("server");
    while tls.is_handshaking() {
        tls.complete_io(&mut tcp).expect("server handshake");
    }
    tls.writer().write_all(line.as_bytes()).expect("plaintext");
    let mut record = Vec::new();
    while tls.wants_write() {
        tls.write_tls(&mut record).expect("encrypt");
    }
    tcp.set_nonblocking(true).expect("non-blocking");
    // Go on for long enough that the client is reading when the test queues its line.
    let mut sent = 60;
    for byte in &record[..sent] {
        tcp.write_all(&[*byte]).expect("start of the record");
        std::thread::sleep(Duration::from_millis(2));
    }
    dribbling.send(()).expect("test is waiting");
    let mut heard = Vec::new();
    while sent < record.len() - 1 && !heard.ends_with(b"\r\n") {
        tcp.write_all(&record[sent..=sent]).expect("dribble");
        sent += 1;
        std::thread::sleep(Duration::from_millis(2));
        if tls.read_tls(&mut tcp).is_ok() {
            tls.process_new_packets().expect("client records");
            // This keeps what it read and then reports that no more is ready.
            let _ = tls.reader().read_to_end(&mut heard);
        }
    }
    tcp.write_all(&record[sent..]).expect("rest of the record");
    (tcp, heard)
}

#[tokio::test]
async fn a_dribbled_record_neither_blocks_sending_nor_gets_lost() {
    let (certificate, key) = self_signed_localhost();
    let config = server_config(certificate.clone(), key);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let text = "x".repeat(2000);
    let line = format!(":srv NOTICE hermes :{text}\r\n");
    let (started, dribbling) = oneshot::channel();
    let server =
        std::thread::spawn(move || dribble_until_answered(&listener, config, &line, started));

    let mut tcp = TcpStream::connect(address).expect("connect");
    let tls = handshake_trusting(certificate, &mut tcp);
    tcp.set_read_timeout(Some(Duration::from_millis(25)))
        .expect("poll timeout");
    let (outbound, queue) = mpsc::channel(1);
    let (lines, mut input) = mpsc::channel(1);
    let stop = Arc::new(AtomicBool::new(false));
    let task = IrcAdapter::spawn_io_task(
        tcp,
        Some(tls),
        queue,
        lines,
        Arc::clone(&stop),
        watch::Sender::new(()),
    );
    tokio::time::timeout(Duration::from_secs(5), dribbling)
        .await
        .expect("dribble deadline")
        .expect("dribble started");
    outbound
        .try_send("PRIVMSG #a :hi".to_owned().into())
        .expect("queue");

    let (_socket, heard) = server.join().expect("server thread");
    assert_eq!(String::from_utf8_lossy(&heard), "PRIVMSG #a :hi\r\n");
    let notice = tokio::time::timeout(Duration::from_secs(5), input.recv())
        .await
        .expect("record deadline")
        .expect("complete record");
    assert_eq!(notice.params, ["hermes", text.as_str()]);
    stop.store(true, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("stop deadline")
        .expect("IO task");
}
