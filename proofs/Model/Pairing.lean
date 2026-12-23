-- What is proven about `model::mirror::pairing`.
--
-- `pair_off` is given the files that a sync would add and those that it would
-- remove, by what is known of them without reading them, and says which two
-- may be one file that was moved.
--
--   * The two of a pair are alike.
--   * No file is in two pairs. So none is moved to two places, which would
--     lose it, and no two are moved to one place, which would lose the first.
--   * If the files are given in order, none is left over that has a partner
--     among those that are left over.
--   * None of this can fail, however many files there are.
--
-- That the two of a pair hold the same is not known here. It is found out by
-- their digests, and that this is done is tested.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

open mirror.pairing

/-- What the order of two files is meant to be. -/
def Sooner (a b : Traits) : Prop :=
  a.size.val < b.size.val ∨ (a.size.val = b.size.val ∧
    (a.seconds.val < b.seconds.val ∨ (a.seconds.val = b.seconds.val ∧
      (a.nanos.val < b.nanos.val ∨ (a.nanos.val = b.nanos.val ∧
        a.label.val < b.label.val)))))

theorem not_sooner_than_itself (a : Traits) : ¬ Sooner a a := by
  simp [Sooner]

theorem sooner_trans {a b c : Traits} (h : Sooner a b) (k : ¬ Sooner c b) : Sooner a c := by
  simp only [Sooner] at *
  omega

/-- `precedes` says it, and cannot fail. -/
@[step]
theorem mirror.pairing.precedes.spec (a b : Traits) :
    mirror.pairing.precedes a b ⦃ r => r = true ↔ Sooner a b ⦄ := by
  unfold mirror.pairing.precedes
  simp only [Sooner]
  split
  · simp only [WP.spec_ok, decide_eq_true_eq]
    scalar_tac
  · split
    · simp only [WP.spec_ok, decide_eq_true_eq]
      scalar_tac
    · split <;> simp only [WP.spec_ok, decide_eq_true_eq] <;> scalar_tac

/-- Two files of which neither comes first are alike. -/
theorem alike_if_neither_is_first {a b : Traits} (h : ¬ Sooner a b) (k : ¬ Sooner b a) :
    a = b := by
  obtain ⟨ s, t, n, l ⟩ := a
  obtain ⟨ s', t', n', l' ⟩ := b
  simp only [Sooner] at h k
  simp only [Traits.mk.injEq]
  refine ⟨ ?_, ?_, ?_, ?_ ⟩ <;> scalar_tac

/-- The two of every pair are alike, and both come after the two of the pair
before. -/
def AllAlike (added removed : List Traits) (pairs : List (Usize × Usize)) : Prop :=
  (∀ p ∈ pairs, ∃ t, added[p.1.val]? = some t ∧ removed[p.2.val]? = some t) ∧
  pairs.Pairwise (fun p q => p.1.val < q.1.val ∧ p.2.val < q.2.val)

def IsAdded (pairs : List (Usize × Usize)) (new : Nat) : Prop := ∃ p ∈ pairs, p.1.val = new
def IsRemoved (pairs : List (Usize × Usize)) (old : Nat) : Prop := ∃ p ∈ pairs, p.2.val = old

/-- The files are given in order. -/
def InOrder (files : List Traits) : Prop :=
  ∀ (i j : Nat) (a b : Traits), i ≤ j → files[i]? = some a → files[j]? = some b → ¬ Sooner b a

/-- None of the first `new` and none of the first `old` that is left over has
a partner that is left over too. -/
def NoneLeft (added removed : List Traits) (pairs : List (Usize × Usize)) (new old : Nat) :
    Prop :=
  InOrder added → InOrder removed → ∀ i j a,
    (i < new ∨ j < old) → added[i]? = some a → removed[j]? = some a →
    IsAdded pairs i ∨ IsRemoved pairs j

