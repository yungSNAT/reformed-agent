module
prelude
import Init.Data.BitVec.Lemmas
import Init.Data.Nat.Lemmas
import Init.Omega
import Spec
public import Expected
import Anneal.InitLemmas
import Anneal.MirWp
import Anneal.MirWp.Scalars
import Anneal.NatBitwise

namespace Proof

open Trusted.MirAst Trusted.MirSemantics Anneal.InitLemmas Anneal.MirWp

/-! ## Multi-Frame Profile v1 Execution Harness -/

private inductive ExecProg (p : Program) : State → TerminalOut → Prop where
  | done {s : State} {out : TerminalOut} :
      evalStep p 0 s = .done out → ExecProg p s out
  | step {s s' : State} {out : TerminalOut} :
      evalStep p 0 s = .step s' → ExecProg p s' out → ExecProg p s out

private theorem execProg_to_execState {p : Program} {s : State} {out : TerminalOut}
    (h : ExecProg p s out) : ∃ fuel, execState p fuel s (fun o => o = out) := by
  induction h with
  | done hD => exact ⟨1, stepV1_exec_done hD rfl⟩
  | step hS _ ih =>
    let ⟨fuel, hF⟩ := ih
    exact ⟨fuel + 1, stepV1_exec_step hS hF⟩

private theorem wellFormed_and_behavior_of_execProg {p : Program} {q : Query}
    {s₀ : State} {out : TerminalOut}
    (hInit : initState p q = .ok s₀)
    (hExec : ExecProg p s₀ out) :
    WellFormed p q ∧ Behavior p q out := by
  let ⟨fuel, hState⟩ := execProg_to_execState hExec
  have hProg : execProg p fuel q (fun o => o = out) := by
    unfold execProg; rw [hInit]; exact hState
  have h := spec_and_behavior_of_wp_eq (wpProg_of_execProg hProg)
  exact ⟨h.1, h.2.1⟩

private def mkFrame (defId blockIdx stmtIdx : Nat) (locals : List LocalSlot)
    (retDst? : Option Place := none) (retTarget? : Option BasicBlockId := none) : FrameState :=
  { defId, blockIdx, stmtIdx, locals, retDst?, retTarget? }

private noncomputable def mkStackState (frames : List FrameState) : State :=
  { frames, callerMem := ⟨[]⟩, mem := entryMemory }

/-! ## Scalar Bit-Vector, Mask and Cast Lemmas -/

private theorem ofNat128_toNat_u32 (x : BitVec 32) :
    (BitVec.ofNat 128 x.toNat).toNat = x.toNat :=
  Nat.mod_eq_of_lt (Nat.lt_trans x.isLt (by decide))

private theorem ofNat128_toNat_u64 (x : BitVec 64) :
    (BitVec.ofNat 128 x.toNat).toNat = x.toNat :=
  Nat.mod_eq_of_lt (Nat.lt_trans x.isLt (by decide))

private theorem u32_trunc (x : BitVec 32) :
    truncateBits .i32 (BitVec.ofNat 128 x.toNat) = BitVec.ofNat 128 x.toNat :=
  truncateBits_of_toNat_lt (by rw [ofNat128_toNat_u32]; exact x.isLt)

private theorem u64_trunc (x : BitVec 64) :
    truncateBits .i64 (BitVec.ofNat 128 x.toNat) = BitVec.ofNat 128 x.toNat :=
  truncateBits_of_toNat_lt (by rw [ofNat128_toNat_u64]; exact x.isLt)

private theorem u32_checkVal (x : BitVec 32) :
    checkVal (Spec.u32Val x) (.int .i32 false) = true :=
  checkVal_int_iff.mpr ⟨BitVec.ofNat 128 x.toNat, rfl, u32_trunc x⟩

private theorem u64_checkVal (x : BitVec 64) :
    checkVal (Spec.u64Val x) (.int .i64 false) = true :=
  checkVal_int_iff.mpr ⟨BitVec.ofNat 128 x.toNat, rfl, u64_trunc x⟩

private theorem scalar_u32_of_checkVal (v : Val)
    (h : checkVal v (.int .i32 false) = true) :
    ∃ x : BitVec 32, v = Spec.u32Val x := by
  obtain ⟨bits, hEq, htrunc⟩ := checkVal_int_iff.mp h
  have hToNat : bits.toNat = Nat.mod bits.toNat (intWidthModulus .i32) := by
    rw [← toNat_truncateBits .i32 bits, htrunc]
  have hlt : bits.toNat < 4294967296 := by
    rw [hToNat]; exact Nat.mod_lt _ (by decide)
  refine ⟨BitVec.ofNat 32 bits.toNat, ?_⟩
  rw [hEq]; unfold Spec.u32Val; congr 1; congr 1
  apply bitVec_eq_of_toNat_eq
  have h32 : (BitVec.ofNat 32 bits.toNat).toNat = bits.toNat := Nat.mod_eq_of_lt hlt
  rw [h32]
  exact (Nat.mod_eq_of_lt (Nat.lt_trans hlt (show 4294967296 < Nat.pow 2 128 by decide))).symm

private theorem scalar_u64_of_checkVal (v : Val)
    (h : checkVal v (.int .i64 false) = true) :
    ∃ x : BitVec 64, v = Spec.u64Val x := by
  obtain ⟨bits, hEq, htrunc⟩ := checkVal_int_iff.mp h
  have hToNat : bits.toNat = Nat.mod bits.toNat (intWidthModulus .i64) := by
    rw [← toNat_truncateBits .i64 bits, htrunc]
  have hlt : bits.toNat < 18446744073709551616 := by
    rw [hToNat]; exact Nat.mod_lt _ (by decide)
  refine ⟨BitVec.ofNat 64 bits.toNat, ?_⟩
  rw [hEq]; unfold Spec.u64Val; congr 1; congr 1
  apply bitVec_eq_of_toNat_eq
  have h64 : (BitVec.ofNat 64 bits.toNat).toNat = bits.toNat := Nat.mod_eq_of_lt hlt
  rw [h64]
  exact (Nat.mod_eq_of_lt (Nat.lt_trans hlt (show 18446744073709551616 < Nat.pow 2 128 by decide))).symm

private theorem decodeScalar_u32Val (x : BitVec 32) :
    decodeScalar ⟨.i32, false, BitVec.ofNat 128 x.toNat⟩ = Int.ofNat x.toNat := by
  rw [decodeScalar_unsigned_of_lt (by rw [ofNat128_toNat_u32]; exact x.isLt), ofNat128_toNat_u32]

private theorem decodeScalar_u64Val (x : BitVec 64) :
    decodeScalar ⟨.i64, false, BitVec.ofNat 128 x.toNat⟩ = Int.ofNat x.toNat := by
  rw [decodeScalar_unsigned_of_lt (by rw [ofNat128_toNat_u64]; exact x.isLt), ofNat128_toNat_u64]

private theorem decodeScalar_u32_const (c : Nat) (hc : c < 4294967296) :
    decodeScalar ⟨.i32, false, BitVec.ofNat 128 c⟩ = Int.ofNat c := by
  have h128 : (BitVec.ofNat 128 c).toNat = c :=
    Nat.mod_eq_of_lt (Nat.lt_trans hc (by decide))
  rw [decodeScalar_unsigned_of_lt (by rw [h128]; exact hc), h128]

private theorem decodeScalar_u64_const (c : Nat) (hc : c < 18446744073709551616) :
    decodeScalar ⟨.i64, false, BitVec.ofNat 128 c⟩ = Int.ofNat c := by
  have h128 : (BitVec.ofNat 128 c).toNat = c :=
    Nat.mod_eq_of_lt (Nat.lt_trans hc (by decide))
  rw [decodeScalar_unsigned_of_lt (by rw [h128]; exact hc), h128]

private theorem evalBinOp_u64_ge (x : BitVec 64) (c : Nat) (hc : c < 18446744073709551616) :
    evalBinOp .ge (Spec.u64Val x) (.scalar ⟨.i64, false, BitVec.ofNat 128 c⟩) =
      .ok (.bool (decide (c ≤ x.toNat))) := by
  unfold Spec.u64Val
  rw [(evalBinOp_cmp_eq .i64 false (BitVec.ofNat 128 x.toNat) (BitVec.ofNat 128 c)).2.2.2.2.2,
      decodeScalar_u64Val x, decodeScalar_u64_const c hc]
  congr 1; congr 1
  apply Bool.eq_iff_iff.mpr
  simp only [decide_eq_true_eq]
  change (x.toNat : Int) ≥ (c : Int) ↔ c ≤ x.toNat
  omega

private theorem evalBinOp_u64_le (x : BitVec 64) (c : Nat) (hc : c < 18446744073709551616) :
    evalBinOp .le (Spec.u64Val x) (.scalar ⟨.i64, false, BitVec.ofNat 128 c⟩) =
      .ok (.bool (decide (x.toNat ≤ c))) := by
  unfold Spec.u64Val
  rw [(evalBinOp_cmp_eq .i64 false (BitVec.ofNat 128 x.toNat) (BitVec.ofNat 128 c)).2.2.2.1,
      decodeScalar_u64Val x, decodeScalar_u64_const c hc]
  congr 1; congr 1
  apply Bool.eq_iff_iff.mpr
  simp only [decide_eq_true_eq]
  change (x.toNat : Int) ≤ (c : Int) ↔ x.toNat ≤ c
  omega

private theorem evalBinOp_u32_eq (x : BitVec 32) (c : Nat) (hc : c < 4294967296) :
    evalBinOp .eq (Spec.u32Val x) (.scalar ⟨.i32, false, BitVec.ofNat 128 c⟩) =
      .ok (.bool (x.toNat == c)) := by
  unfold Spec.u32Val
  rw [(evalBinOp_cmp_eq .i32 false (BitVec.ofNat 128 x.toNat) (BitVec.ofNat 128 c)).1,
      decodeScalar_u32Val x, decodeScalar_u32_const c hc]
  congr 1; congr 1
  apply Bool.eq_iff_iff.mpr
  simp only [beq_iff_eq]
  change (x.toNat : Int) = (c : Int) ↔ x.toNat = c
  omega

private theorem evalBinOp_u64_eq (x : BitVec 64) (c : Nat) (hc : c < 18446744073709551616) :
    evalBinOp .eq (Spec.u64Val x) (.scalar ⟨.i64, false, BitVec.ofNat 128 c⟩) =
      .ok (.bool (x.toNat == c)) := by
  unfold Spec.u64Val
  rw [(evalBinOp_cmp_eq .i64 false (BitVec.ofNat 128 x.toNat) (BitVec.ofNat 128 c)).1,
      decodeScalar_u64Val x, decodeScalar_u64_const c hc]
  congr 1; congr 1
  apply Bool.eq_iff_iff.mpr
  simp only [beq_iff_eq]
  change (x.toNat : Int) = (c : Int) ↔ x.toNat = c
  omega

private theorem evalBinOp_u32_bitAnd (x : BitVec 32) (m : Nat) (hm : m < 4294967296) :
    evalBinOp .bitAnd (Spec.u32Val x) (.scalar ⟨.i32, false, BitVec.ofNat 128 m⟩) =
      .ok (Spec.u32Val (BitVec.ofNat 32 (Nat.land x.toNat m))) := by
  unfold Spec.u32Val
  have hx : (BitVec.ofNat 128 x.toNat).toNat < intWidthModulus .i32 := by
    rw [ofNat128_toNat_u32]; exact x.isLt
  have hm128 : (BitVec.ofNat 128 m).toNat = m :=
    Nat.mod_eq_of_lt (Nat.lt_trans hm (by decide))
  have hmW : (BitVec.ofNat 128 m).toNat < intWidthModulus .i32 := by
    rw [hm128]; exact hm
  rw [evalBinOp_bitAnd_eq .i32 false _ _ hx hmW, ofNat128_toNat_u32, hm128]
  have hLandLt : Nat.land x.toNat m < 4294967296 :=
    Nat.lt_of_le_of_lt (Anneal.NatBitwise.land_le_right x.toNat m) hm
  have hLand128 : (BitVec.ofNat 128 (Nat.land x.toNat m)).toNat = Nat.land x.toNat m :=
    Nat.mod_eq_of_lt (Nat.lt_trans hLandLt (by decide))
  rw [truncateBits_of_toNat_lt (by rw [hLand128]; exact hLandLt)]
  have h32 : (BitVec.ofNat 32 (Nat.land x.toNat m)).toNat = Nat.land x.toNat m :=
    Nat.mod_eq_of_lt hLandLt
  rw [h32]

private theorem evalBinOp_u64_bitAnd (x : BitVec 64) (m : Nat) (hm : m < 18446744073709551616) :
    evalBinOp .bitAnd (Spec.u64Val x) (.scalar ⟨.i64, false, BitVec.ofNat 128 m⟩) =
      .ok (Spec.u64Val (BitVec.ofNat 64 (Nat.land x.toNat m))) := by
  unfold Spec.u64Val
  have hx : (BitVec.ofNat 128 x.toNat).toNat < intWidthModulus .i64 := by
    rw [ofNat128_toNat_u64]; exact x.isLt
  have hm128 : (BitVec.ofNat 128 m).toNat = m :=
    Nat.mod_eq_of_lt (Nat.lt_trans hm (by decide))
  have hmW : (BitVec.ofNat 128 m).toNat < intWidthModulus .i64 := by
    rw [hm128]; exact hm
  rw [evalBinOp_bitAnd_eq .i64 false _ _ hx hmW, ofNat128_toNat_u64, hm128]
  have hLandLt : Nat.land x.toNat m < 18446744073709551616 :=
    Nat.lt_of_le_of_lt (Anneal.NatBitwise.land_le_right x.toNat m) hm
  have hLand128 : (BitVec.ofNat 128 (Nat.land x.toNat m)).toNat = Nat.land x.toNat m :=
    Nat.mod_eq_of_lt (Nat.lt_trans hLandLt (by decide))
  rw [truncateBits_of_toNat_lt (by rw [hLand128]; exact hLandLt)]
  have h64 : (BitVec.ofNat 64 (Nat.land x.toNat m)).toNat = Nat.land x.toNat m :=
    Nat.mod_eq_of_lt hLandLt
  rw [h64]

private theorem evalUnOp_bool_not (a : Bool) :
    evalUnOp .not (.bool a) = .ok (.bool (!a)) := by
  cases a <;> rfl

private theorem evalCast_u64_to_u32 (lo : BitVec 64) :
    evalIntToIntCast (Spec.u64Val lo) (.int .i32 false) =
      .ok (Spec.u32Val (Spec.ipv6LoLo32 lo)) := by
  unfold Spec.u64Val Spec.u32Val Spec.ipv6LoLo32
  rw [evalIntToIntCast_unsigned .i64 .i32 false (BitVec.ofNat 128 lo.toNat),
      ofNat128_toNat_u64 lo]
  have hMod : lo.toNat % 4294967296 < 4294967296 := Nat.mod_lt _ (by decide)
  have h32 : (BitVec.ofNat 32 (lo.toNat % 4294967296)).toNat = lo.toNat % 4294967296 :=
    Nat.mod_eq_of_lt hMod
  have hLo : lo.toNat % 18446744073709551616 = lo.toNat := Nat.mod_eq_of_lt lo.isLt
  change Except.ok (Val.scalar ⟨.i32, false,
      BitVec.ofNat 128 ((lo.toNat % 18446744073709551616) % 4294967296)⟩) =
    Except.ok (Val.scalar ⟨.i32, false, BitVec.ofNat 128 (BitVec.ofNat 32 (lo.toNat % 4294967296)).toNat⟩)
  rw [hLo, h32]

/-! ## High-Mask Bitwise-to-Arithmetic Bridge -/

private theorem two_pow_eq_two_mul_pred (n : Nat) (hn : 1 ≤ n) :
    2 ^ n = 2 * 2 ^ (n - 1) := by
  cases n with
  | zero => omega
  | succ m =>
    change 2 ^ (m + 1) = 2 * 2 ^ m
    rw [Nat.pow_succ, Nat.mul_comm]

private theorem nat_div_pow_sub_pow_of_lt {w k i : Nat} (hi : i < k) (hkw : k ≤ w) :
    (2 ^ w - 2 ^ k) / 2 ^ i % 2 = 0 := by
  have hpow1 : 2 ^ w = 2 ^ (w - i) * 2 ^ i := by
    rw [← Nat.pow_add, Nat.sub_add_cancel (Nat.le_trans (Nat.le_of_lt hi) hkw)]
  have hpow2 : 2 ^ k = 2 ^ (k - i) * 2 ^ i := by
    rw [← Nat.pow_add, Nat.sub_add_cancel (Nat.le_of_lt hi)]
  have hsub : 2 ^ w - 2 ^ k = (2 ^ (w - i) - 2 ^ (k - i)) * 2 ^ i := by
    rw [Nat.sub_mul, ← hpow1, ← hpow2]
  rw [hsub, Nat.mul_div_cancel _ (Nat.pow_pos (by decide))]
  have he1 : 2 ^ (k - i) = 2 * 2 ^ (k - i - 1) := two_pow_eq_two_mul_pred (k - i) (by omega)
  have he2 : 2 ^ (w - i) = 2 * 2 ^ (w - i - 1) := two_pow_eq_two_mul_pred (w - i) (by omega)
  rw [he1, he2, ← Nat.mul_sub]
  exact Nat.mul_mod_right 2 _

private theorem nat_div_pow_sub_pow_of_ge {w k i : Nat} (hki : k ≤ i) (hiw : i < w) :
    (2 ^ w - 2 ^ k) / 2 ^ i % 2 = 1 := by
  have hpowW : 2 ^ w = 2 ^ (w - i) * 2 ^ i := by
    rw [← Nat.pow_add, Nat.sub_add_cancel (Nat.le_of_lt hiw)]
  have hposI : 0 < 2 ^ i := Nat.pow_pos (by decide)
  have hle : 2 ^ k ≤ 2 ^ i := Nat.pow_le_pow_right (by decide) hki
  have hposK : 0 < 2 ^ k := Nat.pow_pos (by decide)
  have hsplit : 2 ^ w - 2 ^ k = (2 ^ (w - i) - 1) * 2 ^ i + (2 ^ i - 2 ^ k) := by
    rw [Nat.sub_mul, Nat.one_mul, ← hpowW]
    have hge : 2 ^ i ≤ 2 ^ w := Nat.pow_le_pow_right (by decide) (Nat.le_of_lt hiw)
    omega
  have hrem : 2 ^ i - 2 ^ k < 2 ^ i := by omega
  rw [hsplit, Nat.add_comm, Nat.add_mul_div_right _ _ hposI, Nat.div_eq_of_lt hrem, Nat.zero_add]
  have he : 2 ^ (w - i) = 2 * 2 ^ (w - i - 1) := two_pow_eq_two_mul_pred (w - i) (by omega)
  have hq : 2 ^ (w - i) - 1 = 2 * (2 ^ (w - i - 1) - 1) + 1 := by
    have hp : 1 ≤ 2 ^ (w - i - 1) := Nat.pow_pos (by decide)
    omega
  rw [hq]
  omega

private theorem nat_land_high_mask (x w k : Nat) (hx : x < 2 ^ w) (hkw : k ≤ w) :
    Nat.land x (2 ^ w - 2 ^ k) = (x / 2 ^ k) * 2 ^ k := by
  apply Anneal.NatBitwise.eq_of_testBit_eq
  intro i
  rw [Anneal.NatBitwise.testBit_land]
  cases Nat.lt_or_ge i k with
  | inl hik =>
    have hm : Nat.testBit (2 ^ w - 2 ^ k) i = false := by
      rw [Anneal.NatBitwise.testBit_eq]
      change decide ((2 ^ w - 2 ^ k) / 2 ^ i % 2 = 1) = false
      rw [nat_div_pow_sub_pow_of_lt hik hkw]; rfl
    have hr : Nat.testBit ((x / 2 ^ k) * 2 ^ k) i = false := by
      rw [Anneal.NatBitwise.testBit_eq]
      change decide (((x / 2 ^ k) * 2 ^ k) / 2 ^ i % 2 = 1) = false
      have hpow : 2 ^ k = 2 ^ (k - i) * 2 ^ i := by
        rw [← Nat.pow_add, Nat.sub_add_cancel (Nat.le_of_lt hik)]
      have hdiv : ((x / 2 ^ k) * 2 ^ k) / 2 ^ i = (x / 2 ^ k) * 2 ^ (k - i) := by
        rw [hpow, ← Nat.mul_assoc, Nat.mul_div_cancel _ (Nat.pow_pos (by decide))]
      rw [hdiv]
      have he : 2 ^ (k - i) = 2 * 2 ^ (k - i - 1) := two_pow_eq_two_mul_pred (k - i) (by omega)
      rw [he]
      have hmul : (x / 2 ^ k) * (2 * 2 ^ (k - i - 1)) = 2 * ((x / 2 ^ k) * 2 ^ (k - i - 1)) := by
        rw [← Nat.mul_assoc, Nat.mul_comm (x / 2 ^ k) 2, Nat.mul_assoc]
      rw [hmul, Nat.mul_mod_right]; rfl
    rw [hm, hr, Bool.and_false]
  | inr hki =>
    cases Nat.lt_or_ge i w with
    | inl hiw =>
      have hm : Nat.testBit (2 ^ w - 2 ^ k) i = true := by
        rw [Anneal.NatBitwise.testBit_eq]
        change decide ((2 ^ w - 2 ^ k) / 2 ^ i % 2 = 1) = true
        rw [nat_div_pow_sub_pow_of_ge hki hiw]; rfl
      have hr : Nat.testBit ((x / 2 ^ k) * 2 ^ k) i = Nat.testBit x i := by
        rw [Anneal.NatBitwise.testBit_eq, Anneal.NatBitwise.testBit_eq]
        change decide (((x / 2 ^ k) * 2 ^ k) / 2 ^ i % 2 = 1) = decide (x / 2 ^ i % 2 = 1)
        have hpow : 2 ^ i = 2 ^ k * 2 ^ (i - k) := by
          rw [← Nat.pow_add, Nat.add_sub_of_le hki]
        rw [hpow, ← Nat.div_div_eq_div_mul, ← Nat.div_div_eq_div_mul,
            Nat.mul_div_cancel _ (Nat.pow_pos (by decide))]
      rw [hm, hr, Bool.and_true]
    | inr hwi =>
      have hlt : x < 2 ^ i := Nat.lt_of_lt_of_le hx (Nat.pow_le_pow_right (by decide) hwi)
      have hx0 : Nat.testBit x i = false := Anneal.NatBitwise.testBit_eq_false_of_lt hlt
      have hr0 : Nat.testBit ((x / 2 ^ k) * 2 ^ k) i = false := by
        apply Anneal.NatBitwise.testBit_eq_false_of_lt
        exact Nat.lt_of_le_of_lt (Nat.div_mul_le_self x (2 ^ k)) hlt
      rw [hx0, hr0, Bool.false_and]

private theorem ipv4_mask_eq_spec (b : BitVec 32) :
    ((Nat.land b.toNat 4278190080 == 2130706432)
      || (Nat.land b.toNat 4278190080 == 167772160)
      || (Nat.land b.toNat 4293918720 == 2886729728)
      || (Nat.land b.toNat 4294901760 == 3232235520)
      || ((Nat.land b.toNat 4290772992 == 1681915904) && !(b.toNat == 1684301000))) =
      Spec.isPermittedIpv4 b := by
  have hb : b.toNat < 2 ^ 32 := b.isLt
  have h24 : Nat.land b.toNat 4278190080 = (b.toNat / 16777216) * 16777216 :=
    nat_land_high_mask b.toNat 32 24 hb (by decide)
  have h20 : Nat.land b.toNat 4293918720 = (b.toNat / 1048576) * 1048576 :=
    nat_land_high_mask b.toNat 32 20 hb (by decide)
  have h16 : Nat.land b.toNat 4294901760 = (b.toNat / 65536) * 65536 :=
    nat_land_high_mask b.toNat 32 16 hb (by decide)
  have h22 : Nat.land b.toNat 4290772992 = (b.toNat / 4194304) * 4194304 :=
    nat_land_high_mask b.toNat 32 22 hb (by decide)
  rw [h24, h20, h16, h22]
  unfold Spec.isPermittedIpv4 Spec.ipv4Octet0 Spec.ipv4Octet1 Spec.ipv4Octet2 Spec.ipv4Octet3
  have e1 : ((b.toNat / 16777216) * 16777216 == 2130706432) = (b.toNat / 16777216 == 127) := by
    apply Bool.eq_iff_iff.mpr; simp only [beq_iff_eq]; omega
  have e2 : ((b.toNat / 16777216) * 16777216 == 167772160) = (b.toNat / 16777216 == 10) := by
    apply Bool.eq_iff_iff.mpr; simp only [beq_iff_eq]; omega
  have e3 : ((b.toNat / 1048576) * 1048576 == 2886729728) =
      (b.toNat / 16777216 == 172 && decide (16 ≤ (b.toNat / 65536) % 256) &&
        decide ((b.toNat / 65536) % 256 ≤ 31)) := by
    apply Bool.eq_iff_iff.mpr
    simp only [Bool.and_eq_true, beq_iff_eq, decide_eq_true_eq]
    omega
  have e4 : ((b.toNat / 65536) * 65536 == 3232235520) =
      (b.toNat / 16777216 == 192 && (b.toNat / 65536) % 256 == 168) := by
    apply Bool.eq_iff_iff.mpr
    simp only [Bool.and_eq_true, beq_iff_eq]
    omega
  have e5 : ((b.toNat / 4194304) * 4194304 == 1681915904 && !(b.toNat == 1684301000)) =
      (b.toNat / 16777216 == 100 && decide (64 ≤ (b.toNat / 65536) % 256) &&
        decide ((b.toNat / 65536) % 256 ≤ 127) &&
        !((b.toNat / 65536) % 256 == 100 && (b.toNat / 256) % 256 == 100 &&
          b.toNat % 256 == 200)) := by
    apply Bool.eq_iff_iff.mpr
    simp only [Bool.and_eq_true, Bool.not_eq_true', beq_eq_false_iff_ne, beq_iff_eq,
      decide_eq_true_eq, Bool.and_eq_false_iff]
    omega
  rw [e1, e2, e3, e4, e5]

private theorem ipv6_v4mapped_mask_eq (lo : BitVec 64) :
    (Nat.land lo.toNat 18446744069414584320 == 281470681743360) =
      (Spec.ipv6LoHi32 lo == 0xffff) := by
  have h32 : Nat.land lo.toNat 18446744069414584320 = (lo.toNat / 4294967296) * 4294967296 :=
    nat_land_high_mask lo.toNat 64 32 lo.isLt (by decide)
  rw [h32]
  unfold Spec.ipv6LoHi32
  apply Bool.eq_iff_iff.mpr
  simp only [beq_iff_eq]
  omega

private theorem ipv6_ula_mask_eq (hi : BitVec 64) :
    (Nat.land hi.toNat 18302628885633695744 == 18158513697557839872) =
      (decide (0xfc00 ≤ Spec.ipv6Seg0 hi) && decide (Spec.ipv6Seg0 hi ≤ 0xfdff)) := by
  have h57 : Nat.land hi.toNat 18302628885633695744 =
      (hi.toNat / 144115188075855872) * 144115188075855872 :=
    nat_land_high_mask hi.toNat 64 57 hi.isLt (by decide)
  rw [h57]
  unfold Spec.ipv6Seg0
  apply Bool.eq_iff_iff.mpr
  simp only [Bool.and_eq_true, beq_iff_eq, decide_eq_true_eq]
  omega

/-! ## Generic Profile v1 Step Lemmas (Zero-`evalStep`-Unfolding, Arbitrary Caller Stack) -/

private theorem evalRvalue_binaryOp_ok {bodyLocals : List MirTy}
    {l l1 l2 : List LocalSlot} {m m1 m2 : MemoryState} {ty : MirTy}
    {op : BinOp} {lhs rhs : Operand} {v1 v2 v : Val}
    (h1 : evalPrimitiveOperand bodyLocals l m lhs = .ok (v1, l1, m1))
    (h2 : evalPrimitiveOperand bodyLocals l1 m1 rhs = .ok (v2, l2, m2))
    (hOp : evalBinOp op v1 v2 = .ok v) :
    evalRvalue bodyLocals l m ty (.binaryOp op lhs rhs) = .ok (v, l2, m2) := by
  unfold evalRvalue; dsimp only; rw [h1]; dsimp only; rw [h2]; dsimp only; rw [hOp]

private theorem evalRvalue_unaryOp_ok {bodyLocals : List MirTy}
    {l l1 : List LocalSlot} {m m1 : MemoryState} {ty : MirTy}
    {op : UnOp} {opnd : Operand} {v1 v : Val}
    (h1 : evalPrimitiveOperand bodyLocals l m opnd = .ok (v1, l1, m1))
    (hOp : evalUnOp op v1 = .ok v) :
    evalRvalue bodyLocals l m ty (.unaryOp op opnd) = .ok (v, l1, m1) := by
  unfold evalRvalue; dsimp only; rw [h1]; dsimp only; rw [hOp]

private theorem evalRvalue_cast_ok {bodyLocals : List MirTy}
    {l l1 : List LocalSlot} {m m1 : MemoryState} {ty srcTy castTy : MirTy}
    {opnd : Operand} {v1 v : Val}
    (h1 : evalOperandToSlot bodyLocals l m isIntLikeTy opnd = .ok (srcTy, some v1, l1, m1))
    (hInt : isIntLikeTy srcTy = true)
    (hCast : evalIntToIntCast v1 castTy = .ok v) :
    evalRvalue bodyLocals l m ty (.cast .intToInt opnd castTy) = .ok (v, l1, m1) := by
  unfold evalRvalue; dsimp only; rw [h1]; dsimp only; rw [hInt]
  simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  rw [hCast]

private theorem step_storageLive {p : Program} {defId b i loc : Nat} {body : Body} {bb : BasicBlock}
    {l l' : List LocalSlot} {callers : List FrameState}
    {retDst? : Option Place} {retTarget? : Option BasicBlockId}
    {localTy : MirTy} {old : LocalSlot}
    (hBody : Trusted.MirSemantics.getElem? p.bodies defId = some body)
    (hBB : Trusted.MirSemantics.getElem? body.basicBlocks b = some bb)
    (hStmt : Trusted.MirSemantics.getElem? bb.statements i = some (.storageLive loc))
    (hTy : Trusted.MirSemantics.getElem? body.locals loc = some localTy)
    (hOld : Trusted.MirSemantics.getElem? l loc = some old)
    (hSet : Trusted.MirSemantics.setElem? l loc (liveUninitSlot localTy) = some l')
    (hDealloc : deallocateLocal entryMemory old = .ok entryMemory) :
    evalStep p 0 (mkStackState (mkFrame defId b i l retDst? retTarget? :: callers)) =
      .step (mkStackState (mkFrame defId b (i + 1) l' retDst? retTarget? :: callers)) := by
  unfold evalStep activeFrameBody mkStackState mkFrame; dsimp only
  rw [hBody]; dsimp only; rw [hBB]; dsimp only; rw [hStmt]
  dsimp only [evalStatement, attachCallers]
  rw [hTy]; dsimp only; rw [hOld]; dsimp only; rw [hSet]; dsimp only; rw [hDealloc]
  cases callers <;> rfl

private theorem step_storageDead {p : Program} {defId b i loc : Nat} {body : Body} {bb : BasicBlock}
    {l l' : List LocalSlot} {callers : List FrameState}
    {retDst? : Option Place} {retTarget? : Option BasicBlockId}
    {old : LocalSlot}
    (hBody : Trusted.MirSemantics.getElem? p.bodies defId = some body)
    (hBB : Trusted.MirSemantics.getElem? body.basicBlocks b = some bb)
    (hStmt : Trusted.MirSemantics.getElem? bb.statements i = some (.storageDead loc))
    (hNz : Nat.beq loc 0 = false)
    (hOld : Trusted.MirSemantics.getElem? l loc = some old)
    (hSet : Trusted.MirSemantics.setElem? l loc .dead = some l')
    (hDealloc : deallocateLocal entryMemory old = .ok entryMemory) :
    evalStep p 0 (mkStackState (mkFrame defId b i l retDst? retTarget? :: callers)) =
      .step (mkStackState (mkFrame defId b (i + 1) l' retDst? retTarget? :: callers)) := by
  unfold evalStep activeFrameBody mkStackState mkFrame; dsimp only
  rw [hBody]; dsimp only; rw [hBB]; dsimp only; rw [hStmt]
  dsimp only [evalStatement, attachCallers]
  rw [hNz]; simp only [Bool.false_eq_true, ↓reduceIte]
  rw [hOld]; dsimp only; rw [hSet]; dsimp only; rw [hDealloc]
  cases callers <;> rfl

private theorem step_assign_imm {p : Program} {defId b i : Nat} {body : Body} {bb : BasicBlock}
    {l l1 l2 : List LocalSlot} {callers : List FrameState}
    {retDst? : Option Place} {retTarget? : Option BasicBlockId}
    {dst : Place} {rv : Rvalue} {dstTy : MirTy} {v : Val} {old : Option Val}
    (hBody : Trusted.MirSemantics.getElem? p.bodies defId = some body)
    (hBB : Trusted.MirSemantics.getElem? body.basicBlocks b = some bb)
    (hStmt : Trusted.MirSemantics.getElem? bb.statements i = some (.assign dst rv))
    (hProj : dst.projection.isEmpty = true)
    (hDstTy : Trusted.MirSemantics.getElem? body.locals dst.localId = some dstTy)
    (hRval : evalRvalue body.locals l entryMemory dstTy rv = .ok (v, l1, entryMemory))
    (hChk : checkVal v dstTy = true)
    (hOld : Trusted.MirSemantics.getElem? l1 dst.localId = some (.immediate old))
    (hSet : Trusted.MirSemantics.setElem? l1 dst.localId (.immediate (some v)) = some l2) :
    evalStep p 0 (mkStackState (mkFrame defId b i l retDst? retTarget? :: callers)) =
      .step (mkStackState (mkFrame defId b (i + 1) l2 retDst? retTarget? :: callers)) := by
  unfold evalStep activeFrameBody mkStackState mkFrame; dsimp only
  rw [hBody]; dsimp only; rw [hBB]; dsimp only; rw [hStmt]
  dsimp only [evalStatement, attachCallers]
  rw [hProj]; simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  rw [hDstTy]; dsimp only; rw [hRval]
  dsimp only [writePlace]
  rw [hChk]; simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  rw [hOld]; dsimp only; rw [hSet]
  cases callers <;> rfl

private theorem step_call_single_move {p : Program} {defId callee b i : Nat}
    {body calleeBody : Body} {bb : BasicBlock}
    {l l' : List LocalSlot} {callers : List FrameState}
    {retDst? : Option Place} {retTarget? : Option BasicBlockId}
    {argPlace : Place} {dst : Place} {target : Option BasicBlockId} {unwind : UnwindAction}
    {argVal : Val} {oldDst : Option Val}
    (hBody : Trusted.MirSemantics.getElem? p.bodies defId = some body)
    (hBB : Trusted.MirSemantics.getElem? body.basicBlocks b = some bb)
    (hStmt : Trusted.MirSemantics.getElem? bb.statements i = none)
    (hLen : Nat.beq i bb.statements.length = true)
    (hTerm : bb.terminator = .call callee [.move argPlace] dst target unwind)
    (hCallee : Trusted.MirSemantics.getElem? p.bodies callee = some calleeBody)
    (hAdm : (!callTargetAdmitted body bb calleeBody [.move argPlace] dst target unwind ||
        calleeBody.isExternal ||
        calleeBody.basicBlocks.isEmpty ||
        !storageAnnotationsInBounds calleeBody ||
        !discriminantTypesValid calleeBody ||
        !castTypesValid calleeBody ||
        !assignTypesValid calleeBody ||
        !calleeBody.locals.all isSupportedScalarOrUnitTy) = false)
    (hEvalArgs : evalCallArgs body.locals l entryMemory true
        [.move argPlace] ((calleeBody.locals.drop 1).take calleeBody.argumentCount) =
      .ok ([argVal], l', entryMemory))
    (hDst : Trusted.MirSemantics.getElem? l' dst.localId = some (.immediate oldDst)) :
    evalStep p 0 (mkStackState (mkFrame defId b i l retDst? retTarget? :: callers)) =
      .step (mkStackState
        (mkFrame callee 0 0 (initLocalsLoop calleeBody [argVal] 0 calleeBody.locals) (some dst) target ::
          mkFrame defId b i l' retDst? retTarget? :: callers)) := by
  unfold evalStep activeFrameBody mkStackState mkFrame; dsimp only
  rw [hBody]; dsimp only; rw [hBB]; dsimp only; rw [hStmt]; dsimp only
  rw [hLen]; simp only [↓reduceIte]
  rw [hTerm]; dsimp only; rw [hCallee]; dsimp only
  unfold evalCallTerminator; dsimp only [List.any]
  rw [hAdm]; simp only [Bool.false_eq_true, Bool.true_or, ↓reduceIte]
  rw [hEvalArgs]; dsimp only; rw [hDst]

private theorem step_goto {p : Program} {defId b i target : Nat} {body : Body} {bb : BasicBlock}
    {l : List LocalSlot} {callers : List FrameState}
    {retDst? : Option Place} {retTarget? : Option BasicBlockId}
    (hBody : Trusted.MirSemantics.getElem? p.bodies defId = some body)
    (hBB : Trusted.MirSemantics.getElem? body.basicBlocks b = some bb)
    (hStmt : Trusted.MirSemantics.getElem? bb.statements i = none)
    (hLen : Nat.beq i bb.statements.length = true)
    (hTerm : bb.terminator = .goto target) :
    evalStep p 0 (mkStackState (mkFrame defId b i l retDst? retTarget? :: callers)) =
      .step (mkStackState (mkFrame defId target 0 l retDst? retTarget? :: callers)) := by
  unfold evalStep activeFrameBody mkStackState mkFrame; dsimp only
  rw [hBody]; dsimp only; rw [hBB]; dsimp only; rw [hStmt]; dsimp only
  rw [hLen]; simp only [↓reduceIte]
  rw [hTerm]; dsimp only [evalTerminator]; rw [hTerm]; dsimp only [jumpToBlock, attachCallers]
  cases callers <;> rfl

private theorem step_switchInt_bool {p : Program} {defId b i loc zTgt nzTgt : Nat}
    {body : Body} {bb : BasicBlock} {l l' : List LocalSlot} {callers : List FrameState}
    {retDst? : Option Place} {retTarget? : Option BasicBlockId} {flag : Bool}
    (hBody : Trusted.MirSemantics.getElem? p.bodies defId = some body)
    (hBB : Trusted.MirSemantics.getElem? body.basicBlocks b = some bb)
    (hStmt : Trusted.MirSemantics.getElem? bb.statements i = none)
    (hLen : Nat.beq i bb.statements.length = true)
    (hTerm : bb.terminator = .switchInt (.move ⟨loc, []⟩) (.mk [(BitVec.ofNat 128 0, zTgt)] nzTgt))
    (hEval : evalPrimitiveOperand body.locals l entryMemory (.move ⟨loc, []⟩) = .ok (.bool flag, l', entryMemory)) :
    evalStep p 0 (mkStackState (mkFrame defId b i l retDst? retTarget? :: callers)) =
      .step (mkStackState (mkFrame defId (cond flag nzTgt zTgt) 0 l' retDst? retTarget? :: callers)) := by
  unfold evalStep activeFrameBody mkStackState mkFrame; dsimp only
  rw [hBody]; dsimp only; rw [hBB]; dsimp only; rw [hStmt]; dsimp only
  rw [hLen]; simp only [↓reduceIte]
  rw [hTerm]; dsimp only [evalTerminator]; rw [hTerm]; dsimp only
  rw [hEval]; dsimp only
  cases flag <;> (dsimp only [evalBoolSwitchBranches, jumpToBlock, attachCallers]; cases callers <;> rfl)

/-! ## Body 0: `is_plausible_context_length` -/

private noncomputable abbrev prog0 : Program := entryProgForBody Captured.program 0
private theorem hProg0Body0 : Trusted.MirSemantics.getElem? prog0.bodies 0 = some Captured.body_0 := rfl

private theorem body0_correct (t : BitVec 64) :
    WellFormed prog0 { args := [Spec.u64Val t] } ∧
    Behavior prog0 { args := [Spec.u64Val t] }
      (.returned ⟨.bool (Spec.isPlausibleCtx t), ⟨[]⟩⟩) := by
  have hInit : initState prog0 { args := [Spec.u64Val t] } =
      .ok (mkStackState [mkFrame 0 0 0
        [.immediate none, .immediate (some (Spec.u64Val t)), .dead, .dead, .dead]]) := by
    have hVal : ValidEntryArgs Captured.body_0 [Spec.u64Val t] := by
      unfold ValidEntryArgs; change (checkVal (Spec.u64Val t) (.int .i64 false) && true) = true
      rw [u64_checkVal t]; rfl
    exact initState_entryProgForBody (p := Captured.program) (defId := 0) (body := Captured.body_0)
      rfl rfl hVal
  apply wellFormed_and_behavior_of_execProg hInit
  apply ExecProg.step (step_storageLive hProg0Body0 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg0Body0 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hProg0Body0 rfl rfl rfl rfl rfl (u64_checkVal t) rfl rfl)
  apply ExecProg.step (step_assign_imm hProg0Body0 rfl rfl rfl rfl
    (evalRvalue_binaryOp_ok rfl rfl (evalBinOp_u64_ge t 1024 (by decide))) rfl rfl rfl)
  apply ExecProg.step (step_switchInt_bool hProg0Body0 rfl rfl rfl rfl rfl)
  cases hGe : decide (1024 ≤ t.toNat) with
  | true =>
    apply ExecProg.step (step_storageDead hProg0Body0 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_storageLive hProg0Body0 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_assign_imm hProg0Body0 rfl rfl rfl rfl rfl (u64_checkVal t) rfl rfl)
    apply ExecProg.step (step_assign_imm hProg0Body0 rfl rfl rfl rfl
      (evalRvalue_binaryOp_ok rfl rfl (evalBinOp_u64_le t 10000000 (by decide))) rfl rfl rfl)
    apply ExecProg.step (step_storageDead hProg0Body0 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_goto hProg0Body0 rfl rfl rfl rfl)
    apply ExecProg.step (step_storageDead hProg0Body0 rfl rfl rfl rfl rfl rfl)
    have hSpec : decide (t.toNat ≤ 10000000) = Spec.isPlausibleCtx t := by
      unfold Spec.isPlausibleCtx; rw [hGe]; rfl
    rw [hSpec]
    exact ExecProg.done rfl
  | false =>
    apply ExecProg.step (step_storageDead hProg0Body0 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_assign_imm hProg0Body0 rfl rfl rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_goto hProg0Body0 rfl rfl rfl rfl)
    apply ExecProg.step (step_storageDead hProg0Body0 rfl rfl rfl rfl rfl rfl)
    have hSpec : false = Spec.isPlausibleCtx t := by
      unfold Spec.isPlausibleCtx; rw [hGe]; rfl
    rw [hSpec]
    exact ExecProg.done rfl

/-! ## Body 1: `is_permitted_local_ipv4_bits` (reused for both direct entry and calls from Body 2) -/

private abbrev body1InitLocals (b : BitVec 32) : List LocalSlot :=
  [.immediate none, .immediate (some (Spec.u32Val b)),
   .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead,
   .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead,
   .dead, .dead, .dead]

private abbrev body1FinalLocals (b : BitVec 32) (res : Bool) : List LocalSlot :=
  [.immediate (some (.bool res)), .immediate (some (Spec.u32Val b)),
   .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead,
   .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead,
   .dead, .dead, .dead]

private theorem run_body1_bb9 {p : Program}
    (hBody1 : Trusted.MirSemantics.getElem? p.bodies 1 = some Captured.body_1)
    (b : BitVec 32) (res v2 v5 v8 v11 v14 v17 : Bool) (s19 s20 s21 s22 : LocalSlot)
    (h19 : deallocateLocal entryMemory s19 = .ok entryMemory)
    (h20 : deallocateLocal entryMemory s20 = .ok entryMemory)
    (h21 : deallocateLocal entryMemory s21 = .ok entryMemory)
    (h22 : deallocateLocal entryMemory s22 = .ok entryMemory)
    (callers : List FrameState) (retDst? : Option Place) (retTarget? : Option BasicBlockId)
    {out : TerminalOut}
    (hCont : ExecProg p
      (mkStackState (mkFrame 1 9 10 (body1FinalLocals b res) retDst? retTarget? :: callers))
      out) :
    ExecProg p (mkStackState (mkFrame 1 9 0
      [.immediate (some (.bool res)), .immediate (some (Spec.u32Val b)),
       .immediate (some (.bool v2)), .dead, .dead,
       .immediate (some (.bool v5)), .dead, .dead,
       .immediate (some (.bool v8)), .dead, .dead,
       .immediate (some (.bool v11)), .dead, .dead,
       .immediate (some (.bool v14)), .dead, .dead,
       .immediate (some (.bool v17)), .dead,
       s19, s20, s21, s22, .dead, .dead] retDst? retTarget? :: callers)) out := by
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl h22)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl h21)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl h20)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl h19)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  exact hCont

private theorem run_body1_bb4 {p : Program}
    (hBody1 : Trusted.MirSemantics.getElem? p.bodies 1 = some Captured.body_1)
    (b : BitVec 32) (v2 v5 v8 v11 v14 v17 : Bool) (s19 s20 s21 s22 : LocalSlot)
    (h19 : deallocateLocal entryMemory s19 = .ok entryMemory)
    (h20 : deallocateLocal entryMemory s20 = .ok entryMemory)
    (h21 : deallocateLocal entryMemory s21 = .ok entryMemory)
    (h22 : deallocateLocal entryMemory s22 = .ok entryMemory)
    (callers : List FrameState) (retDst? : Option Place) (retTarget? : Option BasicBlockId)
    {out : TerminalOut}
    (hCont : ExecProg p
      (mkStackState (mkFrame 1 9 10 (body1FinalLocals b true) retDst? retTarget? :: callers))
      out) :
    ExecProg p (mkStackState (mkFrame 1 4 0
      [.immediate none, .immediate (some (Spec.u32Val b)),
       .immediate (some (.bool v2)), .dead, .dead,
       .immediate (some (.bool v5)), .dead, .dead,
       .immediate (some (.bool v8)), .dead, .dead,
       .immediate (some (.bool v11)), .dead, .dead,
       .immediate (some (.bool v14)), .dead, .dead,
       .immediate (some (.bool v17)), .dead,
       s19, s20, s21, s22, .dead, .dead] retDst? retTarget? :: callers)) out := by
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_goto hBody1 rfl rfl rfl rfl)
  exact run_body1_bb9 hBody1 b true v2 v5 v8 v11 v14 v17 s19 s20 s21 s22
    h19 h20 h21 h22 callers retDst? retTarget? hCont

private theorem run_body1_to_return {p : Program}
    (hBody1 : Trusted.MirSemantics.getElem? p.bodies 1 = some Captured.body_1)
    (b : BitVec 32) (callers : List FrameState)
    (retDst? : Option Place) (retTarget? : Option BasicBlockId)
    {out : TerminalOut}
    (hCont : ExecProg p
      (mkStackState (mkFrame 1 9 10 (body1FinalLocals b (Spec.isPermittedIpv4 b)) retDst? retTarget? :: callers))
      out) :
    ExecProg p (mkStackState (mkFrame 1 0 0 (body1InitLocals b) retDst? retTarget? :: callers)) out := by
  have hAnd0 := evalBinOp_u32_bitAnd b 4278190080 (by decide)
  have hAnd1 := evalBinOp_u32_bitAnd b 4293918720 (by decide)
  have hAnd2 := evalBinOp_u32_bitAnd b 4294901760 (by decide)
  have hAnd3 := evalBinOp_u32_bitAnd b 4290772992 (by decide)
  have hEqLoop := evalBinOp_u32_eq (BitVec.ofNat 32 (Nat.land b.toNat 4278190080)) 2130706432 (by decide)
  have hEq10 := evalBinOp_u32_eq (BitVec.ofNat 32 (Nat.land b.toNat 4278190080)) 167772160 (by decide)
  have hEq172 := evalBinOp_u32_eq (BitVec.ofNat 32 (Nat.land b.toNat 4293918720)) 2886729728 (by decide)
  have hEq192 := evalBinOp_u32_eq (BitVec.ofNat 32 (Nat.land b.toNat 4294901760)) 3232235520 (by decide)
  have hEqCg := evalBinOp_u32_eq (BitVec.ofNat 32 (Nat.land b.toNat 4290772992)) 1681915904 (by decide)
  have hEqAli := evalBinOp_u32_eq b 1684301000 (by decide)
  have hTo32_0 : (BitVec.ofNat 32 (Nat.land b.toNat 4278190080)).toNat = Nat.land b.toNat 4278190080 :=
    Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Anneal.NatBitwise.land_le_right _ _) (by decide))
  have hTo32_1 : (BitVec.ofNat 32 (Nat.land b.toNat 4293918720)).toNat = Nat.land b.toNat 4293918720 :=
    Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Anneal.NatBitwise.land_le_right _ _) (by decide))
  have hTo32_2 : (BitVec.ofNat 32 (Nat.land b.toNat 4294901760)).toNat = Nat.land b.toNat 4294901760 :=
    Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Anneal.NatBitwise.land_le_right _ _) (by decide))
  have hTo32_3 : (BitVec.ofNat 32 (Nat.land b.toNat 4290772992)).toNat = Nat.land b.toNat 4290772992 :=
    Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Anneal.NatBitwise.land_le_right _ _) (by decide))
  rw [hTo32_0] at hEqLoop hEq10
  rw [hTo32_1] at hEq172
  rw [hTo32_2] at hEq192
  rw [hTo32_3] at hEqCg
  -- 0..7: is_loopback -> local 2
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl (u32_checkVal b) rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hAnd0) (u32_checkVal _) rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hEqLoop) rfl rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  -- 8..15: is_rfc1918_10 -> local 5
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl (u32_checkVal b) rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hAnd0) (u32_checkVal _) rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hEq10) rfl rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  -- 16..23: is_rfc1918_172 -> local 8
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl (u32_checkVal b) rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hAnd1) (u32_checkVal _) rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hEq172) rfl rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  -- 24..31: is_rfc1918_192 -> local 11
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl (u32_checkVal b) rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hAnd2) (u32_checkVal _) rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hEq192) rfl rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  -- 32..39: is_cgnat -> local 14
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl (u32_checkVal b) rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hAnd3) (u32_checkVal _) rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hEqCg) rfl rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  -- 40..44: is_alibaba_metadata -> local 17
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl (u32_checkVal b) rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hEqAli) rfl rfl rfl)
  apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
  -- 45..46: local 19 := copy _2; switchInt -> bb1 (false) or bb4 (true)
  apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_switchInt_bool hBody1 rfl rfl rfl rfl rfl)
  cases h2 : (Nat.land b.toNat 4278190080 == 2130706432) with
  | true =>
    have hSpec : Spec.isPermittedIpv4 b = true := by rw [← ipv4_mask_eq_spec b, h2]; rfl
    rw [hSpec] at hCont
    exact run_body1_bb4 hBody1 b true _ _ _ _ _ _ _ _ _ rfl rfl rfl rfl callers retDst? retTarget? hCont
  | false =>
    apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_switchInt_bool hBody1 rfl rfl rfl rfl rfl)
    cases h5 : (Nat.land b.toNat 4278190080 == 167772160) with
    | true =>
      have hSpec : Spec.isPermittedIpv4 b = true := by rw [← ipv4_mask_eq_spec b, h2, h5]; rfl
      rw [hSpec] at hCont
      exact run_body1_bb4 hBody1 b false true _ _ _ _ _ _ _ _ rfl rfl rfl rfl callers retDst? retTarget? hCont
    | false =>
      apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
      apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl rfl rfl rfl)
      apply ExecProg.step (step_switchInt_bool hBody1 rfl rfl rfl rfl rfl)
      cases h8 : (Nat.land b.toNat 4293918720 == 2886729728) with
      | true =>
        have hSpec : Spec.isPermittedIpv4 b = true := by rw [← ipv4_mask_eq_spec b, h2, h5, h8]; rfl
        rw [hSpec] at hCont
        exact run_body1_bb4 hBody1 b false false true _ _ _ _ _ _ _ rfl rfl rfl rfl callers retDst? retTarget? hCont
      | false =>
        apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
        apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl rfl rfl rfl)
        apply ExecProg.step (step_switchInt_bool hBody1 rfl rfl rfl rfl rfl)
        cases h11 : (Nat.land b.toNat 4294901760 == 3232235520) with
        | true =>
          have hSpec : Spec.isPermittedIpv4 b = true := by rw [← ipv4_mask_eq_spec b, h2, h5, h8, h11]; rfl
          rw [hSpec] at hCont
          exact run_body1_bb4 hBody1 b false false false true _ _ _ _ _ _ rfl rfl rfl rfl callers retDst? retTarget? hCont
        | false =>
          apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
          apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl rfl rfl rfl)
          apply ExecProg.step (step_switchInt_bool hBody1 rfl rfl rfl rfl rfl)
          cases h14 : (Nat.land b.toNat 4290772992 == 1681915904) with
          | true =>
            apply ExecProg.step (step_storageLive hBody1 rfl rfl rfl rfl rfl rfl)
            apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl rfl rfl rfl)
            apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl
              (evalRvalue_unaryOp_ok rfl (evalUnOp_bool_not _)) rfl rfl rfl)
            apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
            apply ExecProg.step (step_goto hBody1 rfl rfl rfl rfl)
            apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
            apply ExecProg.step (step_goto hBody1 rfl rfl rfl rfl)
            have hSpec : Spec.isPermittedIpv4 b = !(b.toNat == 1684301000) := by
              rw [← ipv4_mask_eq_spec b, h2, h5, h8, h11, h14]; rfl
            rw [hSpec] at hCont
            exact run_body1_bb9 hBody1 b (!(b.toNat == 1684301000)) false false false false true _
              _ _ _ _ rfl rfl rfl rfl callers retDst? retTarget? hCont
          | false =>
            apply ExecProg.step (step_assign_imm hBody1 rfl rfl rfl rfl rfl rfl rfl rfl)
            apply ExecProg.step (step_goto hBody1 rfl rfl rfl rfl)
            apply ExecProg.step (step_storageDead hBody1 rfl rfl rfl rfl rfl rfl)
            apply ExecProg.step (step_goto hBody1 rfl rfl rfl rfl)
            have hSpec : Spec.isPermittedIpv4 b = false := by
              rw [← ipv4_mask_eq_spec b, h2, h5, h8, h11, h14]; rfl
            rw [hSpec] at hCont
            exact run_body1_bb9 hBody1 b false false false false false false _
              _ _ _ _ rfl rfl rfl rfl callers retDst? retTarget? hCont

