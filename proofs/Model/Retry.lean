-- What is proven about `model::retry`.
--
-- `wait_seconds` says how long a supplier that failed is left alone, and
-- `again` whether a request to a store that went wrong is made again, and
-- after how long.
--
-- `again` is not shown a store. It is told what was wrong, how often the
-- request was made again already, and what the store said. That these are
-- told as they are is tested.
--
--   * A supplier is left alone for a second at least and thirty at most, and
--     never for less time than after the failure before.
--   * A request is made again at most five times, whatever the store says.
--   * If the store does not say how long to wait, each wait is four times
--     the one before, and all of them are 34.1 seconds together. That is
--     less than the 60 seconds after which a transfer in which nothing
--     moves is given up, unless the user says otherwise.
--   * If the store says how long to wait, that is how long is waited, and
--     never longer than 30 seconds. A store that asks for more is not asked
--     again.
--   * A store that never was reached and does not answer is not waited for,
--     and a store that is busy is not asked again for bytes of a file.
--     Nothing else is given up before the fifth time.
--   * Neither can fail.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

/-! ## How long a supplier is left alone -/

/-- The seconds waited after so many failures in a row. -/
def waitSeconds (failures : Nat) : Nat := min (2 ^ min failures 5) 30

/-- One, moved to the left by up to five places. -/
theorem shifted_one (n : U32) (h : n.val ≤ 5) :
    (1#u64 <<< n : Result U64) ⦃ r => r.val = 2 ^ n.val ⦄ := by
  have cases : n.val = 0 ∨ n.val = 1 ∨ n.val = 2 ∨ n.val = 3 ∨ n.val = 4 ∨ n.val = 5 := by omega
  step as ⟨r, value⟩
  rcases cases with h | h | h | h | h | h <;> rw [value, h] <;> simp [U64.size, U64.numBits]

/-- What `wait_seconds` gives. It cannot fail. -/
@[step]
theorem retry.wait_seconds.spec (failures : U32) :
    retry.wait_seconds failures ⦃ r => r.val = waitSeconds failures.val ⦄ := by
  unfold retry.wait_seconds waitSeconds
  simp only [retry.LONGEST_WAIT]
  by_cases few : failures < 5#u32
  · have few' : failures.val ≤ 5 := by scalar_tac
    simp only [few, ite_true]
    step with shifted_one failures few' as ⟨doubled, value⟩
    rw [Nat.min_eq_left few', ← value]
    split <;> simp only [WP.spec_ok] <;> scalar_tac
  · have many : 5 ≤ failures.val := by scalar_tac
    simp only [few, ite_false]
    step with shifted_one 5#u32 (by scalar_tac) as ⟨doubled, value⟩
    have value : doubled.val = 32 := value
    rw [Nat.min_eq_right many]
    split <;> simp only [WP.spec_ok] <;> scalar_tac

/-- A second at least, and thirty at most. -/
theorem waitSeconds_bounds (failures : Nat) :
    1 ≤ waitSeconds failures ∧ waitSeconds failures ≤ 30 := by
  unfold waitSeconds
  have : 1 ≤ 2 ^ min failures 5 := Nat.one_le_two_pow
  omega

/-- Never less than after one failure fewer. -/
theorem waitSeconds_mono (a b : Nat) (h : a ≤ b) : waitSeconds a ≤ waitSeconds b := by
  unfold waitSeconds
  have : 2 ^ min a 5 ≤ 2 ^ min b 5 := Nat.pow_le_pow_right (by omega) (by omega)
  omega

/-! ## Whether a request is made again -/

/-- The thousandths of a second waited before a request is made again that
was made again `tried` times, if the store does not say. -/
def pauseOf (tried : Nat) : Nat := 100 * 4 ^ min tried 4

/-- What `pause` gives. It cannot fail. -/
@[step]
theorem retry.pause.spec (tried : U32) :
    retry.pause tried ⦃ r => r.val = pauseOf tried.val ⦄ := by
  unfold retry.pause pauseOf
  simp only [retry.FIRST_PAUSE]
  split
  case h_5 h0 h1 h2 h3 =>
    have late : 4 ≤ tried.val := by
      have : tried.val ≠ 0 := fun h => h0 (UScalar.eq_of_val_eq h)
      have : tried.val ≠ 1 := fun h => h1 (UScalar.eq_of_val_eq h)
      have : tried.val ≠ 2 := fun h => h2 (UScalar.eq_of_val_eq h)
      have : tried.val ≠ 3 := fun h => h3 (UScalar.eq_of_val_eq h)
      omega
    rw [Nat.min_eq_right late]
    step*
  all_goals step*
  all_goals simp_all
  all_goals rfl

/-- What went wrong is such that asking again is pointless: a store that
is busy was asked for bytes of a file, or one that never was reached does
not answer. -/
def Pointless (met : retry.Met) : Prop :=
  (met.trouble = retry.Trouble.Busy ∧ met.reads = true) ∨
  (met.trouble = retry.Trouble.Cut ∧ met.reached = false)

/-- What `again` gives. It cannot fail. -/
theorem retry.again.spec (met : retry.Met) (said : Option U64) :
    retry.again met said ⦃ r =>
      (r = none ↔ Pointless met ∨ 5 ≤ met.tried.val ∨ ∃ s, said = some s ∧ 30 < s.val) ∧
      (∀ wait, r = some wait →
        (said = none → wait.val = pauseOf met.tried.val) ∧
        (∀ s, said = some s → wait.val = s.val * 1000)) ⦄ := by
  obtain ⟨trouble, reads, reached, tried⟩ := met
  unfold retry.again Pointless
  cases trouble <;> cases reads <;> cases reached <;> cases said <;>
    simp only [retry.TIMES, retry.LONGEST_WAIT] <;> step* <;> simp_all

/-- A request is made again at most five times, whatever went wrong and
whatever the store says: six times in all. -/
theorem retry.again.at_most_five (met : retry.Met) (said : Option U64) (wait : U64)
    (h : retry.again met said = ok (some wait)) : met.tried.val < 5 := by
  have spec := retry.again.spec met said
  rw [h] at spec
  simp only [WP.spec_ok] at spec
  by_contra late
  have := spec.1.mpr (Or.inr (Or.inl (by omega)))
  simp at this

/-- No wait is longer than 30 seconds. -/
theorem retry.again.at_most_thirty_seconds (met : retry.Met) (said : Option U64) (wait : U64)
    (h : retry.again met said = ok (some wait)) : wait.val ≤ 30000 := by
  have spec := retry.again.spec met said
  rw [h] at spec
  simp only [WP.spec_ok] at spec
  cases said with
  | none =>
    have := (spec.2 wait rfl).1 rfl
    have : 4 ^ min met.tried.val 4 ≤ 4 ^ 4 := Nat.pow_le_pow_right (by omega) (by omega)
    unfold pauseOf at *
    omega
  | some s =>
    have := (spec.2 wait rfl).2 s rfl
    have : ¬ 30 < s.val := fun long => by
      have := spec.1.mpr (Or.inr (Or.inr ⟨s, rfl, long⟩))
      simp at this
    omega

/-- Each wait that the store has no say in is four times the one before. -/
theorem pauseOf_grows (tried : Nat) (h : tried < 4) : pauseOf (tried + 1) = 4 * pauseOf tried := by
  unfold pauseOf
  rw [Nat.min_eq_left (by omega), Nat.min_eq_left (by omega), Nat.pow_succ]
  omega

/-- All of the waits together, in thousandths of a second. -/
theorem pauses_together :
    pauseOf 0 + pauseOf 1 + pauseOf 2 + pauseOf 3 + pauseOf 4 = 34100 := by
  decide
