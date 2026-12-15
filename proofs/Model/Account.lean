-- A name lookup takes precedence over the sender's numeric ID. The system
-- call's all-ones sentinel cannot be supplied as a fallback account.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model.artifact.account

theorem valid.eq (uid : U32) (len : Usize) (clean : Bool) :
    valid uid len clean = ok (decide
      (uid ≠ 4294967295#u32 ∧ len ≤ 255#usize ∧ clean = true)) := by
  unfold valid
  split_ifs <;> simp_all

theorem resolve.eq (recorded : U32) (found : Option U32) :
    resolve recorded found = ok (found.getD recorded) := by
  cases found <;> rfl

end model.artifact.account
