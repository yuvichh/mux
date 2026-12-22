-- What is proven about `model::alike`.
--
-- Two files are compared by what the places they are in say of their bytes,
-- and by reading as little of them as will tell. `first` chooses the kind of
-- digest they are compared by first, and `verdict` says what it means that
-- the two digests are equal or are not. If that does not tell, the files are
-- compared by `READ`.
--
-- Neither is shown a file. These theorems are about any two files, and
-- assume two things of the digests that are compared. Two that belong to
-- the bytes are equal exactly when the bytes are the same: a digest is
-- taken to have no two files. And if a hint is equal to the digest of other
-- bytes, or to another hint, the bytes are the same. Nothing is assumed of
-- a hint that is not.
--
--   * The answer is right: it is that the files are the same exactly when
--     they are. So a hint that does not match never makes two files
--     different, whatever it is.
--   * There always is an answer, after two comparisons at most.
--   * If a place says something of either file, the first comparison is by
--     what it says, so that at most the other file is read for it.
--   * A comparison that settles the matter is not by a hint: it is by a
--     digest that a place gives, or neither place says anything.
--   * Neither of the two can fail.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

open alike

/-- How the engine compares two files: by `first`, and by `READ` if that
does not tell. `equal` says of each comparison whether the two digests that
it compares are equal. -/
def compared (ours theirs : Said) (equal : Look → Bool) : Result (Option Bool) := do
  let look ← alike.first ours theirs
  let told ← alike.verdict look (equal look)
  match told with
  | some same => ok (some same)
  | none => alike.verdict alike.READ (equal alike.READ)

/-- The kind of digest a place gives, as a digest or as a hint. -/
def kindOf : Said → Option artifact.digest.DigestKind
  | .Nothing => none
  | .Digest kind => some kind
  | .Hint kind => some kind

/-- What `first` gives: a comparison by what one of the places says, and one
that settles the matter only by a digest, or by `READ` if neither says
anything. It cannot fail. -/
theorem alike.first.spec (ours theirs : Said) :
    alike.first ours theirs ⦃ look =>
      (ours = .Nothing ∧ theirs = .Nothing ∧ look = alike.READ) ∨
      (look.settles = true ∧ (ours = .Digest look.kind ∨ theirs = .Digest look.kind)) ∨
      (look.settles = false ∧ (ours = .Hint look.kind ∨ theirs = .Hint look.kind) ∧
        (∀ kind, ours ≠ .Digest kind ∧ theirs ≠ .Digest kind)) ⦄ := by
  unfold alike.first
  cases ours <;> cases theirs <;> simp

/-- If a place says something of either file, the first comparison is by
what it says, so at most the other file is read for it. -/
theorem alike.first.uses_what_is_said (ours theirs : Said)
    (h : ours ≠ .Nothing ∨ theirs ≠ .Nothing) :
    alike.first ours theirs ⦃ look =>
      kindOf ours = some look.kind ∨ kindOf theirs = some look.kind ⦄ := by
  unfold alike.first
  cases ours <;> cases theirs <;> simp_all [kindOf]

/-- What `verdict` gives. It cannot fail, and says that two files differ
only by a comparison that settles the matter. -/
theorem alike.verdict.spec (look : Look) (equal : Bool) :
    alike.verdict look equal ⦃ told =>
      told = if equal then some true else if look.settles then some false else none ⦄ := by
  unfold alike.verdict
  cases equal <;> cases h : look.settles <;> simp

/-- Two files that are compared are found to be the same exactly when they
are, whatever the places say of them. -/
theorem compared.right (ours theirs : Said) (equal : Look → Bool) (same : Bool)
    (hdigest : ∀ look, look.settles = true → equal look = same)
    (hhint : ∀ look, look.settles = false → equal look = true → same = true) :
    compared ours theirs equal = ok (some same) := by
  have hread : alike.READ.settles = true := by simp [alike.READ]
  have hlast := hdigest alike.READ hread
  unfold compared
  obtain ⟨look, hfirst⟩ : ∃ look, alike.first ours theirs = ok look := by
    unfold alike.first
    cases ours <;> cases theirs <;> simp
  rw [hfirst]
  cases hs : look.settles
  · cases he : equal look
    · cases same <;> simp [alike.verdict, hs, he, hlast, hread]
    · simp [alike.verdict, he, hhint look hs he]
  · cases same <;> simp [alike.verdict, hs, hdigest look hs]

end model