/-- What is true each time round. -/
def pairInv (added removed : List Traits)
    (s : alloc.vec.Vec (Usize × Usize) × Usize × Usize) : Prop :=
  s.2.1.val ≤ added.length ∧ s.2.2.val ≤ removed.length ∧ s.1.val.length ≤ s.2.1.val ∧
  (∀ p ∈ s.1.val, p.1.val < s.2.1.val ∧ p.2.val < s.2.2.val) ∧
  AllAlike added removed s.1.val ∧ NoneLeft added removed s.1.val s.2.1.val s.2.2.val

/-- `pair_off` cannot fail, and gives pairs that are what they should be. -/
@[step]
theorem mirror.pairing.pair_off.spec (added removed : Slice Traits) :
    mirror.pairing.pair_off added removed ⦃ pairs =>
      AllAlike added.val removed.val pairs.val ∧
      (InOrder added.val → InOrder removed.val → ∀ i j a,
        added.val[i]? = some a → removed.val[j]? = some a →
        IsAdded pairs.val i ∨ IsRemoved pairs.val j) ⦄ := by
  unfold mirror.pairing.pair_off mirror.pairing.pair_off_loop
  apply loop.spec_decr_nat
    (measure := fun (s : alloc.vec.Vec (Usize × Usize) × Usize × Usize) =>
      (added.val.length - s.2.1.val) + (removed.val.length - s.2.2.val))
    (inv := pairInv added.val removed.val)
  · intro ⟨ pairs, new, old ⟩ hstate
    simp only [pairInv] at hstate
    obtain ⟨ hnew, hold, hfew, hbelow, hsound, hcomplete ⟩ := hstate
    simp only [mirror.pairing.pair_off_loop.body]
    split
    · rename_i hmore
      have hn : new.val < added.val.length := by scalar_tac
      split
      · rename_i hmore'
        have ho : old.val < removed.val.length := by scalar_tac
        step as ⟨ a, ha ⟩
        step as ⟨ b, hb ⟩
        have hat : added.val[new.val]? = some a := by simp [ha, hn]
        have hbt : removed.val[old.val]? = some b := by simp [hb, ho]
        step as ⟨ first, hfirst ⟩
        split
        · rename_i hyes
          have hlt := hfirst.mp hyes
          step as ⟨ next, hnext ⟩
          refine ⟨ ⟨ by scalar_tac, by scalar_tac, by scalar_tac, ?_, hsound, ?_ ⟩, by scalar_tac ⟩
          · intro p hp
            have := hbelow p hp
            scalar_tac
          · intro oa ob i j t hij hi hj
            by_cases hold' : i < new.val ∨ j < old.val
            · exact hcomplete oa ob i j t hold' hi hj
            · have hin : i = new.val := by scalar_tac
              subst hin
              rw [hat] at hi
              cases hi
              have := ob old.val j b a (by omega) hbt hj
              exact absurd (sooner_trans hlt this) (not_sooner_than_itself a)
        · rename_i hno
          have hnlt : ¬ Sooner a b := fun h => hno (hfirst.mpr h)
          step as ⟨ second, hsecond ⟩
          split
          · rename_i hyes
            have hlt := hsecond.mp hyes
            step as ⟨ next, hnext ⟩
            refine ⟨ ⟨ by scalar_tac, by scalar_tac, by scalar_tac, ?_, hsound, ?_ ⟩, by scalar_tac ⟩
            · intro p hp
              have := hbelow p hp
              scalar_tac
            · intro oa ob i j t hij hi hj
              by_cases hold' : i < new.val ∨ j < old.val
              · exact hcomplete oa ob i j t hold' hi hj
              · have hjo : j = old.val := by scalar_tac
                subst hjo
                rw [hbt] at hj
                cases hj
                have := oa new.val i a b (by omega) hat hi
                exact absurd (sooner_trans hlt this) (not_sooner_than_itself b)
          · rename_i hno'
            have hnlt' : ¬ Sooner b a := fun h => hno' (hsecond.mpr h)
            have hsame := alike_if_neither_is_first hnlt hnlt'
            subst hsame
            step as ⟨ pairs', hpairs' ⟩
            step as ⟨ next, hnext ⟩
            step as ⟨ next', hnext' ⟩
            refine ⟨ ⟨ by scalar_tac, by scalar_tac, by simp [hpairs']; scalar_tac, ?_, ⟨ ?_, ?_ ⟩, ?_ ⟩,
              by scalar_tac ⟩
            · intro p hp
              rw [hpairs'] at hp
              rcases List.mem_append.mp hp with hp | hp
              · have := hbelow p hp
                scalar_tac
              · simp at hp
                subst hp
                scalar_tac
            · intro p hp
              rw [hpairs'] at hp
              rcases List.mem_append.mp hp with hp | hp
              · exact hsound.1 p hp
              · simp at hp
                subst hp
                exact ⟨ a, hat, hbt ⟩
            · rw [hpairs', List.pairwise_append]
              refine ⟨ hsound.2, by simp, ?_ ⟩
              intro p hp q hq
              simp at hq
              subst hq
              exact hbelow p hp
            · intro oa ob i j t hij hi hj
              have hmem : (new, old) ∈ pairs'.val := by simp [hpairs']
              have hkeep : ∀ p, p ∈ pairs.val → p ∈ pairs'.val := by
                intro p hp
                rw [hpairs']
                exact List.mem_append_left _ hp
              by_cases hold' : i < new.val ∨ j < old.val
              · rcases hcomplete oa ob i j t hold' hi hj with ⟨ p, hp, h ⟩ | ⟨ p, hp, h ⟩
                · exact Or.inl ⟨ p, hkeep p hp, h ⟩
                · exact Or.inr ⟨ p, hkeep p hp, h ⟩
              · by_cases hin : i = new.val
                · exact Or.inl ⟨ (new, old), hmem, hin.symm ⟩
                · exact Or.inr ⟨ (new, old), hmem, by dsimp only; scalar_tac ⟩
      · rename_i hstop
        simp only [WP.spec_ok]
        refine ⟨ hsound, ?_ ⟩
        intro oa ob i j t hi hj
        have := (List.getElem?_eq_some_iff.mp hj).1
        exact hcomplete oa ob i j t (Or.inr (by scalar_tac)) hi hj
    · rename_i hstop
      simp only [WP.spec_ok]
      refine ⟨ hsound, ?_ ⟩
      intro oa ob i j t hi hj
      have := (List.getElem?_eq_some_iff.mp hi).1
      exact hcomplete oa ob i j t (Or.inl (by scalar_tac)) hi hj
  · refine ⟨ by simp, by simp, by simp, by simp, ⟨ by simp, by simp ⟩, ?_ ⟩
    intro _ _ i j _ h
    simp at h

/-- No file is in two pairs, on either side. -/
theorem mirror.pairing.pair_off.once (added removed : Slice Traits)
    (pairs : alloc.vec.Vec (Usize × Usize))
    (h : mirror.pairing.pair_off added removed = ok pairs)
    (i j : Nat) (p q : Usize × Usize)
    (hi : pairs.val[i]? = some p) (hj : pairs.val[j]? = some q)
    (same : p.1.val = q.1.val ∨ p.2.val = q.2.val) : i = j := by
  have spec := mirror.pairing.pair_off.spec added removed
  rw [h] at spec
  simp only [WP.spec_ok] at spec
  have increasing := List.pairwise_iff_getElem.mp spec.1.2
  obtain ⟨ hin, rfl ⟩ := List.getElem?_eq_some_iff.mp hi
  obtain ⟨ hjn, rfl ⟩ := List.getElem?_eq_some_iff.mp hj
  rcases Nat.lt_trichotomy i j with hlt | heq | hlt
  · have := increasing i j hin hjn hlt
    omega
  · exact heq
  · have := increasing j i hjn hin hlt
    omega

/-- A file of this machine is always read, and another one only if it is
small. -/
@[step]
theorem mirror.pairing.may_read.spec (near : Bool) (size : U64) :
    mirror.pairing.may_read near size ⦃ r =>
      r = true ↔ near = true ∨ size.val ≤ 1048576 ⦄ := by
  unfold mirror.pairing.may_read mirror.pairing.SMALL
  cases near <;> simp [UScalar.le_equiv]

end model
