//! Pure scalar IP and context-length admission rules for local inference probing.
//!
//! Kept free of external dependencies so every predicate can be formally verified
//! directly from MIR with Anneal.

/// Lowest plausible context window accepted from a local server.
pub const MIN_PROBED_CONTEXT_LENGTH: u64 = 1_024;

/// Highest plausible context window accepted from a local server.
pub const MAX_PROBED_CONTEXT_LENGTH: u64 = 10_000_000;

/// Check whether a reported context length sits within plausible bounds.
#[must_use]
pub const fn is_plausible_context_length(tokens: u64) -> bool {
    tokens >= MIN_PROBED_CONTEXT_LENGTH && tokens <= MAX_PROBED_CONTEXT_LENGTH
}

/// Return `true` when big-endian IPv4 bits represent a permitted local or
/// private address: loopback (`127.0.0.0/8`), RFC 1918 private (`10.0.0.0/8`,
/// `172.16.0.0/12`, `192.168.0.0/16`) or CGNAT (`100.64.0.0/10`) excluding
/// Alibaba Cloud instance metadata (`100.100.100.200`).
///
/// Rejects link-local (`169.254.0.0/16`, including cloud IMDS), unspecified
/// (`0.0.0.0`), broadcast, multicast and public addresses.
#[must_use]
pub const fn is_permitted_local_ipv4_bits(bits: u32) -> bool {
    let is_loopback = (bits & 0xff00_0000) == 0x7f00_0000;
    let is_rfc1918_10 = (bits & 0xff00_0000) == 0x0a00_0000;
    let is_rfc1918_172 = (bits & 0xfff0_0000) == 0xac10_0000;
    let is_rfc1918_192 = (bits & 0xffff_0000) == 0xc0a8_0000;
    let is_cgnat = (bits & 0xffc0_0000) == 0x6440_0000;
    let is_alibaba_metadata = bits == 0x6464_64c8;
    is_loopback
        || is_rfc1918_10
        || is_rfc1918_172
        || is_rfc1918_192
        || (is_cgnat && !is_alibaba_metadata)
}

/// Return `true` when big-endian IPv6 halves `(hi, lo)` represent a permitted
/// local address: loopback (`::1`), unique-local (`fc00::/7`) excluding AWS EC2
/// IPv6 metadata (`fd00:ec2::254`), or an IPv4-mapped address (`::ffff:a.b.c.d`)
/// whose mapped IPv4 address satisfies [`is_permitted_local_ipv4_bits`].
#[must_use]
pub const fn is_permitted_local_ipv6_halves(hi: u64, lo: u64) -> bool {
    let is_v4_mapped = hi == 0 && (lo & 0xffff_ffff_0000_0000) == 0x0000_ffff_0000_0000;
    if is_v4_mapped {
        return is_permitted_local_ipv4_bits(lo as u32);
    }
    let is_loopback = hi == 0 && lo == 1;
    let is_ula = (hi & 0xfe00_0000_0000_0000) == 0xfc00_0000_0000_0000;
    let is_aws_metadata = hi == 0xfd00_0ec2_0000_0000 && lo == 0x0254;
    is_loopback || (is_ula && !is_aws_metadata)
}
