/-!
# Millisecond rounding and carry

Models `split` of `crates/wasmo-core/src/codec/time.rs` after the epoch has been rounded to whole
milliseconds. `div_euclid` and `rem_euclid` by a positive divisor are `Int` division and modulo.
The rounding of the `f64` itself is outside the model and covered by `proptest`.
-/

namespace Wasmo.Time

structure Clock where
  days : Int
  hour : Int
  minute : Int
  second : Int
  milli : Int

/-- `split` without the civil date. -/
def split (totalMs : Int) : Clock :=
  let secs := totalMs / 1000
  let rem := secs % 86400
  { days := secs / 86400
    hour := rem / 3600
    minute := rem % 3600 / 60
    second := rem % 60
    milli := totalMs % 1000 }

def Clock.toMs (c : Clock) : Int :=
  (((c.days * 24 + c.hour) * 60 + c.minute) * 60 + c.second) * 1000 + c.milli

/-- Every field stays in its range, for times before the epoch too: `:60` and `.1000` never
appear. -/
theorem split_ranges (t : Int) :
    let c := split t
    (0 ≤ c.hour ∧ c.hour < 24) ∧ (0 ≤ c.minute ∧ c.minute < 60) ∧
      (0 ≤ c.second ∧ c.second < 60) ∧ (0 ≤ c.milli ∧ c.milli < 1000) := by
  simp only [split]; omega

/-- The fields add up to the time they were split from. -/
theorem toMs_split (t : Int) : (split t).toMs = t := by
  simp only [split, Clock.toMs]; omega

/-- Rounding up to a whole second carries into the seconds and leaves no fraction. -/
theorem carry (secs : Int) :
    (split (secs * 1000 + 1000)).milli = 0 ∧
      (split (secs * 1000 + 1000)).toMs = (secs + 1) * 1000 := by
  constructor
  . simp only [split]; omega
  . rw [toMs_split]; omega

/-- Order of the formatted fields, most significant first. -/
def Clock.lt (a b : Clock) : Prop :=
  a.days < b.days ∨ a.days = b.days ∧ (a.hour < b.hour ∨ a.hour = b.hour ∧
    (a.minute < b.minute ∨ a.minute = b.minute ∧
      (a.second < b.second ∨ a.second = b.second ∧ a.milli < b.milli)))

/-- A later time formats to later fields. -/
theorem split_strictMono (a b : Int) (h : a < b) : (split a).lt (split b) := by
  simp only [split, Clock.lt]; omega

/-- `days_from_civil`. -/
def daysFromCivil (y m d : Int) : Int :=
  let y := if m ≤ 2 then y - 1 else y
  let era := y / 400
  let yoe := y - era * 400
  let mp := (m + 9) % 12
  let doy := (153 * mp + 2) / 5 + d - 1
  let doe := yoe * 365 + yoe / 4 - yoe / 100 + doy
  era * 146097 + doe - 719468

/-- The day after 31 December is 1 January of the next year, in every year. -/
theorem year_carry (y : Int) : daysFromCivil y 12 31 + 1 = daysFromCivil (y + 1) 1 1 := by
  simp only [daysFromCivil]; omega

theorem epoch : daysFromCivil 1970 1 1 = 0 := by decide

end Wasmo.Time
