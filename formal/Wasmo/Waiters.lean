/-!
# Await tokens

Models `Waiters` of `crates/wasmo-core/src/waiters.rs` together with the token's way from
`Ctx::awaiting` to the host. A token is chosen fresh, waits, becomes ready when it settles, and is
gone once its response is collected or cancelled. `delivered` and `cancelled` are ghost state: they
record what already happened to a token.
-/

namespace Wasmo.Waiters

abbrev Token := Nat

structure State where
  waiting : Token → Prop
  ready : Token → Prop
  delivered : Token → Prop
  cancelled : Token → Prop

def init : State := ⟨fun _ => False, fun _ => False, fun _ => False, fun _ => False⟩

/-- `insert`, `erase` on token sets. -/
def ins (s : Token → Prop) (t : Token) : Token → Prop := fun x => x = t ∨ s x
def del (s : Token → Prop) (t : Token) : Token → Prop := fun x => x ≠ t ∧ s x

def State.used (s : State) (t : Token) : Prop :=
  s.waiting t ∨ s.ready t ∨ s.delivered t ∨ s.cancelled t

inductive Step : State → State → Prop
  /-- `wait`: tokens are random UUIDs, so a new wait uses an unused one. -/
  | wait (s t) (h : ¬ s.used t) : Step s { s with waiting := ins s.waiting t }
  /-- `settle`, then `finish` with the response. -/
  | settle (s t) (h : s.waiting t) :
      Step s { s with waiting := del s.waiting t, ready := ins s.ready t }
  /-- `settle` of a token whose waiter is another service: no response reaches the host. -/
  | settleCall (s t) (h : s.waiting t) :
      Step s { s with waiting := del s.waiting t, cancelled := ins s.cancelled t }
  /-- `collect` and `collect_oldest`. -/
  | collect (s t) (h : s.ready t) :
      Step s { s with ready := del s.ready t, delivered := ins s.delivered t }
  /-- `cancel` of a token that waits or is ready. -/
  | cancel (s t) (h : s.waiting t ∨ s.ready t) :
      Step s { s with waiting := del s.waiting t, ready := del s.ready t,
                      cancelled := ins s.cancelled t }

inductive Reachable : State → Prop
  | init : Reachable init
  | step {s s'} : Reachable s → Step s s' → Reachable s'

/-- A token is in at most one of the four sets. -/
def Exclusive (s : State) : Prop :=
  ∀ t, ¬ (s.waiting t ∧ s.ready t) ∧ ¬ (s.waiting t ∧ s.delivered t) ∧
    ¬ (s.waiting t ∧ s.cancelled t) ∧ ¬ (s.ready t ∧ s.delivered t) ∧
    ¬ (s.ready t ∧ s.cancelled t) ∧ ¬ (s.delivered t ∧ s.cancelled t)

theorem step_exclusive {s s' : State} (h : Exclusive s) (st : Step s s') : Exclusive s' := by
  cases st <;> intro x <;> have hx := h x <;> rename_i t ht <;>
    by_cases e : x = t <;> simp_all [ins, del, State.used] <;> grind

theorem reachable_exclusive {s : State} (h : Reachable s) : Exclusive s := by
  induction h with
  | init => intro t; simp [init]
  | step _ st ih => exact step_exclusive ih st

/-- At most once: a delivered token is never ready again, in this state or any later one. -/
theorem delivered_stable {s s' : State} {t : Token} (st : Step s s') (h : s.delivered t) :
    s'.delivered t := by
  cases st <;> simp_all [ins]

theorem no_second_delivery {s : State} {t : Token} (r : Reachable s) (h : s.delivered t) :
    ¬ s.ready t ∧ ¬ s.waiting t := by
  have := reachable_exclusive r t; grind

/-- A cancelled token leaves nothing behind and is never delivered. -/
theorem cancelled_never_delivered {s : State} {t : Token} (r : Reachable s) (h : s.cancelled t) :
    ¬ s.ready t ∧ ¬ s.waiting t ∧ ¬ s.delivered t := by
  have := reachable_exclusive r t; grind

/-- Collecting or cancelling one token leaves the waiters of every other token alone, so
concurrent requests on one mock never take each other's response. -/
theorem others_untouched {s : State} {t u : Token} (hne : u ≠ t) :
    (del s.ready t u ↔ s.ready u) ∧ (del s.waiting t u ↔ s.waiting u) := by
  simp [del, hne]

/-- No wait is lost: a waiting token stays waiting, becomes ready, or is ended on purpose. -/
theorem waiting_progress {s s' : State} {t : Token} (st : Step s s') (h : s.waiting t) :
    s'.waiting t ∨ s'.ready t ∨ s'.cancelled t := by
  cases st <;> rename_i u _ <;> by_cases e : t = u <;> simp_all [ins, del]

/-- A ready response stays ready until it is collected or cancelled. -/
theorem ready_progress {s s' : State} {t : Token} (st : Step s s') (h : s.ready t) :
    s'.ready t ∨ s'.delivered t ∨ s'.cancelled t := by
  cases st <;> rename_i u _ <;> by_cases e : t = u <;> simp_all [ins, del]

end Wasmo.Waiters
