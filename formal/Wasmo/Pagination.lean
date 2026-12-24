/-!
# Pagination on 32-bit `usize`

Models `clamp_limit`, `page_bounds`, and `paginate_slice` of
`crates/wasmo-core/src/service.rs` as they run inside `wasmo.wasm`, where `usize` has 32 bits.
A `usize` is a `Nat` with the bound as a hypothesis.
-/

namespace Wasmo.Pagination

/-- `usize::MAX` on `wasm32`. -/
def usizeMax : Nat := 2 ^ 32 - 1

/-- `usize::saturating_add`. -/
def saturatingAdd (a b : Nat) : Nat := min (a + b) usizeMax

/-- `usize::try_from(limit.max(1)).unwrap_or(usize::MAX)`. -/
def clampLimit (limit : Int) : Nat := min (max limit 1).toNat usizeMax

/-- `page_bounds`. -/
def pageBounds (len start limit : Nat) : Nat × Nat :=
  let s := min start len
  (s, min (saturatingAdd s limit) len)

/-- The next offset `paginate_slice` returns. -/
def next (len start limit : Nat) : Option Nat :=
  let e := (pageBounds len start limit).2
  if e < len then some e else none

theorem clampLimit_pos (limit : Int) : 1 ≤ clampLimit limit := by
  unfold clampLimit usizeMax; omega

theorem clampLimit_le (limit : Int) : clampLimit limit ≤ usizeMax := by
  unfold clampLimit; omega

/-- A limit that fits is kept, so clamping never truncates it to its low 32 bits. -/
theorem clampLimit_eq (limit : Int) (h1 : 1 ≤ limit) (h2 : limit ≤ usizeMax) :
    (clampLimit limit : Int) = limit := by
  unfold clampLimit; omega

/-- `&items[s..end]` never panics. -/
theorem pageBounds_valid (len start limit : Nat) (h : len ≤ usizeMax) :
    (pageBounds len start limit).1 ≤ (pageBounds len start limit).2 := by
  simp only [pageBounds, saturatingAdd]; omega

theorem pageBounds_le (len start limit : Nat) : (pageBounds len start limit).2 ≤ len := by
  simp only [pageBounds]; omega

/-- For a slice that fits in memory, saturation gives the same end as unbounded arithmetic. -/
theorem pageBounds_exact (len start limit : Nat) (h : len ≤ usizeMax) :
    (pageBounds len start limit).2 = min (min start len + limit) len := by
  simp only [pageBounds, saturatingAdd]; omega

/-- Following the next offset always moves forward, so paging ends. -/
theorem next_progress (len start limit n : Nat) (h : len ≤ usizeMax) (hl : 1 ≤ limit)
    (hn : next len start limit = some n) : start < n ∧ n < len := by
  have he := pageBounds_exact len start limit h
  simp only [next] at hn
  split at hn
  . simp only [Option.some.injEq] at hn; omega
  . contradiction

/-- A page without a next offset reaches the end of the items. -/
theorem next_none (len start limit : Nat) (hn : next len start limit = none) :
    (pageBounds len start limit).2 = len := by
  have := pageBounds_le len start limit
  simp only [next] at hn
  split at hn
  . contradiction
  . omega

/-- The next page starts where this one ended: no item is skipped or repeated. -/
theorem next_contiguous (len start limit limit' n : Nat)
    (hn : next len start limit = some n) :
    (pageBounds len n limit').1 = (pageBounds len start limit).2 := by
  simp only [next] at hn
  split at hn
  . simp only [Option.some.injEq] at hn
    subst hn
    simp only [pageBounds]; omega
  . contradiction

/-- Wrapping addition, which `page_bounds` avoids, does break the bounds. -/
theorem wrapping_add_breaks_bounds :
    ∃ s limit : BitVec 32, 1#32 ≤ limit ∧ s + limit < s := ⟨2#32, 0xffffffff#32, by decide⟩

end Wasmo.Pagination
