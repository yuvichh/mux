-- The decision uses the digests supplied by the caller. These proofs
-- cover the choice of direction, independent of the storage provider.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model.mirror.reconcile

theorem equal_kept (a b : State) : decide a b true = ok Action.Keep := by
  simp [decide]

theorem differing_edits_stop :
    decide State.Changed State.Changed false = ok Action.Conflict := by
  simp [decide]

theorem to_left_iff (a b : State) (same : Bool) :
    decide a b same = ok Action.ToLeft ↔
      same = false ∧ ((a = State.Missing ∧ b ≠ State.Missing) ∨
                      (a = State.Original ∧ b = State.Changed)) := by
  cases a <;> cases b <;> cases same <;> simp [decide]

theorem to_right_iff (a b : State) (same : Bool) :
    decide a b same = ok Action.ToRight ↔
      same = false ∧ ((b = State.Missing ∧ a ≠ State.Missing) ∨
                      (b = State.Original ∧ a = State.Changed)) := by
  cases a <;> cases b <;> cases same <;> simp [decide]

theorem conflict_iff (a b : State) (same : Bool) :
    decide a b same = ok Action.Conflict ↔
      same = false ∧ a = b ∧ a ≠ State.Missing := by
  cases a <;> cases b <;> cases same <;> simp [decide]

theorem keep_iff (a b : State) (same : Bool) :
    decide a b same = ok Action.Keep ↔
      same = true ∨ (a = State.Missing ∧ b = State.Missing) := by
  cases a <;> cases b <;> cases same <;> simp [decide]

theorem total (a b : State) (same : Bool) : ∃ act, decide a b same = ok act := by
  cases a <;> cases b <;> cases same <;> simp [decide]

/-- Reversing the folders reverses exactly the transfer direction. -/
def reverse : Action → Action
  | .ToLeft => .ToRight
  | .ToRight => .ToLeft
  | .Keep => .Keep
  | .Conflict => .Conflict

theorem symmetric (a b : State) (same : Bool) (act : Action)
    (h : decide a b same = ok act) : decide b a same = ok (reverse act) := by
  cases a <;> cases b <;> cases same <;> simp [decide] at h <;> subst act <;> rfl

-- At a single path, a missing digest stands for an absent file.
variable {D : Type} [DecidableEq D]

def relative (now base : Option D) : State :=
  if now = none then .Missing else if now = base then .Original else .Changed

theorem missing_iff (now base : Option D) : relative now base = .Missing ↔ now = none := by
  unfold relative
  split_ifs <;> simp_all

def choose (l r base : Option D) :=
  decide (relative l base) (relative r base) (if l = r then true else false)

/-- The result of carrying out a decision with faithful reads and writes. -/
def after (act : Action) (l r : Option D) : Option D × Option D :=
  match act with
  | .ToLeft => (r, r)
  | .ToRight => (l, l)
  | .Keep | .Conflict => (l, r)

theorem converge (l r base : Option D) (act : Action)
    (h : choose l r base = ok act) (done : act ≠ .Conflict) :
    (after act l r).1 = (after act l r).2 := by
  cases act with
  | ToLeft | ToRight => rfl
  | Conflict => contradiction
  | Keep =>
    rcases (keep_iff _ _ _).mp h with same | ⟨a, b⟩
    · simpa [after] using same
    · exact ((missing_iff _ _).mp a).trans ((missing_iff _ _).mp b).symm

theorem idempotent (l r base : Option D) (act : Action)
    (h : choose l r base = ok act) (done : act ≠ .Conflict) :
    choose (after act l r).1 (after act l r).2 (after act l r).1 = ok Action.Keep := by
  rw [converge l r base act h done]
  simp [choose, equal_kept]

/-- An edit on either side survives even when an unresolved conflict stops the sync. -/
theorem preserve_edits (l r base : Option D) (act : Action)
    (h : choose l r base = ok act) :
    (l ≠ none → l ≠ base → (after act l r).1 = l) ∧
    (r ≠ none → r ≠ base → (after act l r).2 = r) := by
  cases act with
  | Keep | Conflict => simp [after]
  | ToLeft =>
    refine ⟨fun present changed => ?_, fun _ _ => rfl⟩
    have rule := (to_left_iff _ _ _).mp h
    simp [relative, present, changed] at rule
  | ToRight =>
    refine ⟨fun _ _ => rfl, fun present changed => ?_⟩
    have rule := (to_right_iff _ _ _).mp h
    simp [relative, present, changed] at rule

end model.mirror.reconcile
