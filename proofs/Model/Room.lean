-- What is proven about `model::room`.
--
-- It works out how much room a place has from what the place says of it.
--
--   * Blocks are counted in bytes exactly, or not at all if no number is as
--     large.
--   * What is used and what is free are all there is, exactly, or nothing is
--     said if no number is as large.
--   * What is left is what there is without what is used, and nothing where
--     more is used than there is.
--   * Something is worked out only if both numbers that it takes are known.
--   * None of it can fail: no sum and no product is too large, and nothing
--     is divided by zero.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

/-- What `times` gives: the product, if there is such a number. It cannot
fail. -/
theorem room.times.spec (blocks size : U64) :
    room.times blocks size ⦃ r =>
      (∀ bytes, r = some bytes → bytes.val = blocks.val * size.val) ∧
      (r = none ↔ U64.max < blocks.val * size.val) ⦄ := by
  unfold room.times
  have top : (core.num.U64.MAX).val = U64.max := by simp [U64.rMax, U64.max, U64.numBits]
  generalize core.num.U64.MAX = most at *
  split
  case isTrue some =>
    have some : 0 < size.val := by scalar_tac
    step as ⟨i, share⟩
    split
    case isTrue many =>
      have many : most.val / size.val < blocks.val := by rw [← share]; scalar_tac
      have := (Nat.div_lt_iff_lt_mul some).mp many
      simp only [WP.spec_ok]
      refine ⟨fun _ no => (by cases no), fun _ => by omega, fun _ => trivial⟩
    case isFalse few =>
      have few : blocks.val ≤ most.val / size.val := by rw [← share]; scalar_tac
      have := (Nat.le_div_iff_mul_le some).mp few
      step as ⟨bytes, product⟩
      refine ⟨fun _ same => ?_, fun no => (by cases no), fun _ => by omega⟩
      cases same; exact product
  case isFalse none =>
    have none : size.val = 0 := by scalar_tac
    have nothing : blocks.val * size.val = 0 := by rw [none]; exact Nat.mul_zero _
    step as ⟨bytes, product⟩
    refine ⟨fun _ same => ?_, fun no => (by cases no), fun _ => by omega⟩
    cases same; exact product

/-- What `sum` gives: both together, if both are known and there is such a
number. It cannot fail. -/
theorem room.sum.spec (one other : Option U64) :
    room.sum one other ⦃ r =>
      ∀ all, r = some all ↔
        ∃ a b, one = some a ∧ other = some b ∧ all.val = a.val + b.val ⦄ := by
  unfold room.sum
  have top : (core.num.U64.MAX).val = U64.max := by simp [U64.rMax, U64.max, U64.numBits]
  generalize core.num.U64.MAX = most at *
  cases one with
  | none => simp
  | some a =>
    cases other with
    | none => simp
    | some b =>
      step as ⟨i, room⟩
      split
      · simp only [WP.spec_ok]
        intro all
        constructor
        · intro no; cases no
        · intro ⟨x, y, first, second, both⟩
          cases first; cases second
          scalar_tac
      · step as ⟨all, both⟩
        intro other
        constructor
        · intro same; cases same
          exact ⟨a, b, rfl, rfl, both⟩
        · intro ⟨x, y, first, second, same⟩
          cases first; cases second
          have : all = other := by scalar_tac
          rw [this]

/-- What `rest` gives: what there is without the part, and nothing if the
part is more. Something is said if both are known. It cannot fail. -/
theorem room.rest.spec (total part : Option U64) :
    room.rest total part ⦃ r =>
      ∀ left, r = some left ↔
        ∃ t p, total = some t ∧ part = some p ∧ left.val = t.val - p.val ⦄ := by
  unfold room.rest
  cases total with
  | none => simp
  | some t =>
    cases part with
    | none => simp
    | some p =>
      dsimp only
      split
      · simp only [WP.spec_ok]
        intro left
        constructor
        · intro same; cases same
          exact ⟨t, p, rfl, rfl, by scalar_tac⟩
        · intro ⟨x, y, first, second, same⟩
          cases first; cases second
          have : left = 0#u64 := by scalar_tac
          rw [this]
      · step as ⟨i, less⟩
        intro left
        constructor
        · intro same; cases same
          exact ⟨t, p, rfl, rfl, by scalar_tac⟩
        · intro ⟨x, y, first, second, same⟩
          cases first; cases second
          have : i = left := by scalar_tac
          rw [this]

end model
