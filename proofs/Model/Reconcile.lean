-- The decision uses the digests supplied by the caller. These proofs
-- cover deletion propagation, conflict detection and conflict resolution,
-- independent of the storage provider.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model.mirror.reconcile

theorem equal_kept (a b : State) (del : Bool) : decide a b true del = ok Action.Keep := by
  simp [decide]

theorem differing_edits_stop (del : Bool) :
    decide State.Changed State.Changed false del = ok Action.Conflict := by
  simp [decide]

theorem delete_vs_edit_conflicts :
    decide State.Deleted State.Changed false true = ok Action.Conflict ∧
    decide State.Changed State.Deleted false true = ok Action.Conflict := by
  simp [decide]

theorem to_left_iff (a b : State) (same del : Bool) :
    decide a b same del = ok Action.ToLeft ↔
      same = false ∧
      ((a = State.Absent ∧ (b = State.Original ∨ b = State.Changed)) ∨
       (a = State.Original ∧ b = State.Changed) ∨
       (del = false ∧ a = State.Deleted ∧ (b = State.Original ∨ b = State.Changed))) := by
  cases a <;> cases b <;> cases same <;> cases del <;> simp [decide]

theorem to_right_iff (a b : State) (same del : Bool) :
    decide a b same del = ok Action.ToRight ↔
      same = false ∧
      ((b = State.Absent ∧ (a = State.Original ∨ a = State.Changed)) ∨
       (b = State.Original ∧ a = State.Changed) ∨
       (del = false ∧ b = State.Deleted ∧ (a = State.Original ∨ a = State.Changed))) := by
  cases a <;> cases b <;> cases same <;> cases del <;> simp [decide]

theorem delete_left_iff (a b : State) (same del : Bool) :
    decide a b same del = ok Action.DeleteLeft ↔
      same = false ∧ del = true ∧ a = State.Original ∧ b = State.Deleted := by
  cases a <;> cases b <;> cases same <;> cases del <;> simp [decide]

theorem delete_right_iff (a b : State) (same del : Bool) :
    decide a b same del = ok Action.DeleteRight ↔
      same = false ∧ del = true ∧ a = State.Deleted ∧ b = State.Original := by
  cases a <;> cases b <;> cases same <;> cases del <;> simp [decide]

theorem conflict_iff (a b : State) (same del : Bool) :
    decide a b same del = ok Action.Conflict ↔
      same = false ∧
      ((a = State.Changed ∧ b = State.Changed) ∨
       (a = State.Original ∧ b = State.Original) ∨
       (del = true ∧ ((a = State.Deleted ∧ b = State.Changed) ∨
                      (a = State.Changed ∧ b = State.Deleted)))) := by
  cases a <;> cases b <;> cases same <;> cases del <;> simp [decide]

theorem keep_iff (a b : State) (same del : Bool) :
    decide a b same del = ok Action.Keep ↔
      same = true ∨
      ((a = State.Absent ∨ a = State.Deleted) ∧ (b = State.Absent ∨ b = State.Deleted)) := by
  cases a <;> cases b <;> cases same <;> cases del <;> simp [decide]

theorem total (a b : State) (same del : Bool) : ∃ act, decide a b same del = ok act := by
  cases a <;> cases b <;> cases same <;> cases del <;> simp [decide]

/-- Reversing the folders reverses exactly the transfer or deletion direction. -/
def reverse : Action → Action
  | .ToLeft => .ToRight
  | .ToRight => .ToLeft
  | .DeleteLeft => .DeleteRight
  | .DeleteRight => .DeleteLeft
  | .Keep => .Keep
  | .Conflict => .Conflict

theorem symmetric (a b : State) (same del : Bool) (act : Action)
    (h : decide a b same del = ok act) : decide b a same del = ok (reverse act) := by
  cases a <;> cases b <;> cases same <;> cases del <;> simp [decide] at h <;> subst act <;> rfl

-- At a single path, a missing digest stands for an absent file.
variable {D : Type} [DecidableEq D]

def relative (now base : Option D) : State :=
  match now, base with
  | none, none => .Absent
  | none, some _ => .Deleted
  | some x, some b => if x = b then .Original else .Changed
  | some _, none => .Changed

theorem missing_iff (now base : Option D) :
    (relative now base = .Absent ∨ relative now base = .Deleted) ↔ now = none := by
  cases now <;> cases base <;> simp [relative]
  split_ifs <;> simp

def choose (l r base : Option D) (del : Bool) :=
  decide (relative l base) (relative r base) (if l = r then true else false) del

