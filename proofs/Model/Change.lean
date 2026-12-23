-- What is proven about `model::change`.
--
-- Somebody asks over the web for a file to be saved, a folder to be made,
-- or something to be removed, moved or copied. Four functions decide
-- whether that is done. They are told what is there, and what stands in the
-- way: a lock of somebody else, and the conditions of the request.
--
--   * None of the four can fail.
--   * Each says that it is to be done exactly when it can be and nothing
--     stands in the way. For a file that is: there is a folder for it, and
--     no folder in its place. For a folder: there is one to put it in, and
--     nothing is there. For what is removed: it is there. For what is moved
--     or copied: it is there, it is not brought to where it is or into
--     itself, and what is in its place may be removed for it.
--   * So nothing that is locked by somebody else is changed, and nothing of
--     which the request says that it must be another version, or none.
--   * "Something new is there" is said exactly when nothing was there
--     before, so a client that asks for a new file learns if it wrote over
--     one.
--   * What is moved or copied never replaces something without leave.
--   * Somebody else's lock is blamed only if there is one.
--   * A lock is on what was locked, on what lies right in it if that would
--     add a name or take one away, and on nothing that lies apart. One that
--     is on all that lies in a folder is on whatever would change there.
module
public import Aeneas
public import Model.Object
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

open change object

deriving instance DecidableEq for change.There
deriving instance DecidableEq for change.Verdict

/-- Neither a lock nor a condition stands in the way at `spot`. -/
def Free (spot : Spot) : Prop :=
  spot.locked = false ∧ spot.«only» ≠ .Different ∧ spot.held ≠ .Same

/-- The verdict is that it is to be done. -/
def Goes (verdict : Verdict) : Prop := verdict = .Made ∨ verdict = .Done

/-- What is true of every verdict on `spot` that says what `allowed` stands
for: it is to be done exactly when that is so and nothing is in the way, and
what it says of what was there is right. -/
def Fair (spot : Spot) (allowed : Prop) (verdict : Verdict) : Prop :=
  (Goes verdict ↔ allowed ∧ Free spot) ∧
  (verdict = .Made → spot.there = .Nothing) ∧
  (verdict = .Done → spot.there ≠ .Nothing) ∧
  (verdict = .Locked → spot.locked = true)

/-- A file is saved exactly when there is a folder for it, no folder is in
its place, and nothing stands in the way. -/
theorem a_file_is_saved_exactly_when_it_can_be (spot : Spot) :
    ∃ v, change.save spot = ok v ∧
      Fair spot (spot.in_folder = true ∧ spot.there ≠ .Folder) v := by
  obtain ⟨there, in_folder, locked, first, second⟩ := spot
  unfold change.save change.unless_kept Fair Goes Free
  cases there <;> cases in_folder <;> cases locked <;> cases first <;> cases second <;> simp

/-- A folder is made exactly when there is one to put it in, nothing is in
its place, and nothing stands in the way. -/
theorem a_folder_is_made_exactly_when_it_can_be (spot : Spot) :
    ∃ v, change.make_folder spot = ok v ∧
      Fair spot (spot.in_folder = true ∧ spot.there = .Nothing) v := by
  obtain ⟨there, in_folder, locked, first, second⟩ := spot
  unfold change.make_folder change.unless_kept Fair Goes Free
  cases there <;> cases in_folder <;> cases locked <;> cases first <;> cases second <;> simp

/-- Something is removed exactly when it is there and nothing stands in the
way. -/
theorem something_is_removed_exactly_when_it_can_be (spot : Spot) :
    ∃ v, change.remove spot = ok v ∧ Fair spot (spot.there ≠ .Nothing) v := by
  obtain ⟨there, in_folder, locked, first, second⟩ := spot
  unfold change.remove change.unless_kept Fair Goes Free
  cases there <;> cases in_folder <;> cases locked <;> cases first <;> cases second <;> simp

/-- Something is moved or copied exactly when it is there, there is a folder
for it apart from itself, what is in its place may be removed for it, and
nothing stands in the way. -/
theorem something_is_brought_exactly_when_it_can_be
    (source : There) (spot : Spot) (apart over : Bool) :
    ∃ v, change.bring source spot apart over = ok v ∧
      Fair spot (source ≠ .Nothing ∧ apart = true ∧ spot.in_folder = true ∧
        (spot.there = .Nothing ∨ over = true)) v := by
  obtain ⟨there, in_folder, locked, first, second⟩ := spot
  unfold change.bring change.unless_kept Fair Goes Free
  -- Most of what may be there decides it before anything stands in the way.
  cases source <;> cases apart <;> cases over <;> cases in_folder <;> cases there <;>
    first
      | (simp; done)
      | (cases locked <;> cases first <;> cases second <;> simp)

/-- What is there is never replaced by what is moved or copied unless the
request gives leave to. -/
theorem nothing_is_replaced_without_leave
    (source : There) (spot : Spot) (apart : Bool) (v : Verdict)
    (hthere : spot.there ≠ .Nothing)
    (h : change.bring source spot apart false = ok v) : ¬ Goes v := by
  obtain ⟨w, hw, hfair, -⟩ := something_is_brought_exactly_when_it_can_be source spot apart false
  rw [h, Result.ok.injEq] at hw
  subst hw
  intro hgoes
  obtain ⟨⟨-, -, -, hleave⟩, -⟩ := hfair.mp hgoes
  simp [hthere] at hleave

/-- Whether what is locked is, or has in it, what would change. -/
def Covers : Lies → Prop
  | .Here | .Holds | .Above => True
  | .Apart | .Below => False

/-- A lock on all that lies in a folder is on whatever would change there. It
is on what it lies in only if all of that changes, and never on what lies
apart. -/
theorem a_deep_lock_is_on_all_that_lies_in_it (lies : Lies) (adds whole : Bool) :
    ∃ b, change.bars lies true adds whole = ok b ∧
      (b = true ↔ Covers lies ∨ (lies = .Below ∧ whole = true)) := by
  cases lies <;> cases adds <;> cases whole <;> simp [change.bars, Covers]

/-- A lock on one thing is on that, on a change to which names lie right in
it, and on a change to all of what it lies in. -/
theorem a_plain_lock_is_on_one_thing (lies : Lies) (adds whole : Bool) :
    ∃ b, change.bars lies false adds whole = ok b ∧
      (b = true ↔ lies = .Here ∨ (lies = .Holds ∧ adds = true) ∨
        (lies = .Below ∧ whole = true)) := by
  cases lies <;> cases adds <;> cases whole <;> simp [change.bars]

end model
