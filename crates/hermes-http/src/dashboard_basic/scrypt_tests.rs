// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use base64::engine::general_purpose::STANDARD;
use base64::Engine;

use super::scrypt::{
    dummy_hash, hash_password, hash_password_with_params, parse_password_hash, scrypt_kdf,
    validate_params, validate_password_hash, verify_password, ScryptParams, DEFAULT_SCRYPT_DKLEN,
    DEFAULT_SCRYPT_N, DEFAULT_SCRYPT_P, DEFAULT_SCRYPT_R, MAX_SCRYPT_DKLEN,
};

fn random_test_bytes() -> [u8; 16] {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS CSPRNG available for test fixture");
    bytes
}

fn random_test_value() -> String {
    hex::encode(random_test_bytes())
}

fn assert_rfc7914_vector(pwd: &[u8], salt: &[u8], params: ScryptParams, ends: (&str, &str)) {
    let dk = scrypt_kdf(pwd, salt, params).expect("RFC 7914 vector derives");
    assert_eq!(dk.len(), params.dklen);
    let encoded = hex::encode(&dk);
    assert!(encoded.starts_with(ends.0), "prefix mismatch: {encoded}");
    assert!(encoded.ends_with(ends.1), "suffix mismatch: {encoded}");
}

#[test]
fn scrypt_kdf_matches_rfc7914_test_vectors() {
    assert_rfc7914_vector(
        b"",
        b"",
        ScryptParams {
            n: 16,
            r: 1,
            p: 1,
            dklen: 64,
        },
        ("77d6576238657b203b19ca42c18a0497", "cf35e20c38d18906"),
    );
    assert_rfc7914_vector(
        b"password",
        b"NaCl",
        ScryptParams {
            n: 1024,
            r: 8,
            p: 16,
            dklen: 64,
        },
        ("fdbabe1c9d3472007856e7190d01e9fe", "8360cbdfa2cc0640"),
    );
    assert_rfc7914_vector(
        b"pleaseletmein",
        b"SodiumChloride",
        ScryptParams {
            n: 16_384,
            r: 8,
            p: 1,
            dklen: 64,
        },
        ("7023bdcb3afd7348461c06cd81fd38eb", "dfcf017b45575887"),
    );
}

#[test]
fn scrypt_hash_matches_python_hashlib_wire_format() {
    let salt = b"0123456789abcdef";
    let fast_params = ScryptParams {
        n: 16,
        r: 1,
        p: 1,
        dklen: 32,
    };
    let fast = hash_password_with_params("correct-horse", salt, fast_params).expect("fast hash");
    let expected_fast_dk = concat!("8XzxvFeo1r+wpKAC5H9j7B", "hwC+Kxcc0rhLhWUThJwRU=");
    let expected_fast = format!("scrypt$16$1$1${}${expected_fast_dk}", STANDARD.encode(salt));
    assert_eq!(fast, expected_fast);
    assert!(validate_password_hash(&fast));
    assert!(verify_password("correct-horse", &fast));
    assert!(!verify_password("wrong-horse", &fast));

    let default_hash =
        hash_password_with_params("correct-horse", salt, ScryptParams::default()).expect("std");
    let expected_std_dk = concat!("j3OclHNko+F7TbOjNyV8uy", "azTf5sEzhM0VYB9bxVx5A=");
    assert!(default_hash.ends_with(expected_std_dk));
    assert!(verify_password("correct-horse", &default_hash));
}

#[test]
fn hash_password_generates_distinct_salts_and_verifies() {
    let input = random_test_value();
    let other = random_test_value();
    let h1 = hash_password(&input);
    let h2 = hash_password(&input);
    assert_ne!(h1, h2);
    let parsed = parse_password_hash(&h1).expect("parse generated hash");
    assert_eq!(parsed.params.n, DEFAULT_SCRYPT_N);
    assert_eq!(parsed.params.r, DEFAULT_SCRYPT_R);
    assert_eq!(parsed.params.p, DEFAULT_SCRYPT_P);
    assert_eq!(parsed.params.dklen, DEFAULT_SCRYPT_DKLEN);
    assert_eq!(parsed.salt.len(), 16);
    assert!(verify_password(&input, &h1));
    assert!(!verify_password(&other, &h1));
}