private noncomputable abbrev prog1 : Program := entryProgForBody Captured.program 1
private theorem hProg1Body1 : Trusted.MirSemantics.getElem? prog1.bodies 1 = some Captured.body_1 := rfl

private theorem body1_correct (b : BitVec 32) :
    WellFormed prog1 { args := [Spec.u32Val b] } ∧
    Behavior prog1 { args := [Spec.u32Val b] }
      (.returned ⟨.bool (Spec.isPermittedIpv4 b), ⟨[]⟩⟩) := by
  have hInit : initState prog1 { args := [Spec.u32Val b] } =
      .ok (mkStackState [mkFrame 1 0 0 (body1InitLocals b)]) := by
    have hVal : ValidEntryArgs Captured.body_1 [Spec.u32Val b] := by
      unfold ValidEntryArgs; change (checkVal (Spec.u32Val b) (.int .i32 false) && true) = true
      rw [u32_checkVal b]; rfl
    exact initState_entryProgForBody (p := Captured.program) (defId := 1) (body := Captured.body_1)
      rfl rfl hVal
  apply wellFormed_and_behavior_of_execProg hInit
  exact run_body1_to_return hProg1Body1 b [] none none (ExecProg.done rfl)

/-! ## Body 2: `is_permitted_local_ipv6_halves` (including intra-crate call to Body 1) -/

