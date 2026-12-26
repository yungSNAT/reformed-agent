// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Pure-Rust RFC 7914 scrypt password hashing compatible with upstream
//! `scrypt$<n>$<r>$<p>$<salt_b64>$<dk_b64>` hashes.

use std::sync::OnceLock;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

type HmacSha256 = Hmac<Sha256>;

/// Default interactive-login scrypt cost (`N = 2^14`, ~16 MiB).
pub const DEFAULT_SCRYPT_N: u32 = 16_384;
/// Default scrypt block size parameter.
pub const DEFAULT_SCRYPT_R: u32 = 8;
/// Default scrypt parallelization parameter.
pub const DEFAULT_SCRYPT_P: u32 = 1;
/// Default derived key length in bytes.
pub const DEFAULT_SCRYPT_DKLEN: usize = 32;
/// Salt length in bytes for newly generated password hashes.
pub const SCRYPT_SALT_BYTES: usize = 16;
/// Default OpenSSL-aligned memory ceiling (32 MiB) enforced on every derivation.
pub const DEFAULT_MAXMEM_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum derived key length accepted for password hashes (1 KiB).
pub const MAX_SCRYPT_DKLEN: usize = 1024;

/// RFC 7914 scrypt cost and output length parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScryptParams {
    pub n: u32,
    pub r: u32,
    pub p: u32,
    pub dklen: usize,
}

impl Default for ScryptParams {
    fn default() -> Self {
        Self {
            n: DEFAULT_SCRYPT_N,
            r: DEFAULT_SCRYPT_R,
            p: DEFAULT_SCRYPT_P,
            dklen: DEFAULT_SCRYPT_DKLEN,
        }
    }
}

/// Parsed components of a `scrypt$n$r$p$<salt_b64>$<dk_b64>` password hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedScryptHash {
    pub params: ScryptParams,
    pub salt: Vec<u8>,
    pub dk: Vec<u8>,
}

/// Validates RFC 7914 parameters and OpenSSL's 32 MiB default memory cap.
pub(super) fn validate_params(params: ScryptParams) -> Result<(), String> {
    if params.n <= 1 || !params.n.is_power_of_two() {
        return Err("scrypt parameter n must be a power of two greater than 1".to_string());
    }
    if params.r == 0 || params.p == 0 {
        return Err("scrypt parameters r and p must be positive".to_string());
    }
    if params.dklen == 0 || params.dklen > MAX_SCRYPT_DKLEN {
        return Err("scrypt dklen must be positive and within bounds".to_string());
    }
    let rp = u64::from(params.r) * u64::from(params.p);
    if rp >= (1u64 << 30) {
        return Err("scrypt r * p exceeds RFC 7914 limit".to_string());
    }
    let needed = 128u128 * u128::from(params.r) * (u128::from(params.n) + u128::from(params.p) + 2);
    if needed > u128::from(DEFAULT_MAXMEM_BYTES) {
        return Err(format!(
            "scrypt memory requirement ({needed} bytes) exceeds {DEFAULT_MAXMEM_BYTES} byte cap"
        ));
    }
    Ok(())
}

/// Single-iteration PBKDF2-HMAC-SHA256 (`c = 1`) used by RFC 7914 scrypt.
fn pbkdf2_hmac_sha256_iter1(password: &[u8], salt: &[u8], out: &mut [u8]) {
    for (block_index, chunk) in (1_u32..).zip(out.chunks_mut(32)) {
        let mut mac =
            HmacSha256::new_from_slice(password).expect("HMAC-SHA256 accepts any key length");
        mac.update(salt);
        mac.update(&block_index.to_be_bytes());
        let digest = mac.finalize().into_bytes();
        chunk.copy_from_slice(&digest[..chunk.len()]);
    }
}

fn quarter_round(x: &mut [u32; 16], idx: [usize; 4]) {
    let [a, b, c, d] = idx;
    x[b] ^= x[a].wrapping_add(x[d]).rotate_left(7);
    x[c] ^= x[b].wrapping_add(x[a]).rotate_left(9);
    x[d] ^= x[c].wrapping_add(x[b]).rotate_left(13);
    x[a] ^= x[d].wrapping_add(x[c]).rotate_left(18);
}

fn salsa20_8_core(input: &mut [u8; 64]) {
    let mut b = [0u32; 16];
    let (in_words, _) = input.as_chunks::<4>();
    for (word, bytes) in b.iter_mut().zip(in_words) {
        *word = u32::from_le_bytes(*bytes);
    }
    let mut x = b;
    for _ in 0..4 {
        quarter_round(&mut x, [0, 4, 8, 12]);
        quarter_round(&mut x, [5, 9, 13, 1]);
        quarter_round(&mut x, [10, 14, 2, 6]);
        quarter_round(&mut x, [15, 3, 7, 11]);
        quarter_round(&mut x, [0, 1, 2, 3]);
        quarter_round(&mut x, [5, 6, 7, 4]);
        quarter_round(&mut x, [10, 11, 8, 9]);
        quarter_round(&mut x, [15, 12, 13, 14]);
    }
    let (out_words, _) = input.as_chunks_mut::<4>();
    for (word, (orig, mixed)) in out_words.iter_mut().zip(b.into_iter().zip(x)) {
        *word = orig.wrapping_add(mixed).to_le_bytes();
    }
}

fn xor_into(dst: &mut [u8], src: &[u8]) {
    for (d, s) in dst.iter_mut().zip(src.iter()) {
        *d ^= *s;
    }
}

