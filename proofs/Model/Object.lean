-- What is proven about `model::object`.
--
-- A place in a store of objects acts on what the store answers. Two things
-- are decided here: whether an object is still the one that was found, and
-- what is done with each file as a place is made ready to be written to.
--
-- Neither is shown a store. `still_is` is told, of each thing that tells
-- one version of an object from another, whether two answers gave it and
-- whether they gave the same. `ask` and `start` are told what this machine
-- holds of a file. These theorems are about any answers and any file of
-- which they were told the truth.
--
--   * An object is taken for the one that was found exactly when it is an
--     object, of the same size, and nothing that both answers give differs.
--     What only one answer gives is held against nothing.
--   * A file is sent as the place is made ready only if it is whole on this
--     machine: it has no bytes, or an earlier run made all of it ready.
--   * A file is taken as being in the store only if the store was asked,
--     and said yes.
--   * The store is asked to read an object back only for a file whose every
--     chunk can be checked and of which this machine holds nothing.
--   * What this machine holds a part of is carried on with, and the store
--     is not asked about it: what is half made here is never given up for
--     what the store has.
--   * A file with no bytes that the store has is found there and not sent,
--     so a place that is made ready a second time sends nothing.
--   * A file is fetched only if this machine holds none of it and the store
--     has not been found to hold it right.
--   * An answer to no question changes nothing.
--   * None of the three can fail.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

open object

deriving instance DecidableEq for object.Told

/-! ## Whether an object is still the one that was found -/

/-- What `still_is` is told about one thing that two answers may give: a
tag, or a time. An answer that does not give it is `none`. -/
def toldOf {T : Type} [DecidableEq T] : Option T → Option T → Told
  | some a, some b => if a = b then Told.Same else Told.Different
  | _, _ => Told.Unsaid

/-- Nothing that both answers give differs: where each gives the thing,
they give the same. -/
def Agree {T : Type} (was now : Option T) : Prop :=
  ∀ a b, was = some a → now = some b → a = b

/-- `still_is` cannot fail. -/
theorem object.still_is.total (is_object same_size : Bool) (tag time : Told) :
    ∃ r, object.still_is is_object same_size tag time = ok r := by
  unfold object.still_is object.differs
  cases is_object <;> cases same_size <;> cases tag <;> cases time <;> simp

/-- Two answers are told to differ exactly when they do not agree. -/
theorem toldOf_different_iff {T : Type} [DecidableEq T] (was now : Option T) :
    toldOf was now = Told.Different ↔ ¬ Agree was now := by
  cases was with
  | none => simp [toldOf, Agree]
  | some a =>
    cases now with
    | none => simp [toldOf, Agree]
    | some c => by_cases hac : a = c <;> simp [toldOf, Agree, hac]

/-- What `still_is` gives back, for anything it is told. -/
theorem object.still_is.eq (is_object same_size : Bool) (tag time : Told) :
    object.still_is is_object same_size tag time
      = ok (is_object && same_size && decide (tag ≠ Told.Different) &&
          decide (time ≠ Told.Different)) := by
  unfold object.still_is object.differs
  cases is_object <;> cases same_size <;> cases tag <;> cases time <;> simp

/-- An object is taken for the one that was found exactly when it is an
object, of the same size, and nothing that both answers give differs. -/
theorem the_one_found_exactly_when_nothing_both_give_differs
    {T U : Type} [DecidableEq T] [DecidableEq U]
    (is_object same_size : Bool) (tag_was tag_now : Option T) (time_was time_now : Option U)
    (r : Bool)
    (h : object.still_is is_object same_size (toldOf tag_was tag_now)
      (toldOf time_was time_now) = ok r) :
    r = true ↔
      is_object = true ∧ same_size = true ∧ Agree tag_was tag_now ∧ Agree time_was time_now := by
  rw [object.still_is.eq] at h
  have hr : r = (is_object && same_size && decide (toldOf tag_was tag_now ≠ Told.Different) &&
      decide (toldOf time_was time_now ≠ Told.Different)) := by
    simpa using h.symm
  subst hr
  simp [toldOf_different_iff, and_assoc]

/-- What only one of the two answers gives is held against nothing: an
object whose tag is given once is the one found, if all else is the
same. -/
theorem what_one_answer_gives_alone_is_held_against_nothing
    (is_object same_size : Bool) (time : Told) :
    object.still_is is_object same_size Told.Unsaid time
      = object.still_is is_object same_size Told.Same time := by
  unfold object.still_is object.differs
  cases is_object <;> cases same_size <;> cases time <;> simp