private noncomputable abbrev prog2 : Program := entryProgForBody Captured.program 2
private theorem hProg2Body1 : Trusted.MirSemantics.getElem? prog2.bodies 1 = some Captured.body_1 := rfl
private theorem hProg2Body2 : Trusted.MirSemantics.getElem? prog2.bodies 2 = some Captured.body_2 := rfl

private abbrev body2InitLocals (hi lo : BitVec 64) : List LocalSlot :=
  [.immediate none, .immediate (some (Spec.u64Val hi)), .immediate (some (Spec.u64Val lo)),
   .dead, .dead, .dead, .dead, .dead, .dead, .dead, .immediate none,
   .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead,
   .dead, .dead, .dead, .dead, .dead, .dead]

private theorem run_body2_bb0_to_bb3 (hi lo : BitVec 64) {out : TerminalOut}
    (hCont : ExecProg prog2 (mkStackState [mkFrame 2 3 0
      [.immediate none, .immediate (some (Spec.u64Val hi)), .immediate (some (Spec.u64Val lo)),
       .immediate (some (.bool (hi.toNat == 0 && Spec.ipv6LoHi32 lo == 0xffff))),
       .immediate none, .dead, .dead, .dead, .dead, .dead, .immediate none,
       .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead,
       .dead, .dead, .dead, .dead, .dead, .dead]]) out) :
    ExecProg prog2 (mkStackState [mkFrame 2 0 0 (body2InitLocals hi lo)]) out := by
  have hHiZero := evalBinOp_u64_eq hi 0 (by decide)
  have hLoAnd := evalBinOp_u64_bitAnd lo 18446744069414584320 (by decide)
  have hLoEq := evalBinOp_u64_eq (BitVec.ofNat 64 (Nat.land lo.toNat 18446744069414584320))
    281470681743360 (by decide)
  have hTo64Lo : (BitVec.ofNat 64 (Nat.land lo.toNat 18446744069414584320)).toNat =
      Nat.land lo.toNat 18446744069414584320 :=
    Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Anneal.NatBitwise.land_le_right _ _) (by decide))
  rw [hTo64Lo, ipv6_v4mapped_mask_eq lo] at hLoEq
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl (u64_checkVal hi) rfl rfl)
  apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hHiZero) rfl rfl rfl)
  apply ExecProg.step (step_switchInt_bool hProg2Body2 rfl rfl rfl rfl rfl)
  cases hHi0 : (hi.toNat == 0) with
  | true =>
    rw [hHi0] at hCont
    simp only [Bool.true_and] at hCont
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl (u64_checkVal lo) rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hLoAnd) (u64_checkVal _) rfl rfl)
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hLoEq) rfl rfl rfl)
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
    exact hCont
  | false =>
    rw [hHi0] at hCont
    simp only [Bool.false_and] at hCont
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
    exact hCont

