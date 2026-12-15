-- Exact ACL table bounds, and the conditions for applying a received ACL.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model.artifact.acl_limit

theorem apply.eq (requested same : Bool) :
    apply requested same = ok (requested && same) := by
  cases requested <;> rfl

theorem accepts.eq (idx count : Usize) (eligible defaultsAllowed : Bool) (a d : Usize) :
    accepts idx count eligible defaultsAllowed a d = ok (decide
      (idx < count ∧ eligible = true ∧ a ≤ 65536#usize ∧ d ≤ 65536#usize ∧
       (0#usize < a ∨ 0#usize < d) ∧ (d = 0#usize ∨ defaultsAllowed = true))) := by
  unfold accepts
  split_ifs <;> simp_all

end model.artifact.acl_limit