fn block_mix(input: &[u8], out: &mut [u8], r: usize) {
    let chunks = 2 * r;
    let mut x = [0u8; 64];
    x.copy_from_slice(&input[(chunks - 1) * 64..chunks * 64]);
    for i in 0..chunks {
        xor_into(&mut x, &input[i * 64..(i + 1) * 64]);
        salsa20_8_core(&mut x);
        let dst_chunk = if i % 2 == 0 { i / 2 } else { r + i / 2 };
        out[dst_chunk * 64..(dst_chunk + 1) * 64].copy_from_slice(&x);
    }
}

fn ro_mix(block: &mut [u8], n: usize, r: usize) {
    let block_len = 128 * r;
    let last_offset = (2 * r - 1) * 64;
    let mut v = Zeroizing::new(vec![0u8; n * block_len]);
    let mut x = Zeroizing::new(block.to_vec());
    let mut y = Zeroizing::new(vec![0u8; block_len]);
    for i in 0..n {
        v[i * block_len..(i + 1) * block_len].copy_from_slice(&x);
        block_mix(&x, &mut y, r);
        std::mem::swap(&mut x, &mut y);
    }
    for _ in 0..n {
        let idx_bytes: [u8; 8] = x[last_offset..last_offset + 8]
            .try_into()
            .expect("scrypt block holds 64-byte trailing chunk");
        let j = (u64::from_le_bytes(idx_bytes) as usize) & (n - 1);
        xor_into(&mut x, &v[j * block_len..(j + 1) * block_len]);
        block_mix(&x, &mut y, r);
        std::mem::swap(&mut x, &mut y);
    }
    block.copy_from_slice(&x);
}

/// Derives a key using RFC 7914 scrypt under the 32 MiB memory cap.
pub fn scrypt_kdf(password: &[u8], salt: &[u8], params: ScryptParams) -> Result<Vec<u8>, String> {
    validate_params(params)?;
    let r_usize = params.r as usize;
    let p_usize = params.p as usize;
    let block_len = 128 * r_usize;
    let mut blocks = Zeroizing::new(vec![0u8; p_usize * block_len]);
    pbkdf2_hmac_sha256_iter1(password, salt, &mut blocks);
    for chunk in blocks.chunks_exact_mut(block_len) {
        ro_mix(chunk, params.n as usize, r_usize);
    }
    let mut dk = vec![0u8; params.dklen];
    pbkdf2_hmac_sha256_iter1(password, &blocks, &mut dk);
    Ok(dk)
}

/// Computes a `scrypt$n$r$p$<salt_b64>$<dk_b64>` string with explicit parameters.
pub fn hash_password_with_params(
    password: &str,
    salt: &[u8],
    params: ScryptParams,
) -> Result<String, String> {
    let dk = scrypt_kdf(password.as_bytes(), salt, params)?;
    Ok(format!(
        "scrypt${}${}${}${}${}",
        params.n,
        params.r,
        params.p,
        STANDARD.encode(salt),
        STANDARD.encode(dk)
    ))
}

/// Generates a random 16-byte salt and hashes `password` with default scrypt parameters.
pub fn hash_password(password: &str) -> String {
    let mut salt = [0u8; SCRYPT_SALT_BYTES];
    getrandom::fill(&mut salt).expect("OS CSPRNG available for scrypt salt");
    hash_password_with_params(password, &salt, ScryptParams::default())
        .expect("default scrypt parameters are valid")
}

/// Parses `scrypt$n$r$p$<salt_b64>$<dk_b64>`, returning `None` when malformed.
pub fn parse_password_hash(encoded: &str) -> Option<ParsedScryptHash> {
    let mut parts = encoded.split('$');
    let scheme = parts.next()?;
    let n: u32 = parts.next()?.parse().ok()?;
    let r: u32 = parts.next()?.parse().ok()?;
    let p: u32 = parts.next()?.parse().ok()?;
    let salt_b64 = parts.next()?;
    let dk_b64 = parts.next()?;
    if parts.next().is_some() || scheme != "scrypt" {
        return None;
    }
    if n <= 1 || !n.is_power_of_two() || r == 0 || p == 0 {
        return None;
    }
    let salt = STANDARD.decode(salt_b64.as_bytes()).ok()?;
    let dk = STANDARD.decode(dk_b64.as_bytes()).ok()?;
    if dk.is_empty() {
        return None;
    }
    let dklen = dk.len();
    Some(ParsedScryptHash {
        params: ScryptParams { n, r, p, dklen },
        salt,
        dk,
    })
}

/// Returns whether `encoded` can be parsed and derived within verifier limits.
pub fn validate_password_hash(encoded: &str) -> bool {
    let Some(parsed) = parse_password_hash(encoded) else {
        return false;
    };
    validate_params(parsed.params).is_ok()
}

/// Constant-time password verification against a `scrypt$...` hash string.
pub fn verify_password(password: &str, encoded: &str) -> bool {
    let Some(parsed) = parse_password_hash(encoded) else {
        return false;
    };
    let Ok(actual) = scrypt_kdf(password.as_bytes(), &parsed.salt, parsed.params) else {
        return false;
    };
    bool::from(actual.as_slice().ct_eq(parsed.dk.as_slice()))
}

/// Per-process random dummy hash verified on unknown usernames to prevent timing enumeration.
pub(super) fn dummy_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| {
        let mut entropy = [0u8; 32];
        getrandom::fill(&mut entropy).expect("OS CSPRNG available for dummy scrypt input");
        let candidate = Zeroizing::new(hex::encode(entropy));
        entropy.zeroize();
        hash_password(&candidate)
    })
}