private theorem run_body2_bb6_to_bb9 (hi lo : BitVec 64) {out : TerminalOut}
    (hCont : ExecProg prog2 (mkStackState [mkFrame 2 9 0
      [.immediate none, .immediate (some (Spec.u64Val hi)), .immediate (some (Spec.u64Val lo)),
       .immediate (some (.bool false)), .dead, .dead, .dead, .dead, .dead, .dead, .immediate none,
       .dead, .dead,
       .immediate (some (.bool (hi.toNat == 0 && lo.toNat == 1))),
       .immediate none, .dead, .dead, .dead, .dead, .dead, .dead,
       .dead, .dead, .dead, .dead, .dead, .dead]]) out) :
    ExecProg prog2 (mkStackState [mkFrame 2 6 0
      [.immediate none, .immediate (some (Spec.u64Val hi)), .immediate (some (Spec.u64Val lo)),
       .immediate (some (.bool false)), .dead, .dead, .dead, .dead,
       liveUninitSlot .unit, .immediate none, .immediate none,
       .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead, .dead,
       .dead, .dead, .dead, .dead, .dead, .dead]]) out := by
  have hHiZero := evalBinOp_u64_eq hi 0 (by decide)
  have hLoOne := evalBinOp_u64_eq lo 1 (by decide)
  apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl (u64_checkVal hi) rfl rfl)
  apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hHiZero) rfl rfl rfl)
  apply ExecProg.step (step_switchInt_bool hProg2Body2 rfl rfl rfl rfl rfl)
  cases hHi0 : (hi.toNat == 0) with
  | true =>
    rw [hHi0] at hCont
    simp only [Bool.true_and] at hCont
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl (u64_checkVal lo) rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hLoOne) rfl rfl rfl)
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
    exact hCont
  | false =>
    rw [hHi0] at hCont
    simp only [Bool.false_and] at hCont
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
    exact hCont

