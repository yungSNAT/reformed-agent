module
prelude
public import Init.Data.BitVec.Basic
public import Trusted.MirSemantics

@[expose] public section

namespace Spec

open Trusted.MirAst Trusted.MirSemantics

def u32Val (x : BitVec 32) : Val :=
  .scalar ⟨.i32, false, BitVec.ofNat 128 x.toNat⟩

def u64Val (x : BitVec 64) : Val :=
  .scalar ⟨.i64, false, BitVec.ofNat 128 x.toNat⟩

/-- Mathematical plausible context-window bounds: `[1024, 10_000_000]` tokens. -/
def isPlausibleCtx (tokens : BitVec 64) : Bool :=
  decide (1024 ≤ tokens.toNat) && decide (tokens.toNat ≤ 10000000)

/-- Big-endian IPv4 octets derived by arithmetic division and modulo. -/
def ipv4Octet0 (bits : BitVec 32) : Nat := bits.toNat / 16777216
def ipv4Octet1 (bits : BitVec 32) : Nat := (bits.toNat / 65536) % 256
def ipv4Octet2 (bits : BitVec 32) : Nat := (bits.toNat / 256) % 256
def ipv4Octet3 (bits : BitVec 32) : Nat := bits.toNat % 256

/-- Mathematical local/private IPv4 admission policy over octets:
- loopback `127.0.0.0/8`
- RFC 1918 private `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`
- CGNAT `100.64.0.0/10`, excluding Alibaba Cloud metadata `100.100.100.200`. -/
def isPermittedIpv4 (bits : BitVec 32) : Bool :=
  let a := ipv4Octet0 bits
  let b := ipv4Octet1 bits
  let c := ipv4Octet2 bits
  let d := ipv4Octet3 bits
  (a == 127)
    || (a == 10)
    || (a == 172 && decide (16 ≤ b) && decide (b ≤ 31))
    || (a == 192 && b == 168)
    || (a == 100 && decide (64 ≤ b) && decide (b ≤ 127)
        && !(b == 100 && c == 100 && d == 200))

/-- High 16-bit IPv6 segment `s0` (bits 127..112). -/
def ipv6Seg0 (hi : BitVec 64) : Nat := hi.toNat / 281474976710656

/-- Upper 32 bits of the low 64-bit IPv6 half (segments `s4:s5`). -/
def ipv6LoHi32 (lo : BitVec 64) : Nat := lo.toNat / 4294967296

/-- Lower 32 bits of the low 64-bit IPv6 half (segments `s6:s7`). -/
def ipv6LoLo32 (lo : BitVec 64) : BitVec 32 := BitVec.ofNat 32 (lo.toNat % 4294967296)

/-- Mathematical local IPv6 admission policy over `(hi, lo)`:
- IPv4-mapped `::ffff:a.b.c.d` (`hi == 0` and `s4:s5 == 0x0000_ffff`) delegates to `isPermittedIpv4`
- loopback `::1` (`hi == 0` and `lo == 1`)
- unique-local `fc00::/7` (`0xfc00 ≤ s0 ≤ 0xfdff`), excluding AWS EC2 metadata `fd00:ec2::254`. -/
def isPermittedIpv6 (hi lo : BitVec 64) : Bool :=
  if hi.toNat == 0 && ipv6LoHi32 lo == 0xffff then
    isPermittedIpv4 (ipv6LoLo32 lo)
  else
    let s0 := ipv6Seg0 hi
    let isLoopback := hi.toNat == 0 && lo.toNat == 1
    let isUla := decide (0xfc00 ≤ s0) && decide (s0 ≤ 0xfdff)
    let isAwsMetadata := hi.toNat == 0xfd000ec200000000 && lo.toNat == 0x0254
    isLoopback || (isUla && !isAwsMetadata)

def ipPolicyPost (p : Program) : Prop :=
  (∀ t : BitVec 64,
    Behavior (entryProgForBody p 0) { args := [u64Val t] }
      (.returned ⟨.bool (isPlausibleCtx t), ⟨[]⟩⟩)) ∧
  (∀ b : BitVec 32,
    Behavior (entryProgForBody p 1) { args := [u32Val b] }
      (.returned ⟨.bool (isPermittedIpv4 b), ⟨[]⟩⟩)) ∧
  (∀ hi lo : BitVec 64,
    Behavior (entryProgForBody p 2) { args := [u64Val hi, u64Val lo] }
      (.returned ⟨.bool (isPermittedIpv6 hi lo), ⟨[]⟩⟩)) ∧
  (∀ b : BitVec 32, ipv4Octet0 b = 169 ∧ ipv4Octet1 b = 254 →
    Behavior (entryProgForBody p 1) { args := [u32Val b] } (.returned ⟨.bool false, ⟨[]⟩⟩)) ∧
  Behavior (entryProgForBody p 1) { args := [u32Val (BitVec.ofNat 32 0x646464c8)] }
    (.returned ⟨.bool false, ⟨[]⟩⟩) ∧
  Behavior (entryProgForBody p 1) { args := [u32Val (BitVec.ofNat 32 0)] }
    (.returned ⟨.bool false, ⟨[]⟩⟩) ∧
  (∀ lo : BitVec 64, ipv6LoHi32 lo = 0xffff ∧
      ipv4Octet0 (ipv6LoLo32 lo) = 169 ∧ ipv4Octet1 (ipv6LoLo32 lo) = 254 →
    Behavior (entryProgForBody p 2) { args := [u64Val 0, u64Val lo] }
      (.returned ⟨.bool false, ⟨[]⟩⟩)) ∧
  (∀ hi lo : BitVec 64, 0xfe80 ≤ ipv6Seg0 hi ∧ ipv6Seg0 hi ≤ 0xfebf →
    Behavior (entryProgForBody p 2) { args := [u64Val hi, u64Val lo] }
      (.returned ⟨.bool false, ⟨[]⟩⟩)) ∧
  Behavior (entryProgForBody p 2)
    { args := [u64Val (BitVec.ofNat 64 0xfd000ec200000000), u64Val (BitVec.ofNat 64 0x0254)] }
    (.returned ⟨.bool false, ⟨[]⟩⟩)

def specs : Specs := ⟨fun _ _ => True, ipPolicyPost⟩

end Spec

end
