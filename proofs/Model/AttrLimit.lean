-- Exact bounds used for both the table row and its referenced entry.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model.artifact.attr_limit

theorem accepts.eq (idx count : Usize) (allowed : Bool) (key bytes : Usize) :
    accepts idx count allowed key bytes = ok (decide
      (idx < count ∧ allowed = true ∧ 5#usize < key ∧ key ≤ 255#usize ∧ bytes ≤ 65536#usize)) := by
  unfold accepts
  cases allowed <;> split_ifs <;> simp_all

end model.artifact.attr_limit