/-! ## What is done with a file as a place is made ready -/

/-- `ask` cannot fail. -/
theorem object.ask.total (known : Known) : ∃ q, object.ask known = ok q := by
  unfold object.ask
  obtain ⟨empty, here, vouched⟩ := known
  cases empty <;> cases here <;> cases vouched <;> simp

/-- `start` cannot fail. -/
theorem object.start.total (known : Known) (yes : Bool) :
    ∃ s, object.start known yes = ok s := by
  unfold object.start
  obtain ⟨empty, here, vouched⟩ := known
  cases empty <;> cases here <;> cases vouched <;> cases yes <;> simp

/-- A file is sent as the place is made ready only if it is whole on this
machine: it has no bytes and the store said it has none, or an earlier run
made all of it ready here. -/
theorem sent_only_if_it_is_whole_on_this_machine (known : Known) (yes : Bool)
    (h : object.start known yes = ok Start.Send) :
    (known.empty = true ∧ yes = false) ∨ (known.empty = false ∧ known.here = Here.Whole) := by
  unfold object.start at h
  obtain ⟨empty, here, vouched⟩ := known
  cases empty <;> cases here <;> cases vouched <;> cases yes <;> simp at h ⊢

/-- A file is taken as being in the store only if the store was asked, and
said yes. -/
theorem found_only_if_the_store_was_asked_and_said_yes (known : Known) (yes : Bool)
    (h : object.start known yes = ok Start.Found) :
    yes = true ∧ object.ask known ≠ ok Ask.Nothing := by
  unfold object.start at h
  unfold object.ask
  obtain ⟨empty, here, vouched⟩ := known
  cases empty <;> cases here <;> cases vouched <;> cases yes <;> simp at h ⊢

/-- The store is asked to read an object back only for a file that has
bytes, whose every chunk can be checked, and of which this machine holds
nothing. -/
theorem read_back_only_what_can_be_checked_and_is_not_here (known : Known)
    (h : object.ask known = ok Ask.WhetherRight) :
    known.empty = false ∧ known.here = Here.Nothing ∧ known.vouched = true := by
  unfold object.ask at h
  obtain ⟨empty, here, vouched⟩ := known
  cases empty <;> cases here <;> cases vouched <;> simp at h ⊢

/-- What this machine holds a part of is carried on with, and the store is
not asked about it, whatever it would have answered. -/
theorem what_is_partly_here_is_carried_on_with (known : Known) (yes : Bool)
    (hbytes : known.empty = false) (hpart : known.here = Here.Part) :
    object.ask known = ok Ask.Nothing ∧ object.start known yes = ok Start.CarryOn := by
  unfold object.ask object.start
  obtain ⟨empty, here, vouched⟩ := known
  simp at hbytes hpart
  subst hbytes hpart
  cases vouched <;> cases yes <;> simp

/-- A file with no bytes is sent if the store has none for it, and found
there if it has. So it is sent once, and a place that is made ready a second
time sends nothing. -/
theorem a_file_with_no_bytes_is_sent_once (known : Known)
    (hempty : known.empty = true) :
    object.ask known = ok Ask.WhetherThere ∧
      object.start known false = ok Start.Send ∧
      object.start known true = ok Start.Found := by
  unfold object.ask object.start
  obtain ⟨empty, here, vouched⟩ := known
  simp at hempty
  subst hempty
  simp

/-- A file is fetched only if it has bytes, this machine holds none of
them, and the store has not been found to hold it right. -/
theorem fetched_only_if_nothing_of_it_is_held (known : Known) (yes : Bool)
    (h : object.start known yes = ok Start.Fetch) :
    known.empty = false ∧ known.here = Here.Nothing ∧
      (known.vouched = false ∨ yes = false) := by
  unfold object.start at h
  obtain ⟨empty, here, vouched⟩ := known
  cases empty <;> cases here <;> cases vouched <;> cases yes <;> simp at h ⊢

/-- An answer to no question changes nothing. -/
theorem an_answer_to_no_question_changes_nothing (known : Known)
    (h : object.ask known = ok Ask.Nothing) :
    object.start known true = object.start known false := by
  unfold object.ask at h
  unfold object.start
  obtain ⟨empty, here, vouched⟩ := known
  cases empty <;> cases here <;> cases vouched <;> simp at h ⊢

end model