/-- The result of carrying out a decision with faithful reads, writes and deletes. -/
def after (act : Action) (l r : Option D) : Option D × Option D :=
  match act with
  | .ToLeft => (r, r)
  | .ToRight => (l, l)
  | .DeleteLeft => (none, r)
  | .DeleteRight => (l, none)
  | .Keep | .Conflict => (l, r)

theorem converge (l r base : Option D) (del : Bool) (act : Action)
    (h : choose l r base del = ok act) (done : act ≠ .Conflict) :
    (after act l r).1 = (after act l r).2 := by
  cases act with
  | ToLeft | ToRight => rfl
  | Conflict => contradiction
  | DeleteLeft =>
    have rule := (delete_left_iff _ _ _ _).mp h
    have hr : r = none := (missing_iff r base).mp (Or.inr rule.2.2.2)
    simp [after, hr]
  | DeleteRight =>
    have rule := (delete_right_iff _ _ _ _).mp h
    have hl : l = none := (missing_iff l base).mp (Or.inr rule.2.2.1)
    simp [after, hl]
  | Keep =>
    rcases (keep_iff _ _ _ _).mp h with same | ⟨a, b⟩
    · simpa [after] using same
    · exact ((missing_iff l base).mp a).trans ((missing_iff r base).mp b).symm

theorem idempotent (l r base : Option D) (del : Bool) (act : Action)
    (h : choose l r base del = ok act) (done : act ≠ .Conflict) :
    choose (after act l r).1 (after act l r).2 (after act l r).1 del = ok Action.Keep := by
  rw [converge l r base del act h done]
  simp [choose, equal_kept]

/-- An edit on either side survives even when deletion propagation is enabled. -/
theorem preserve_edits (l r base : Option D) (del : Bool) (act : Action)
    (h : choose l r base del = ok act) :
    (l ≠ none → l ≠ base → (after act l r).1 = l) ∧
    (r ≠ none → r ≠ base → (after act l r).2 = r) := by
  cases act with
  | Keep | Conflict => simp [after]
  | ToLeft =>
    refine ⟨fun present changed => ?_, fun _ _ => rfl⟩
    have rule := (to_left_iff _ _ _ _).mp h
    cases l with
    | none => contradiction
    | some x =>
      cases base with
      | none => simp [relative] at rule
      | some b =>
        have hne : x ≠ b := fun eq => changed (congrArg some eq)
        simp [relative, hne] at rule
  | ToRight =>
    refine ⟨fun _ _ => rfl, fun present changed => ?_⟩
    have rule := (to_right_iff _ _ _ _).mp h
    cases r with
    | none => contradiction
    | some x =>
      cases base with
      | none => simp [relative] at rule
      | some b =>
        have hne : x ≠ b := fun eq => changed (congrArg some eq)
        simp [relative, hne] at rule
  | DeleteLeft =>
    refine ⟨fun present changed => ?_, fun _ _ => rfl⟩
    have rule := (delete_left_iff _ _ _ _).mp h
    cases l with
    | none => contradiction
    | some x =>
      cases base with
      | none => simp [relative] at rule
      | some b =>
        have hne : x ≠ b := fun eq => changed (congrArg some eq)
        simp [relative, hne] at rule
  | DeleteRight =>
    refine ⟨fun _ _ => rfl, fun present changed => ?_⟩
    have rule := (delete_right_iff _ _ _ _).mp h
    cases r with
    | none => contradiction
    | some x =>
      cases base with
      | none => simp [relative] at rule
      | some b =>
        have hne : x ≠ b := fun eq => changed (congrArg some eq)
        simp [relative, hne] at rule

