-- The decisions for each row of a version 2 manifest. The decoder supplies
-- the sizes of regular files (none for all other kinds), equality of the
-- metadata and digest lists, and membership in the checked alias prefix.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model.artifact.hard_link

/-- Each accepted alias is new and in bounds. Its target is an earlier
non-root entry. The check itself returns normally even for bad indices. -/
theorem indices.eq (prev idx target count : Usize) :
    indices prev idx target count = ok (decide
      (prev < idx ∧ idx < count ∧ 0#usize < target ∧ target < idx)) := by
  unfold indices
  split_ifs <;> simp_all

/-- Both lookups after this check are in range. -/
theorem indices.in_bounds {prev idx target count : Usize}
    (h : indices prev idx target count = ok true) :
    idx < count ∧ target < count := by
  rw [indices.eq] at h
  simp only [Result.ok.injEq, decide_eq_true_eq] at h
  exact ⟨h.2.1, lt_trans h.2.2.2 h.2.1⟩

/-- Exactly two regular files of equal length, with equal metadata and
chunk digests and a direct target, can share one inode. -/
theorem compatible.eq (a b : Option U64) (indirect metadata chunks : Bool) :
    compatible a b indirect metadata chunks = ok
      (a.isSome && decide (a = b) && !indirect && metadata && chunks) := by
  cases a <;> cases b <;> simp [compatible]
  split_ifs <;> simp_all

end model.artifact.hard_link
