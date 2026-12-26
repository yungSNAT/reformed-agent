// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! TLS server fixtures for the adapter tests.

use std::sync::Arc;

use aws_lc_rs::encoding::{AsDer, PublicKeyX509Der};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};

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
pub(super) fn self_signed_localhost() -> (CertificateDer<'static>, PrivatePkcs8KeyDer<'static>) {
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

pub(super) fn server_config(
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

/// Configure a client that trusts `certificate` and nothing else.
pub(super) fn client_config(certificate: CertificateDer<'static>) -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate).expect("trust anchor");
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth()
}
