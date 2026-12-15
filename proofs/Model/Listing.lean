-- What is proven about `model::listing::fate`.
--
-- A store of objects lists names. Nothing stops it holding `a` and `a/b` at
-- once, one name twice, or a name no folder could take. A tree is made of
-- what it lists, and `decide` says what becomes of each thing: a file of
-- the tree, a folder of it, or left out.
--
-- `decide` is shown one path. It is told whether an earlier thing listed is
-- a file of that path, and whether the path is also a folder. The first
-- theorems say what it gives back for anything it is told. The rest are
-- about a whole listing, of which it is told the truth for each thing.
--
--   * No two files that are kept have one path, and the one that is kept
--     is the first that was listed.
--   * No file is kept where a folder is: of `a` and `a/b`, `a` is a folder.
--   * Whatever is kept has a safe path, so it stays inside the tree.
--   * Nothing with a safe path is lost: a file is kept at it, unless a
--     folder is there.
--   * A thing is left out exactly when its path is not safe, or it is a
--     file that was listed before, or a file where a folder is. So what is
--     counted as left out is what is not in the tree, and nothing else.
--   * Every folder on the way to a thing with a safe path is itself a safe
--     path, comes before that thing in the order of a tree, and holds it.
--     With the two lines above, that is what makes the result a tree.
--   * Neither `decide` nor the two functions beside it can fail, whatever
--     bytes they are given.
module
public import Aeneas
public import Model.Path
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

open artifact.path listing.fate

deriving instance DecidableEq for listing.fate.Fate

/-! ## Paths that have a `/` in them -/