private theorem run_body2_bb9_to_bb12 (hi lo : BitVec 64) (lb : Bool) {out : TerminalOut}
    (hCont : ExecProg prog2 (mkStackState [mkFrame 2 12 0
      [.immediate none, .immediate (some (Spec.u64Val hi)), .immediate (some (Spec.u64Val lo)),
       .immediate (some (.bool false)), .dead, .dead, .dead, .dead, .dead, .dead, .immediate none,
       .dead, .dead,
       .immediate (some (.bool lb)), .dead, .dead, .dead,
       .immediate (some (.bool (decide (0xfc00 ≤ Spec.ipv6Seg0 hi) && decide (Spec.ipv6Seg0 hi ≤ 0xfdff)))),
       .dead, .dead,
       .immediate (some (.bool (hi.toNat == 18230587517982212096 && lo.toNat == 596))),
       .immediate none, .dead, .dead, .dead, .dead, .dead]]) out) :
    ExecProg prog2 (mkStackState [mkFrame 2 9 0
      [.immediate none, .immediate (some (Spec.u64Val hi)), .immediate (some (Spec.u64Val lo)),
       .immediate (some (.bool false)), .dead, .dead, .dead, .dead, .dead, .dead, .immediate none,
       .dead, .dead,
       .immediate (some (.bool lb)), .immediate none, .dead, .dead, .dead, .dead, .dead, .dead,
       .dead, .dead, .dead, .dead, .dead, .dead]]) out := by
  have hHiUlaAnd := evalBinOp_u64_bitAnd hi 18302628885633695744 (by decide)
  have hHiUlaEq := evalBinOp_u64_eq
    (BitVec.ofNat 64 (Nat.land hi.toNat 18302628885633695744))
    18158513697557839872 (by decide)
  have hTo64Hi : (BitVec.ofNat 64 (Nat.land hi.toNat 18302628885633695744)).toNat =
      Nat.land hi.toNat 18302628885633695744 :=
    Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Anneal.NatBitwise.land_le_right _ _) (by decide))
  rw [hTo64Hi, ipv6_ula_mask_eq hi] at hHiUlaEq
  have hHiAws := evalBinOp_u64_eq hi 18230587517982212096 (by decide)
  have hLoAws := evalBinOp_u64_eq lo 596 (by decide)
  apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl (u64_checkVal hi) rfl rfl)
  apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hHiUlaAnd) (u64_checkVal _) rfl rfl)
  apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hHiUlaEq) rfl rfl rfl)
  apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl (u64_checkVal hi) rfl rfl)
  apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hHiAws) rfl rfl rfl)
  apply ExecProg.step (step_switchInt_bool hProg2Body2 rfl rfl rfl rfl rfl)
  cases hAwsHi : (hi.toNat == 18230587517982212096) with
  | true =>
    rw [hAwsHi] at hCont
    simp only [Bool.true_and] at hCont
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl (u64_checkVal lo) rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl (evalRvalue_binaryOp_ok rfl rfl hLoAws) rfl rfl rfl)
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
    exact hCont
  | false =>
    rw [hAwsHi] at hCont
    simp only [Bool.false_and] at hCont
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
    exact hCont

