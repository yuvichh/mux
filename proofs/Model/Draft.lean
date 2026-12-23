-- What is proven about `model::draft`.
--
-- `step` says what a mount does with the draft of a file that somebody
-- writes to, when it is told that the file was closed, is to be saved, or
-- is open nowhere any more.
--
-- `step` is not shown a file. It is told whether something was written that
-- the place does not have, whether the place has the file at all, and
-- whether it was removed. That these are told as they are is tested.
--
--   * What was written is never thrown away, unless the file was removed.
--     It is saved whenever anybody closes the file, and if that cannot be
--     done at the last chance it is put aside.
--   * A file that was removed is never saved, so it does not come back.
--   * Nothing is saved that the place has already: once a draft is saved it
--     is not saved again before something is written.
--   * When nobody has the file open any more, the draft is not left waiting.
--   * None of these can fail.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

/-- The place does not have all that is in the draft, and is to have it. -/
def Unsaved (it : draft.Draft) : Prop :=
  it.gone = false ∧ (it.written = true ∨ it.new = true)

/-- What `step` gives. It cannot fail. -/
@[step]
theorem draft.step.spec (it : draft.Draft) (moment : draft.Moment) :
    draft.step it moment ⦃ r =>
      (r = draft.Step.Save ↔
        Unsaved it ∧ (it.written = true ∨ moment ≠ draft.Moment.Closed)) ∧
      (r = draft.Step.Drop ↔ moment = draft.Moment.Left ∧ ¬ Unsaved it) ⦄ := by
  obtain ⟨written, new, gone⟩ := it
  unfold draft.step Unsaved
  cases written <;> cases new <;> cases gone <;> cases moment <;> simp

/-- What `saved` gives. It cannot fail. -/
@[step]
theorem draft.saved.spec (it : draft.Draft) :
    draft.saved it ⦃ r => r.written = false ∧ r.new = false ∧ r.gone = it.gone ⦄ := by
  unfold draft.saved
  simp

/-- What `is_put_aside` gives. It cannot fail. -/
@[step]
theorem draft.is_put_aside.spec (it : draft.Draft) :
    draft.is_put_aside it ⦃ r => r = true ↔ it.written = true ∧ it.gone = false ⦄ := by
  obtain ⟨written, new, gone⟩ := it
  unfold draft.is_put_aside
  cases written <;> cases gone <;> simp

/-- What was written is thrown away only if the file was removed. -/
theorem draft.step.drops_nothing_written (it : draft.Draft) (moment : draft.Moment)
    (written : it.written = true) (there : it.gone = false) :
    draft.step it moment = ok draft.Step.Save := by
  obtain ⟨_, new, _⟩ := it
  simp only at written there
  subst written there
  unfold draft.step
  simp

/-- If what was written cannot be saved, it is put aside. -/
theorem draft.is_put_aside.what_was_written (it : draft.Draft)
    (written : it.written = true) (there : it.gone = false) :
    draft.is_put_aside it = ok true := by
  obtain ⟨_, new, _⟩ := it
  simp only at written there
  subst written there
  unfold draft.is_put_aside
  simp

/-- A file that was removed does not come back. -/
theorem draft.step.saves_nothing_gone (it : draft.Draft) (moment : draft.Moment)
    (gone : it.gone = true) : draft.step it moment ≠ ok draft.Step.Save := by
  intro h
  have spec := draft.step.spec it moment
  rw [h] at spec
  simp only [WP.spec_ok] at spec
  have := (spec.1.mp trivial).1.1
  simp [gone] at this

/-- What was just saved is not saved again. -/
theorem draft.step.saves_once (it after : draft.Draft) (moment : draft.Moment)
    (h : draft.saved it = ok after) : draft.step after moment ≠ ok draft.Step.Save := by
  intro again
  have done := draft.saved.spec it
  rw [h] at done
  have spec := draft.step.spec after moment
  rw [again] at spec
  simp only [WP.spec_ok] at done spec
  have := (spec.1.mp trivial).1.2
  simp [done.1, done.2.1] at this

/-- Once nobody has the file open, its draft does not wait. -/
theorem draft.step.ends (it : draft.Draft) :
    draft.step it draft.Moment.Left ≠ ok draft.Step.Wait := by
  obtain ⟨written, new, gone⟩ := it
  unfold draft.step
  cases written <;> cases new <;> cases gone <;> simp
