-- What is proven about `model::fresh`.
--
-- `look` says what is done with a listing that somebody wants to see. It is
-- told how old the listing is and how long it took to make, both in
-- milliseconds. That these are measured right is tested.
--
--   * A listing is shown as it is for a second at the least, and for ten
--     times as long as it took. So listing again and again takes no more
--     than a tenth of the time.
--   * After that it is always made again, whether that is waited for or not.
--   * It is waited for only if that takes less than somebody has patience for,
--     or no more than a thousandth of its age.
--   * Whoever sees one without waiting sees none that is older than a thousand
--     times as long as it took.
--   * None of these can fail, whatever the numbers are.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

/-- What `lasts` gives. It cannot fail, and nothing overflows. -/
@[step]
theorem fresh.lasts.spec (took : U64) :
    fresh.lasts took ⦃ r =>
      r.val = min (max 1000 (took.val * 10)) U64.max ⦄ := by
  unfold fresh.lasts
  have largest : (core.num.U64.MAX).val = U64.max := by
    simp [core.num.U64.MAX, U64.rMax, U64.max_eq]
  step*
  all_goals scalar_tac

/-- What `look` gives. It cannot fail. -/
@[step]
theorem fresh.look.spec (age took patience : U64) :
    fresh.look age took patience ⦃ r =>
      (r = fresh.Fresh.Right ↔ age.val < min (max 1000 (took.val * 10)) U64.max) ∧
      (r = fresh.Fresh.Again → took.val < patience.val ∨ took.val * 1000 ≤ age.val) ∧
      (r = fresh.Fresh.Meanwhile → patience.val ≤ took.val ∧ age.val < took.val * 1000) ⦄ := by
  unfold fresh.look
  step*

/-- A listing that is made again whenever it may be takes no more than a
tenth of the time. -/
theorem fresh.look.is_seldom (age took patience : U64) (r : fresh.Fresh)
    (h : fresh.look age took patience = ok r) (again : r ≠ fresh.Fresh.Right)
    (fits : took.val * 10 ≤ U64.max) : took.val * 10 ≤ age.val := by
  have spec := fresh.look.spec age took patience
  rw [h] at spec
  simp only [WP.spec_ok] at spec
  have := mt spec.1.mpr again
  scalar_tac

/-- What is shown without waiting is a second old at the most, or a thousand
times as old as it took. -/
theorem fresh.look.is_not_old (age took patience : U64) (r : fresh.Fresh)
    (h : fresh.look age took patience = ok r) (shown : r ≠ fresh.Fresh.Again) :
    age.val < max 1000 (took.val * 1000) := by
  have spec := fresh.look.spec age took patience
  rw [h] at spec
  simp only [WP.spec_ok] at spec
  cases r with
  | Right => have := spec.1.mp rfl; scalar_tac
  | Again => exact absurd rfl shown
  | Meanwhile => have := spec.2.2 rfl; scalar_tac
