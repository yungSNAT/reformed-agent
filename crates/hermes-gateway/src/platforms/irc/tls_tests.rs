//! TLS peer verification against a certificate that no public authority issued.

use std::net::{TcpListener, TcpStream};
use std::sync::Arc;

use aws_lc_rs::encoding::{AsDer, PublicKeyX509Der};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName};

use super::transport::handshake_and_set_poll;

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

/// Complete a handshake as a client that trusts `certificate` itself.
fn handshake_trusting(certificate: CertificateDer<'static>, tcp: &mut TcpStream) {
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
    while client.is_handshaking() {
        client.complete_io(tcp).expect("trusted handshake");
    }
}

#[test]
fn a_certificate_from_an_untrusted_issuer_is_refused() {
    let (certificate, key) = self_signed_localhost();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], key.into())
        .expect("server certificate");
    let config = Arc::new(config);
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