private theorem run_body2_bb18 (hi lo : BitVec 64) (res lb ula aws : Bool) :
    ExecProg prog2 (mkStackState [mkFrame 2 18 0
      [.immediate (some (.bool res)), .immediate (some (Spec.u64Val hi)), .immediate (some (Spec.u64Val lo)),
       .immediate (some (.bool false)), .dead, .dead, .dead, .dead, .dead, .dead, .immediate none,
       .dead, .dead,
       .immediate (some (.bool lb)), .dead, .dead, .dead,
       .immediate (some (.bool ula)), .dead, .dead,
       .immediate (some (.bool aws)), .dead, .dead, .dead,
       .immediate none, .dead, .dead]])
      (.returned ⟨.bool res, ⟨[]⟩⟩) := by
  apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
  exact ExecProg.done rfl

private theorem body2_correct (hi lo : BitVec 64) :
    WellFormed prog2 { args := [Spec.u64Val hi, Spec.u64Val lo] } ∧
    Behavior prog2 { args := [Spec.u64Val hi, Spec.u64Val lo] }
      (.returned ⟨.bool (Spec.isPermittedIpv6 hi lo), ⟨[]⟩⟩) := by
  have hInit : initState prog2 { args := [Spec.u64Val hi, Spec.u64Val lo] } =
      .ok (mkStackState [mkFrame 2 0 0 (body2InitLocals hi lo)]) := by
    have hVal : ValidEntryArgs Captured.body_2 [Spec.u64Val hi, Spec.u64Val lo] := by
      unfold ValidEntryArgs
      change (checkVal (Spec.u64Val hi) (.int .i64 false) &&
        (checkVal (Spec.u64Val lo) (.int .i64 false) && true)) = true
      rw [u64_checkVal hi, u64_checkVal lo]; rfl
    exact initState_entryProgForBody (p := Captured.program) (defId := 2) (body := Captured.body_2)
      rfl rfl hVal
  apply wellFormed_and_behavior_of_execProg hInit
  apply run_body2_bb0_to_bb3 hi lo
  apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl rfl rfl rfl)
  apply ExecProg.step (step_switchInt_bool hProg2Body2 rfl rfl rfl rfl rfl)
  cases hMap : (hi.toNat == 0 && Spec.ipv6LoHi32 lo == 0xffff) with
  | true =>
    apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl (u64_checkVal lo) rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl
      (evalRvalue_cast_ok rfl rfl (evalCast_u64_to_u32 lo)) (u32_checkVal _) rfl rfl)
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_call_single_move hProg2Body2 rfl rfl rfl rfl hProg2Body1 rfl rfl rfl)
    apply run_body1_to_return hProg2Body1 (Spec.ipv6LoLo32 lo) _ (some ⟨0, []⟩) (some 5)
    apply ExecProg.step rfl
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
    have hSpec : Spec.isPermittedIpv4 (Spec.ipv6LoLo32 lo) = Spec.isPermittedIpv6 hi lo := by
      unfold Spec.isPermittedIpv6; rw [hMap]; rfl
    rw [hSpec]
    exact ExecProg.done rfl
  | false =>
    apply run_body2_bb6_to_bb9 hi lo
    apply run_body2_bb9_to_bb12 hi lo (hi.toNat == 0 && lo.toNat == 1)
    apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl rfl rfl rfl)
    apply ExecProg.step (step_switchInt_bool hProg2Body2 rfl rfl rfl rfl rfl)
    cases hLb : (hi.toNat == 0 && lo.toNat == 1) with
    | true =>
      apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl rfl rfl rfl)
      apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
      have hSpec : Spec.isPermittedIpv6 hi lo = true := by
        unfold Spec.isPermittedIpv6; rw [hMap, hLb]; rfl
      rw [hSpec]
      exact run_body2_bb18 hi lo true true _ _
    | false =>
      apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
      apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl rfl rfl rfl)
      apply ExecProg.step (step_switchInt_bool hProg2Body2 rfl rfl rfl rfl rfl)
      cases hUla : (decide (0xfc00 ≤ Spec.ipv6Seg0 hi) && decide (Spec.ipv6Seg0 hi ≤ 0xfdff)) with
      | true =>
        apply ExecProg.step (step_storageLive hProg2Body2 rfl rfl rfl rfl rfl rfl)
        apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl rfl rfl rfl)
        apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl
          (evalRvalue_unaryOp_ok rfl (evalUnOp_bool_not _)) rfl rfl rfl)
        apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
        apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
        apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
        apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
        have hSpec : Spec.isPermittedIpv6 hi lo =
            !(hi.toNat == 18230587517982212096 && lo.toNat == 596) := by
          unfold Spec.isPermittedIpv6; dsimp only; rw [hMap, hLb, hUla]; rfl
        rw [hSpec]
        exact run_body2_bb18 hi lo
          (!(hi.toNat == 18230587517982212096 && lo.toNat == 596)) false true _
      | false =>
        apply ExecProg.step (step_assign_imm hProg2Body2 rfl rfl rfl rfl rfl rfl rfl rfl)
        apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
        apply ExecProg.step (step_storageDead hProg2Body2 rfl rfl rfl rfl rfl rfl)
        apply ExecProg.step (step_goto hProg2Body2 rfl rfl rfl rfl)
        have hSpec : Spec.isPermittedIpv6 hi lo = false := by
          unfold Spec.isPermittedIpv6; dsimp only; rw [hMap, hLb, hUla]; rfl
        rw [hSpec]
        exact run_body2_bb18 hi lo false false false _