/-- A path with a `/` in it is made of safe names exactly when what comes
before the `/` is, and what comes after it is. -/
theorem AllSafe_append_slash (current a b : List U8) :
    AllSafe current (a ++ 47#u8 :: b) ↔ AllSafe current a ∧ AllSafe [] b := by
  induction a generalizing current with
  | nil => simp [AllSafe]
  | cons x xs ih =>
    by_cases hx : x = 47#u8
    · simp [AllSafe, hx, ih, and_assoc]
    · simp [AllSafe, hx, ih]

theorem SafePath_append_slash (a b : List U8) :
    SafePath (a ++ 47#u8 :: b) ↔ SafePath a ∧ SafePath b :=
  AllSafe_append_slash [] a b

/-- The path with nothing in it is not a safe one: it has no name. -/
theorem not_SafePath_nil : ¬ SafePath [] := by
  simp [SafePath, AllSafe, SafeName]

/-- A safe path does not end with `/`: after it there would be a name with
nothing in it. -/
theorem SafePath.not_marked {p : List U8} (h : SafePath p) : p.getLast? ≠ some 47#u8 := by
  intro hlast
  have hsplit : p.dropLast ++ [47#u8] = p := List.dropLast_append_getLast? 47#u8 hlast
  rw [← hsplit] at h
  exact not_SafePath_nil ((SafePath_append_slash _ _).mp h).2

/-- A byte string comes before every one that begins with it and goes on. -/
theorem Before_append (a : List U8) (x : U8) (b : List U8) : Before a (a ++ x :: b) := by
  induction a with
  | nil => simp [Before]
  | cons y ys ih => simp [Before, ih]

/-- `a` lies below the folder `b`: it is `b`, a `/`, and something more. -/
def Below (a b : List U8) : Prop := ∃ rest, a = b ++ 47#u8 :: rest

/-- A path with a `/` at a place is what is before it, the `/`, and what is
after it. -/
theorem split_at_slash (p : List U8) (n : Nat) (h : p[n]? = some 47#u8) :
    p = p.take n ++ 47#u8 :: p.drop (n + 1) := by
  obtain ⟨ hlt, hget ⟩ := List.getElem?_eq_some_iff.mp h
  have hdrop := drop_at p n 47#u8 hlt hget.symm
  calc p = p.take n ++ p.drop n := (List.take_append_drop n p).symm
    _ = p.take n ++ 47#u8 :: p.drop (n + 1) := by rw [hdrop]

/-- Every folder on the way to a safe path is a safe path, comes before it
in the order of a tree, and holds it. -/
theorem the_folder_on_the_way_is_safe_and_comes_first (p : List U8) (n : Nat)
    (hsafe : SafePath p) (hslash : p[n]? = some 47#u8) :
    SafePath (p.take n) ∧ Before (p.take n) p ∧ Below p (p.take n) := by
  have hsplit := split_at_slash p n hslash
  refine ⟨ ?_, ?_, ⟨ p.drop (n + 1), hsplit ⟩ ⟩
  · have hboth : SafePath (p.take n ++ 47#u8 :: p.drop (n + 1)) := by
      rw [← hsplit]
      exact hsafe
    exact ((SafePath_append_slash _ _).mp hboth).1
  · have hbefore := Before_append (p.take n) 47#u8 (p.drop (n + 1))
    rw [← hsplit] at hbefore
    exact hbefore

/-- The folder that holds a safe path, as `parent_len` finds it: a safe
path that comes before it, or none, for a single name at the top. -/
theorem the_holder_of_a_safe_path_is_safe_and_comes_first (path : Slice U8) (n : Usize)
    (hsafe : SafePath path.val) (hn : artifact.path.parent_len path = ok n) :
    n.val = 0 ∨
      (SafePath (path.val.take n.val) ∧ Before (path.val.take n.val) path.val ∧
        Below path.val (path.val.take n.val)) := by
  have hspec := artifact.path.parent_len.spec path
  rw [hn] at hspec
  simp only [WP.spec_ok] at hspec
  obtain ⟨ _, _, hat ⟩ := hspec
  cases hat with
  | inl hzero => exact Or.inl hzero
  | inr hslash =>
    exact Or.inr (the_folder_on_the_way_is_safe_and_comes_first path.val n.val hsafe hslash)

/-! ## What `decide` gives back -/

/-- A path without the `/` at its end that marks a folder. -/
def stemOf (p : List U8) : List U8 :=
  if p.getLast? = some 47#u8 then p.dropLast else p

/-- `unmarked` is the length of the path without the mark, and is less than
the length of the path exactly when the path ends with `/`. It cannot
fail. -/
@[step]
theorem listing.fate.unmarked.spec (path : Slice U8) :
    listing.fate.unmarked path
    ⦃ r =>
      r.val ≤ path.val.length ∧
      path.val.take r.val = stemOf path.val ∧
      (r.val < path.val.length ↔ path.val.getLast? = some 47#u8) ⦄ := by
  simp only [listing.fate.unmarked]
  split
  · rename_i hpositive
    step as ⟨ last, hlast ⟩
    have hinside : last.val < path.val.length := by scalar_tac
    step as ⟨ byte, hbyte ⟩
    have hend : path.val.getLast? = some byte := by
      rw [List.getLast?_eq_getElem?, hbyte]
      have hsame : path.val.length - 1 = last.val := by scalar_tac
      rw [hsame]
      exact List.getElem?_eq_getElem hinside
    split
    · rename_i hslash
      simp only [WP.spec_ok]
      refine ⟨ by scalar_tac, ?_, ?_ ⟩
      · have hsame : last.val = path.val.length - 1 := by scalar_tac
        simp [stemOf, hend, hslash, List.dropLast_eq_take, hsame]
      · constructor
        · intro _
          rw [hend, hslash]
        · intro _
          scalar_tac
    · rename_i hnotslash
      simp only [WP.spec_ok]
      refine ⟨ by scalar_tac, ?_, ?_ ⟩
      · have hlen : (Slice.len path).val = path.val.length := by scalar_tac
        simp [stemOf, hend, hnotslash, hlen]
      · constructor
        · intro hless
          scalar_tac
        · intro hmarked
          rw [hend] at hmarked
          exact absurd (Option.some.inj hmarked) hnotslash
  · rename_i hnone
    have hempty : path.val = [] := by
      have hlen : path.val.length = 0 := by scalar_tac
      exact List.eq_nil_of_length_eq_zero hlen
    simp only [WP.spec_ok]
    simp [stemOf, hempty]

open Classical in
/-- What becomes of a thing that is listed at `p`, said apart from the code.
A path that ends with `/` is the root if that is all of it, a folder if what
is before the `/` is a safe path, and left out if not. Any other path is
left out if it is not safe. If it is safe, it is a file, unless an earlier
file has the path or a folder is there. -/
noncomputable def fateOf (p : List U8) (earlier folder : Bool) : Fate :=
  if p.getLast? = some 47#u8 then
    if p.dropLast = [] then Fate.Root
    else if SafePath p.dropLast then Fate.Folder
    else Fate.Unsafe
  else if SafePath p then
    if earlier then Fate.Twice
    else if folder then Fate.InTheWay
    else Fate.File
  else Fate.Unsafe

/-- `decide` gives what is said above, for every path and whatever it is
told, and cannot fail. -/
@[step]
theorem listing.fate.decide.spec (path : Slice U8) (earlier folder : Bool) :
    listing.fate.decide path earlier folder
    ⦃ r => r = fateOf path.val earlier folder ⦄ := by
  simp only [listing.fate.decide]
  step as ⟨ stem, hle, htake, hmark ⟩
  split
  · rename_i hmarked
    have hlast : path.val.getLast? = some 47#u8 := hmark.mp (by scalar_tac)
    have hstem : path.val.take stem.val = path.val.dropLast := by
      rw [htake]
      simp [stemOf, hlast]
    split
    · rename_i hzero
      simp only [WP.spec_ok]
      have hnothing : path.val.dropLast = [] := by
        rw [← hstem, hzero]
        simp
      simp [fateOf, hlast, hnothing]
    · rename_i hsome
      step as ⟨ piece, hpiece, hpiecelen ⟩
      step as ⟨ safe, hsafe ⟩
      have hval : piece.val = path.val.dropLast := by
        rw [hpiece, ← hstem]
        simp [List.slice]
      have hnotempty : path.val.dropLast ≠ [] := by
        intro hnil
        have hlen : (path.val.take stem.val).length = 0 := by
          rw [hstem, hnil]
          rfl
        have hmin : (path.val.take stem.val).length = stem.val := by
          simp
          scalar_tac
        scalar_tac
      rw [hval] at hsafe
      split
      · rename_i haccepted
        simp only [WP.spec_ok]
        simp [fateOf, hlast, hnotempty, hsafe.mp haccepted]
      · rename_i hrejected
        simp only [WP.spec_ok]
        have hunsafe : ¬ SafePath path.val.dropLast := fun h => hrejected (hsafe.mpr h)
        simp [fateOf, hlast, hnotempty, hunsafe]
  · rename_i hunmarked
    have hlast : path.val.getLast? ≠ some 47#u8 := fun h => hunmarked (by
      have := hmark.mpr h
      scalar_tac)
    have hall : stem.val = path.val.length := by scalar_tac
    step as ⟨ piece, hpiece, hpiecelen ⟩
    step as ⟨ safe, hsafe ⟩
    have hval : piece.val = path.val := by
      rw [hpiece, hall]
      simp [List.slice]
    rw [hval] at hsafe
    split
    · rename_i haccepted
      have hpath := hsafe.mp haccepted
      split
      · rename_i hearlier
        simp only [WP.spec_ok]
        simp [fateOf, hlast, hpath, hearlier]
      · rename_i hfirst
        split
        · rename_i hfolder
          simp only [WP.spec_ok]
          simp [fateOf, hlast, hpath, hfirst, hfolder]
        · rename_i hfree
          simp only [WP.spec_ok]
          simp [fateOf, hlast, hpath, hfirst, hfree]
    · rename_i hrejected
      simp only [WP.spec_ok]
      have hunsafe : ¬ SafePath path.val := fun h => hrejected (hsafe.mpr h)
      simp [fateOf, hlast, hunsafe]

/-- `is_left_out` says yes to the three fates that are not in the tree, and
cannot fail. -/
@[step]
theorem listing.fate.is_left_out.spec (fate : Fate) :
    listing.fate.is_left_out fate
    ⦃ r => r = true ↔ fate = Fate.Unsafe ∨ fate = Fate.Twice ∨ fate = Fate.InTheWay ⦄ := by
  unfold listing.fate.is_left_out
  cases fate <;> simp

/-! ## What that comes to, for one thing -/

/-- A thing with a safe path is a file, unless an earlier file has the path
or a folder is there. -/
theorem fateOf_of_safe {p : List U8} (h : SafePath p) (earlier folder : Bool) :
    fateOf p earlier folder =
      if earlier then Fate.Twice else if folder then Fate.InTheWay else Fate.File := by
  simp [fateOf, h.not_marked, h]

/-- A thing is kept as a file only if its path is safe, and it was not
listed before, and no folder is there. -/
theorem fateOf_file {p : List U8} {earlier folder : Bool}
    (h : fateOf p earlier folder = Fate.File) :
    SafePath p ∧ earlier = false ∧ folder = false := by
  unfold fateOf at h
  split at h
  · split at h
    · cases h
    · split at h <;> cases h
  · split at h
    · rename_i hsafe
      cases earlier <;> cases folder <;> simp at h ⊢
      exact hsafe
    · cases h

/-- A thing is kept as a folder only if it is written as one, and what is
before the `/` is a safe path. -/
theorem fateOf_folder {p : List U8} {earlier folder : Bool}
    (h : fateOf p earlier folder = Fate.Folder) :
    ∃ stem, p = stem ++ [47#u8] ∧ SafePath stem := by
  unfold fateOf at h
  split at h
  · rename_i hlast
    split at h
    · cases h
    · split at h
      · rename_i hsafe
        exact ⟨ p.dropLast, (List.dropLast_append_getLast? 47#u8 hlast).symm, hsafe ⟩
      · cases h
  · split at h
    · cases earlier <;> cases folder <;> simp at h
    · cases h

/-- Whatever is kept has a safe path, so it stays inside the tree. -/
theorem what_is_kept_has_a_safe_path {p : List U8} {earlier folder : Bool}
    (h : fateOf p earlier folder = Fate.File ∨ fateOf p earlier folder = Fate.Folder) :
    SafePath (stemOf p) := by
  cases h with
  | inl hfile =>
    have hsafe := (fateOf_file hfile).1
    simp [stemOf, hsafe.not_marked]
    exact hsafe
  | inr hfolder =>
    obtain ⟨ stem, hp, hsafe ⟩ := fateOf_folder hfolder
    subst hp
    simp [stemOf]
    exact hsafe

/-! ## A whole listing -/

section listing

-- What a store lists: `count` things, the path of each, in the order the
-- store gave them. A path that ends with `/` is one it names as a folder.
variable (path : Nat → List U8) (count : Nat)

-- What `decide` is told about each thing.
variable (earlier folder : Nat → Bool)

/-- Something that is listed makes a folder of `p`. It is named as the
folder `p`, which is a safe path. Or it has a safe path of its own and lies
below `p`. -/
def IsFolder (p : List U8) : Prop :=
  ∃ j, j < count ∧
    ((path j = p ++ [47#u8] ∧ SafePath p) ∨
      (SafePath (stemOf (path j)) ∧ Below (stemOf (path j)) p))

/-- `decide` is told the truth about a listing: of each thing with a safe
path, whether an earlier thing has the same path, and whether a folder is
there. Of a thing whose path is not safe it may be told anything. -/
def ToldTruly : Prop :=
  ∀ i, i < count → SafePath (path i) →
    (earlier i = true ↔ ∃ j, j < i ∧ path j = path i) ∧
    (folder i = true ↔ IsFolder path count (path i))

/-- What becomes of the thing listed at place `i`. -/
noncomputable def fateAt (i : Nat) : Fate :=
  fateOf (path i) (earlier i) (folder i)

variable {path count earlier folder}

/-- The file that is kept is the first that was listed with its path. -/
theorem the_file_kept_is_the_first_listed (htruth : ToldTruly path count earlier folder)
    {i : Nat} (hi : i < count) (hfile : fateAt path earlier folder i = Fate.File)
    {j : Nat} (hj : j < i) : path j ≠ path i := by
  obtain ⟨ hsafe, hearlier, _ ⟩ := fateOf_file hfile
  intro hsame
  have hyes := ((htruth i hi hsafe).1).mpr ⟨ j, hj, hsame ⟩
  rw [hearlier] at hyes
  cases hyes

/-- No two files that are kept have one path. -/
theorem no_two_files_kept_have_one_path (htruth : ToldTruly path count earlier folder)
    {i j : Nat} (hi : i < count) (hj : j < count)
    (hfi : fateAt path earlier folder i = Fate.File)
    (hfj : fateAt path earlier folder j = Fate.File)
    (hsame : path i = path j) : i = j := by
  rcases Nat.lt_trichotomy i j with hlt | heq | hgt
  · exact absurd hsame (the_file_kept_is_the_first_listed htruth hj hfj hlt)
  · exact heq
  · exact absurd hsame.symm (the_file_kept_is_the_first_listed htruth hi hfi hgt)

/-- No file is kept where a folder is: of `a` and `a/b`, `a` is a folder. -/
theorem no_file_is_kept_where_a_folder_is (htruth : ToldTruly path count earlier folder)
    {i : Nat} (hi : i < count) (hfile : fateAt path earlier folder i = Fate.File) :
    ¬ IsFolder path count (path i) := by
  obtain ⟨ hsafe, _, hfolder ⟩ := fateOf_file hfile
  intro his
  have hyes := ((htruth i hi hsafe).2).mpr his
  rw [hfolder] at hyes
  cases hyes

/-- Nothing with a safe path is lost: a file is kept at it, the first that
was listed there, unless a folder is there. -/
theorem nothing_with_a_safe_path_is_lost (htruth : ToldTruly path count earlier folder) :
    ∀ i, i < count → SafePath (path i) → ¬ IsFolder path count (path i) →
      ∃ j, j ≤ i ∧ fateAt path earlier folder j = Fate.File ∧ path j = path i := by
  intro i
  induction i using Nat.strong_induction_on with
  | _ i ih =>
    intro hi hsafe hfree
    by_cases hbefore : ∃ j, j < i ∧ path j = path i
    · obtain ⟨ j, hj, hsame ⟩ := hbefore
      have hsafej : SafePath (path j) := by rw [hsame]; exact hsafe
      have hfreej : ¬ IsFolder path count (path j) := by rw [hsame]; exact hfree
      obtain ⟨ k, hk, hfile, hpath ⟩ := ih j hj (by omega) hsafej hfreej
      exact ⟨ k, by omega, hfile, by rw [hpath, hsame] ⟩
    · refine ⟨ i, Nat.le_refl i, ?_, rfl ⟩
      obtain ⟨ hearlier, hfolder ⟩ := htruth i hi hsafe
      have hfirst : earlier i = false := by
        cases hval : earlier i with
        | false => rfl
        | true => exact absurd (hearlier.mp hval) hbefore
      have hnone : folder i = false := by
        cases hval : folder i with
        | false => rfl
        | true => exact absurd (hfolder.mp hval) hfree
      simp [fateAt, fateOf_of_safe hsafe, hfirst, hnone]

/-- A thing is left out exactly when its path is not a safe one, or it is a
file that was listed before, or a file where a folder is. The place itself,
listed as a folder, is the root and is not left out. -/
theorem left_out_exactly_when (htruth : ToldTruly path count earlier folder)
    {i : Nat} (hi : i < count) :
    (fateAt path earlier folder i = Fate.Unsafe ∨ fateAt path earlier folder i = Fate.Twice ∨
        fateAt path earlier folder i = Fate.InTheWay) ↔
      (path i ≠ [47#u8] ∧ ¬ SafePath (stemOf (path i))) ∨
      (SafePath (path i) ∧
        ((∃ j, j < i ∧ path j = path i) ∨ IsFolder path count (path i))) := by
  by_cases hsafe : SafePath (path i)
  · obtain ⟨ hearlier, hfolder ⟩ := htruth i hi hsafe
    have hstem : stemOf (path i) = path i := by simp [stemOf, hsafe.not_marked]
    simp only [fateAt, fateOf_of_safe hsafe, hstem, hsafe, not_true_eq_false, and_false,
      true_and, false_or]
    rw [← hearlier, ← hfolder]
    cases earlier i <;> cases folder i <;> simp
  · have hnot : ¬ (SafePath (path i) ∧
        ((∃ j, j < i ∧ path j = path i) ∨ IsFolder path count (path i))) := fun h => hsafe h.1
    simp only [hnot, or_false]
    by_cases hlast : (path i).getLast? = some 47#u8
    · by_cases hroot : (path i).dropLast = []
      · have hp : path i = [47#u8] := by
          have hsplit := List.dropLast_append_getLast? 47#u8 hlast
          rw [hroot] at hsplit
          exact hsplit.symm
        simp [fateAt, fateOf, hp]
      · have hp : path i ≠ [47#u8] := by
          intro heq
          rw [heq] at hroot
          exact hroot rfl
        by_cases hstem : SafePath (path i).dropLast
        · simp [fateAt, fateOf, hlast, hroot, hstem, stemOf]
        · simp [fateAt, fateOf, hlast, hroot, hstem, stemOf, hp]
    · have hp : path i ≠ [47#u8] := by
        intro heq
        rw [heq] at hlast
        exact hlast rfl
      simp [fateAt, fateOf, hlast, hsafe, stemOf, hp]

/-- A thing that is listed as a folder, with a safe path, makes a folder of
that path. -/
theorem a_folder_that_is_named_is_a_folder {i : Nat} (hi : i < count)
    (hfolder : fateAt path earlier folder i = Fate.Folder) :
    IsFolder path count (stemOf (path i)) := by
  obtain ⟨ stem, hp, hsafe ⟩ := fateOf_folder hfolder
  refine ⟨ i, hi, Or.inl ?_ ⟩
  rw [hp]
  simp [stemOf]
  exact hsafe

/-- Every folder on the way to a thing with a safe path is a folder of the
listing, is a safe path, and comes before the thing in the order of a
tree. -/
theorem every_folder_on_the_way_is_a_folder {i : Nat} (hi : i < count)
    (hsafe : SafePath (stemOf (path i))) {n : Nat}
    (hslash : (stemOf (path i))[n]? = some 47#u8) :
    IsFolder path count ((stemOf (path i)).take n) ∧
      SafePath ((stemOf (path i)).take n) ∧
      Before ((stemOf (path i)).take n) (stemOf (path i)) := by
  obtain ⟨ hfolder, hbefore, hbelow ⟩ :=
    the_folder_on_the_way_is_safe_and_comes_first (stemOf (path i)) n hsafe hslash
  exact ⟨ ⟨ i, hi, Or.inr ⟨ hsafe, hbelow ⟩ ⟩, hfolder, hbefore ⟩

end listing

end model
