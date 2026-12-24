import Std.Tactic.BVDecide

/-!
# CIDR masks

Models `mask_v4` and `mask_v6` of `crates/wasmo-core/src/services/pattern.rs`. Shifting a `u32` by
32 bits overflows in Rust, so `mask` has the same special case for an empty prefix.
-/

namespace Wasmo.Cidr

/-- `mask_v4` (`w = 32`) and `mask_v6` (`w = 128`). -/
def mask (w len : Nat) : BitVec w :=
  if len = 0 then 0#w else BitVec.allOnes w <<< (w - len)

/-- `ip & mask == net & mask`. -/
def inRange {w : Nat} (len : Nat) (net ip : BitVec w) : Prop :=
  ip &&& mask w len = net &&& mask w len

/-- The mask keeps exactly the `len` most significant bits. -/
theorem getLsbD_mask (w len i : Nat) (hlen : len ≤ w) (hi : i < w) :
    (mask w len).getLsbD i = decide (w - len ≤ i) := by
  unfold mask
  split
  . subst len
    simp only [BitVec.getLsbD_zero, Nat.sub_zero, Bool.false_eq, decide_eq_false_iff_not]
    omega
  . rw [Bool.eq_iff_iff]
    simp only [BitVec.getLsbD_shiftLeft, BitVec.getLsbD_allOnes, Bool.and_eq_true,
      Bool.not_eq_true', decide_eq_true_eq, decide_eq_false_iff_not]
    omega

/-- An address is in the range exactly when it shares the first `len` bits with the network. -/
theorem inRange_iff {w : Nat} (len : Nat) (net ip : BitVec w) (hlen : len ≤ w) :
    inRange len net ip ↔ ∀ i, i < w → w - len ≤ i → ip.getLsbD i = net.getLsbD i := by
  unfold inRange
  constructor
  . intro h i hi hp
    have := congrArg (fun v => v.getLsbD i) h
    simpa [BitVec.getLsbD_and, getLsbD_mask w len i hlen hi, hp] using this
  . intro h
    apply BitVec.eq_of_getLsbD_eq
    intro i hi
    simp only [BitVec.getLsbD_and, getLsbD_mask w len i hlen hi]
    by_cases hp : w - len ≤ i
    . simp [h i hi hp]
    . simp [hp]

/-- `/0` matches every address. -/
theorem inRange_zero {w : Nat} (net ip : BitVec w) : inRange 0 net ip := by
  simp [inRange, mask]

/-- `/32` and `/128` match only the network address. -/
theorem inRange_full {w : Nat} (net ip : BitVec w) (hw : 0 < w) :
    inRange w net ip ↔ ip = net := by
  have : w ≠ 0 := by omega
  simp [inRange, mask, this]

/-- A longer prefix describes a subset of a shorter one. -/
theorem inRange_mono {w : Nat} (a b : Nat) (net ip : BitVec w) (hab : a ≤ b) (hb : b ≤ w)
    (h : inRange b net ip) : inRange a net ip := by
  rw [inRange_iff _ _ _ hb] at h
  rw [inRange_iff _ _ _ (by omega)]
  exact fun i hi hp => h i hi (by omega)

/-- `10.0.0.0/24` is `10.0.0.0` to `10.0.0.255`. -/
theorem example_v4 (ip : BitVec 32) :
    inRange 24 0x0a000000#32 ip ↔ 0x0a000000#32 ≤ ip ∧ ip ≤ 0x0a0000ff#32 := by
  have hm : mask 32 24 = 0xffffff00#32 := by decide
  unfold inRange
  rw [hm]
  have hs : ∀ x : BitVec 32, x &&& 0xffffff00#32 = (x >>> 8) <<< 8 := by
    intro x
    ext i hi
    have := getLsbD_mask 32 24 i (by omega) hi
    rw [hm] at this
    simp only [BitVec.getElem_and, BitVec.getElem_shiftLeft, BitVec.getLsbD_eq_getElem hi] at this ⊢
    rw [this]
    by_cases h : i < 8
    . simp [h]
    . have h8 : 8 + (i - 8) = i := by omega
      have h' : 8 ≤ i := by omega
      simp [h, h', BitVec.getElem_ushiftRight, h8, BitVec.getLsbD_eq_getElem hi]
  rw [hs, hs, BitVec.le_def, BitVec.le_def, ← BitVec.toNat_inj]
  simp only [BitVec.toNat_shiftLeft, BitVec.toNat_ushiftRight, BitVec.toNat_ofNat,
    Nat.shiftLeft_eq, Nat.shiftRight_eq_div_pow]
  have := ip.isLt
  omega

end Wasmo.Cidr