#[test]
fn scrypt_kdf_rejects_invalid_and_over_cap_parameters() {
    let input = random_test_bytes();
    let salt = random_test_bytes();
    let bad_tuples = [
        (0, 1, 1, 32),
        (1, 1, 1, 32),
        (3, 1, 1, 32),
        (16, 0, 1, 32),
        (16, 1, 0, 32),
        (16, 1, 1, 0),
        (16, 1, 1, MAX_SCRYPT_DKLEN + 1),
        (16, 1024, 1_048_576, 32),
        (32_768, 8, 1, 32),
    ];
    for (n, r, p, dklen) in bad_tuples {
        let params = ScryptParams { n, r, p, dklen };
        assert!(scrypt_kdf(&input, &salt, params).is_err(), "{params:?}");
    }
}

#[test]
fn scrypt_validate_params_enforces_exact_rfc_and_memory_boundaries() {
    let input = random_test_bytes();
    let salt = random_test_bytes();
    let min_n = ScryptParams {
        n: 2,
        r: 1,
        p: 1,
        dklen: MAX_SCRYPT_DKLEN,
    };
    assert_eq!(
        scrypt_kdf(&input, &salt, min_n).unwrap().len(),
        MAX_SCRYPT_DKLEN
    );
    let exact_mem = ScryptParams {
        n: 128,
        r: 1024,
        p: 126,
        dklen: 32,
    };
    assert!(validate_params(exact_mem).is_ok());
    let over_mem = ScryptParams {
        n: 128,
        r: 1024,
        p: 127,
        dklen: 32,
    };
    assert!(validate_params(over_mem).is_err());
    let exact_rp_cap = ScryptParams {
        n: 2,
        r: 1,
        p: 1 << 30,
        dklen: 32,
    };
    assert!(validate_params(exact_rp_cap)
        .unwrap_err()
        .contains("RFC 7914"));
    let below_rp_cap = ScryptParams {
        n: 2,
        r: 1,
        p: (1 << 30) - 1,
        dklen: 32,
    };
    assert!(validate_params(below_rp_cap)
        .unwrap_err()
        .contains("memory"));
}

#[test]
fn parse_validate_and_verify_reject_malformed_and_over_cap_hashes() {
    let salt_b64 = STANDARD.encode(b"0123456789abcdef");
    let dk_b64 = STANDARD.encode([7u8; 32]);
    let malformed = [
        "",
        "pbkdf2$16$1$1$AAAA$AAAA",
        "scrypt$16$1$1$AAAA",
        "scrypt$16$1$1$AAAA$AAAA$extra",
        "scrypt$abc$1$1$AAAA$AAAA",
        "scrypt$1$1$1$AAAA$AAAA",
        "scrypt$6$1$1$AAAA$AAAA",
        "scrypt$16$0$1$AAAA$AAAA",
        "scrypt$16$1$0$AAAA$AAAA",
        "scrypt$16$1$1$!!!$AAAA",
        "scrypt$16$1$1$AAAA$!!!",
        "scrypt$16$1$1$AAAA$",
    ];
    let candidate = random_test_value();
    for raw in malformed {
        assert!(parse_password_hash(raw).is_none(), "{raw:?} must not parse");
        assert!(!validate_password_hash(raw), "{raw:?} must not validate");
        assert!(!verify_password(&candidate, raw), "{raw:?} must not verify");
    }
    let over_cap = format!("scrypt$32768$8$1${salt_b64}${dk_b64}");
    assert!(parse_password_hash(&over_cap).is_some());
    assert!(!validate_password_hash(&over_cap));
    assert!(!verify_password(&candidate, &over_cap));
    assert!(validate_password_hash(dummy_hash()));
    assert!(!verify_password(&candidate, dummy_hash()));
}