/-- Without deletion propagation, no existing file is ever deleted. -/
theorem no_unrequested_deletion (l r base : Option D) (act : Action)
    (h : choose l r base false = ok act) :
    (l ≠ none → (after act l r).1 ≠ none) ∧
    (r ≠ none → (after act l r).2 ≠ none) := by
  cases act with
  | Keep | Conflict => simp [after]
  | ToLeft =>
    have rule := (to_left_iff _ _ _ _).mp h
    have hr : r ≠ none := by
      intro hnone
      have hm := (missing_iff r base).mpr hnone
      rcases hm with h' | h' <;> simp [h'] at rule
    simp [after, hr]
  | ToRight =>
    have rule := (to_right_iff _ _ _ _).mp h
    have hl : l ≠ none := by
      intro hnone
      have hm := (missing_iff l base).mpr hnone
      rcases hm with h' | h' <;> simp [h'] at rule
    simp [after, hl]
  | DeleteLeft =>
    have rule := (delete_left_iff _ _ _ _).mp h
    simp at rule
  | DeleteRight =>
    have rule := (delete_right_iff _ _ _ _).mp h
    simp at rule

/-- Content disappears only when the other side deleted it and this copy is unchanged. -/
theorem only_deleted_if_removed (l r base : Option D) (del : Bool) (act : Action)
    (h : choose l r base del = ok act) :
    (l ≠ none → (after act l r).1 = none → r = none ∧ l = base) ∧
    (r ≠ none → (after act l r).2 = none → l = none ∧ r = base) := by
  cases act with
  | Keep | Conflict =>
    constructor <;> (intro hne heq; exact absurd heq hne)
  | ToLeft =>
    constructor
    · intro _ hr
      have rule := (to_left_iff _ _ _ _).mp h
      have hm := (missing_iff r base).mpr hr
      rcases hm with h' | h' <;> simp [h'] at rule
    · intro hne heq
      exact absurd heq hne
  | ToRight =>
    constructor
    · intro hne heq
      exact absurd heq hne
    · intro _ hl
      have rule := (to_right_iff _ _ _ _).mp h
      have hm := (missing_iff l base).mpr hl
      rcases hm with h' | h' <;> simp [h'] at rule
  | DeleteLeft =>
    constructor
    · intro hl _
      have rule := (delete_left_iff _ _ _ _).mp h
      have hr : r = none := (missing_iff r base).mp (Or.inr rule.2.2.2)
      cases l with
      | none => contradiction
      | some x =>
        cases base with
        | none => simp [relative] at rule
        | some b =>
          by_cases heq : x = b
          · exact ⟨hr, congrArg some heq⟩
          · simp [relative, heq] at rule
    · intro hne heq
      exact absurd heq hne
  | DeleteRight =>
    constructor
    · intro hne heq
      exact absurd heq hne
    · intro hr _
      have rule := (delete_right_iff _ _ _ _).mp h
      have hl : l = none := (missing_iff l base).mp (Or.inr rule.2.2.1)
      cases r with
      | none => contradiction
      | some x =>
        cases base with
        | none => simp [relative] at rule
        | some b =>
          by_cases heq : x = b
          · exact ⟨hl, congrArg some heq⟩
          · simp [relative, heq] at rule

-- Conflict resolution proofs.

def flip_policy : Conflict → Conflict
  | .Left => .Right
  | .Right => .Left
  | other => other

def flip_order : Order → Order
  | .LeftGreater => .RightGreater
  | .RightGreater => .LeftGreater
  | .EqualOrUnknown => .EqualOrUnknown

def reverse_resolution : Resolution → Resolution
  | .KeepLeft => .KeepRight
  | .KeepRight => .KeepLeft
  | .DeleteLeft => .DeleteRight
  | .DeleteRight => .DeleteLeft
  | .KeepBoth => .KeepBoth
  | .Stop => .Stop

theorem resolve_total (p : Conflict) (lp rp : Bool) (ord : Order) :
    ∃ res, resolve p lp rp ord = ok res := by
  cases p <;> cases lp <;> cases rp <;> cases ord <;> simp [resolve]

theorem resolve_symmetric (p : Conflict) (lp rp : Bool) (ord : Order) (res : Resolution)
    (h : resolve p lp rp ord = ok res) :
    resolve (flip_policy p) rp lp (flip_order ord) = ok (reverse_resolution res) := by
  cases p <;> cases lp <;> cases rp <;> cases ord <;>
    simp [resolve, flip_policy, flip_order] at h ⊢ <;> subst res <;> rfl

/-- Resolution never copies from an absent side or deletes an absent side. -/
theorem resolve_sound (p : Conflict) (lp rp : Bool) (ord : Order) (res : Resolution)
    (h : resolve p lp rp ord = ok res) :
    (res = .KeepLeft → lp = true) ∧
    (res = .KeepRight → rp = true) ∧
    (res = .KeepBoth → lp = true ∧ rp = true) ∧
    (res = .DeleteLeft → lp = true ∧ rp = false) ∧
    (res = .DeleteRight → lp = false ∧ rp = true) := by
  cases p <;> cases lp <;> cases rp <;> cases ord <;>
    simp [resolve] at h <;> subst res <;> simp

/-- Only explicit side-winning policies (`Left` / `Right`) can delete on conflict. -/
theorem resolve_only_explicit_deletes (p : Conflict) (lp rp : Bool) (ord : Order) (res : Resolution)
    (h : resolve p lp rp ord = ok res) :
    (res = .DeleteLeft → p = .Right) ∧
    (res = .DeleteRight → p = .Left) := by
  cases p <;> cases lp <;> cases rp <;> cases ord <;>
    simp [resolve] at h <;> subst res <;> simp

end model.mirror.reconcile