/-! ## Top-Level CrateTheorem Proof -/

public theorem verify : Expected.claim := by
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_⟩
  · intro defId body hFound
    match defId with
    | 0 =>
      have hEq : Captured.body_0 = body := Option.some.inj hFound
      subst hEq
      refine ⟨hFound, rfl, fun args hArgs _ => ?_⟩
      cases args with
      | nil => cases hArgs
      | cons v0 rest =>
        cases rest with
        | nil =>
          change (checkVal v0 (.int .i64 false) && true) = true at hArgs
          cases hv0 : checkVal v0 (.int .i64 false) with
          | false => rw [hv0] at hArgs; cases hArgs
          | true =>
            obtain ⟨t, rfl⟩ := scalar_u64_of_checkVal v0 hv0
            exact (body0_correct t).1
        | cons _ _ =>
          change (checkVal v0 (.int .i64 false) && false) = true at hArgs
          cases hv0 : checkVal v0 (.int .i64 false) <;> (rw [hv0] at hArgs; cases hArgs)
    | 1 =>
      have hEq : Captured.body_1 = body := Option.some.inj hFound
      subst hEq
      refine ⟨hFound, rfl, fun args hArgs _ => ?_⟩
      cases args with
      | nil => cases hArgs
      | cons v0 rest =>
        cases rest with
        | nil =>
          change (checkVal v0 (.int .i32 false) && true) = true at hArgs
          cases hv0 : checkVal v0 (.int .i32 false) with
          | false => rw [hv0] at hArgs; cases hArgs
          | true =>
            obtain ⟨b, rfl⟩ := scalar_u32_of_checkVal v0 hv0
            exact (body1_correct b).1
        | cons _ _ =>
          change (checkVal v0 (.int .i32 false) && false) = true at hArgs
          cases hv0 : checkVal v0 (.int .i32 false) <;> (rw [hv0] at hArgs; cases hArgs)
    | 2 =>
      have hEq : Captured.body_2 = body := Option.some.inj hFound
      subst hEq
      refine ⟨hFound, rfl, fun args hArgs _ => ?_⟩
      cases args with
      | nil => cases hArgs
      | cons v0 rest =>
        cases rest with
        | nil =>
          change (checkVal v0 (.int .i64 false) && false) = true at hArgs
          cases hv0 : checkVal v0 (.int .i64 false) <;> (rw [hv0] at hArgs; cases hArgs)
        | cons v1 rest2 =>
          cases rest2 with
          | nil =>
            change (checkVal v0 (.int .i64 false) &&
              (checkVal v1 (.int .i64 false) && true)) = true at hArgs
            cases hv0 : checkVal v0 (.int .i64 false) with
            | false => rw [hv0] at hArgs; cases hArgs
            | true =>
              cases hv1 : checkVal v1 (.int .i64 false) with
              | false => rw [hv0, hv1] at hArgs; cases hArgs
              | true =>
                obtain ⟨hi, rfl⟩ := scalar_u64_of_checkVal v0 hv0
                obtain ⟨lo, rfl⟩ := scalar_u64_of_checkVal v1 hv1
                exact (body2_correct hi lo).1
          | cons _ _ =>
            change (checkVal v0 (.int .i64 false) &&
              (checkVal v1 (.int .i64 false) && false)) = true at hArgs
            cases hv0 : checkVal v0 (.int .i64 false) <;>
              cases hv1 : checkVal v1 (.int .i64 false) <;>
              (rw [hv0, hv1] at hArgs; cases hArgs)
    | _ + 3 => cases hFound
  · refine ⟨fun t => (body0_correct t).2,
            fun b => (body1_correct b).2,
            fun hi lo => (body2_correct hi lo).2,
            ?_, ?_, ?_, ?_, ?_, ?_⟩
    · intro b ⟨ha, _⟩
      have hFalse : Spec.isPermittedIpv4 b = false := by
        unfold Spec.isPermittedIpv4; dsimp only; rw [ha]; rfl
      have h := (body1_correct b).2
      rw [hFalse] at h
      exact h
    · exact (body1_correct (BitVec.ofNat 32 0x646464c8)).2
    · exact (body1_correct (BitVec.ofNat 32 0)).2
    · intro lo ⟨hHi, ha, _⟩
      have hFalse : Spec.isPermittedIpv6 0 lo = false := by
        unfold Spec.isPermittedIpv6 Spec.isPermittedIpv4
        dsimp only
        rw [hHi, ha]; rfl
      have h := (body2_correct 0 lo).2
      rw [hFalse] at h
      exact h
    · intro hi lo ⟨hLo, hHi⟩
      have hFalse : Spec.isPermittedIpv6 hi lo = false := by
        unfold Spec.isPermittedIpv6
        dsimp only
        have hNotZero : (hi.toNat == 0) = false := by
          unfold Spec.ipv6Seg0 at hLo; apply beq_false_of_ne; omega
        have hNotUla : (decide (0xfc00 ≤ Spec.ipv6Seg0 hi) && decide (Spec.ipv6Seg0 hi ≤ 0xfdff)) = false := by
          have : ¬ (Spec.ipv6Seg0 hi ≤ 0xfdff) := by omega
          simp [this]
        rw [hNotZero, hNotUla]; rfl
      have h := (body2_correct hi lo).2
      rw [hFalse] at h
      exact h
    · exact (body2_correct (BitVec.ofNat 64 0xfd000ec200000000) (BitVec.ofNat 64 0x0254)).2

end Proof
