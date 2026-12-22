-- What is proven about `model::answer`.
--
-- A server is asked for a file, or for a part of one, on conditions that
-- hang on which version of it there is. `to` decides what is sent. It
-- is told what each condition came to, and the size of the file.
--
--   * It cannot fail.
--   * Where no condition stands in the way, the bytes that are sent are
--     exactly the bytes that were asked for and that the file has: none is
--     missing and none is sent beside them.
--   * A part is never empty and lies in the file.
--   * "There are no such bytes" is said only where the file has bytes and
--     none that was asked for.
--   * A client that wants one version and no other is refused exactly when
--     the file is another, whatever else it asks.
--   * A client is told that it holds the file already exactly when it does,
--     and is not refused.
--   * A client that asks for the rest of a version that is gone is sent
--     the whole of the one there is, so that it never joins two.
module
public import Aeneas
public import Model.Object
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

open answer object

/-! ## What is asked for and what is sent -/

/-- Whether `range` asks for byte `b` of a file of `size` bytes. A range
that ends before it begins is not one, and then the whole file is asked
for. -/
def Names (range : Range) (size b : Nat) : Prop :=
  match range with
  | .Whole => True
  | .From first => first.val ≤ b
  | .Between first last => last.val < first.val ∨ (first.val ≤ b ∧ b ≤ last.val)
  | .Last len => size ≤ b + len.val

/-- Whether byte `b` of a file of `size` bytes is among those `answer`
sends. -/
def Sends (answer : Answer) (size b : Nat) : Prop :=
  match answer with
  | .Whole => b < size
  | .Part offset len => offset.val ≤ b ∧ b < offset.val + len.val
  | .Held | .Refused | .Outside => False

/-- What is true of what `range` is answered with, whatever it is. -/
def Fits (range : Range) (size : Nat) (a : Answer) : Prop :=
  (∀ b, Sends a size b ↔ b < size ∧ Names range size b) ∧
  (∀ o l, a = .Part o l → 0 < l.val ∧ o.val + l.val ≤ size) ∧
  (a = .Outside → 0 < size) ∧
  a ≠ .Held ∧ a ≠ .Refused

/-- What `between` gives for a file that has bytes, and a first byte that is
not after the last. -/
theorem answer.between.spec (first last size : Std.U64)
    (h : first.val ≤ last.val) (hsome : 0 < size.val) :
    answer.between first last size ⦃ a => Fits (.Between first last) size.val a ⦄ := by
  unfold answer.between
  split
  · simp only [WP.spec_ok, Fits, Sends, Names]
    refine ⟨fun b => ?_, by simp, by simp [hsome], by simp, by simp⟩
    simp only [false_iff]
    scalar_tac
  · split
    · step as ⟨ e, he ⟩
      step as ⟨ n, hn ⟩
      refine ⟨fun b => ?_, fun o l hol => ?_, by simp, by simp, by simp⟩
      · simp only [Sends, Names]
        scalar_tac
      · simp only [Answer.Part.injEq] at hol
        obtain ⟨rfl, rfl⟩ := hol
        scalar_tac
    · step as ⟨ n, hn ⟩
      refine ⟨fun b => ?_, fun o l hol => ?_, by simp, by simp, by simp⟩
      · simp only [Sends, Names]
        scalar_tac
      · simp only [Answer.Part.injEq] at hol
        obtain ⟨rfl, rfl⟩ := hol
        scalar_tac

/-- What `part` gives, for any range and any file. It cannot fail. -/
theorem answer.part.spec (range : Range) (size : Std.U64) :
    answer.part range size ⦃ a => Fits range size.val a ⦄ := by
  unfold answer.part
  split
  · simp only [WP.spec_ok, Fits, Sends]
    refine ⟨fun b => ?_, by simp, by simp, by simp, by simp⟩
    scalar_tac
  · have hsome : 0 < size.val := by scalar_tac
    cases range with
    | Whole => simp [Fits, Sends, Names]
    | From first =>
      by_cases hin : first.val ≤ size.val
      · refine WP.spec_mono (answer.between.spec first size size hin hsome) ?_
        rintro a ⟨hbytes, hrest⟩
        refine ⟨fun b => ?_, hrest⟩
        rw [hbytes b]
        simp only [Names]
        omega
      · have hout : first ≥ size := by scalar_tac
        simp only [answer.between, hout, ite_true, WP.spec_ok, Fits, Sends, Names]
        refine ⟨fun b => ?_, by simp, by simp [hsome], by simp, by simp⟩
        simp only [false_iff]
        omega
    | Between first last =>
      simp only
      split
      · rename_i hback
        have hback' : last.val < first.val := by scalar_tac
        simp [Fits, Sends, Names, hback']
      · exact answer.between.spec first last size (by scalar_tac) hsome
    | Last len =>
      simp only
      split
      · simp only [WP.spec_ok, Fits, Sends, Names]
        refine ⟨fun b => ?_, by simp, by simp [hsome], by simp, by simp⟩
        simp only [false_iff]
        scalar_tac
      · split
        · step as ⟨ o, ho ⟩
          refine ⟨fun b => ?_, fun o' l' hol => ?_, by simp, by simp, by simp⟩
          · simp only [Sends, Names]
            scalar_tac
          · simp only [Answer.Part.injEq] at hol
            obtain ⟨rfl, rfl⟩ := hol
            scalar_tac
        · step as ⟨ o, ho ⟩
          refine ⟨fun b => ?_, fun o' l' hol => ?_, by simp, by simp, by simp⟩
          · simp only [Sends, Names]
            scalar_tac
          · simp only [Answer.Part.injEq] at hol
            obtain ⟨rfl, rfl⟩ := hol
            scalar_tac

/-! ## What a request is answered with -/

/-- The conditions of a request are looked at in order, and only then the
part it asks for. -/
theorem answer.to.eq (asked : Asked) (size : Std.U64) :
    answer.to asked size =
      if asked.«only» = .Different then ok .Refused
      else if asked.held = .Same then ok .Held
      else if asked.rest_of = .Different then ok .Whole
      else answer.part asked.range size := by
  unfold answer.to
  obtain ⟨range, first, second, third⟩ := asked
  cases first <;> cases second <;> cases third <;> simp

/-- `to` cannot fail. -/
theorem answer.to.total (asked : Asked) (size : Std.U64) :
    answer.to asked size ⦃ _ => True ⦄ := by
  rw [answer.to.eq]
  split
  · simp
  · split
    · simp
    · split
      · simp
      · exact WP.spec_mono (answer.part.spec asked.range size) (fun _ _ => trivial)

/-- What `to` gives where no condition stands in the way. -/
theorem answer.to.free (asked : Asked) (size : Std.U64) (a : Answer)
    (hversion : asked.«only» ≠ .Different) (hheld : asked.held ≠ .Same)
    (hrest : asked.rest_of ≠ .Different) (h : answer.to asked size = ok a) :
    Fits asked.range size.val a := by
  rw [answer.to.eq, ite_eq_right hversion, ite_eq_right hheld, ite_eq_right hrest] at h
  have hspec := answer.part.spec asked.range size
  rw [h] at hspec
  simpa using hspec

/-- An answer that only `part` gives comes from a request in whose way no
condition stands. -/
theorem answer.to.from_part (asked : Asked) (size : Std.U64) (a : Answer)
    (hrefused : a ≠ .Refused) (hheld : a ≠ .Held) (hwhole : a ≠ .Whole)
    (h : answer.to asked size = ok a) : Fits asked.range size.val a := by
  by_cases h1 : asked.«only» = .Different
  · rw [answer.to.eq, ite_eq_left h1, Result.ok.injEq] at h
    exact absurd h.symm hrefused
  · by_cases h2 : asked.held = .Same
    · rw [answer.to.eq, ite_eq_right h1, ite_eq_left h2, Result.ok.injEq] at h
      exact absurd h.symm hheld
    · by_cases h3 : asked.rest_of = .Different
      · rw [answer.to.eq, ite_eq_right h1, ite_eq_right h2, ite_eq_left h3, Result.ok.injEq] at h
        exact absurd h.symm hwhole
      · exact answer.to.free asked size a h1 h2 h3 h

/-- Where no condition stands in the way, the bytes that are sent are
exactly the bytes that were asked for and that the file has. -/
theorem sent_is_what_was_asked_for_and_is_there (asked : Asked) (size : Std.U64) (a : Answer)
    (hversion : asked.«only» ≠ .Different) (hheld : asked.held ≠ .Same)
    (hrest : asked.rest_of ≠ .Different) (h : answer.to asked size = ok a) (b : Nat) :
    Sends a size.val b ↔ b < size.val ∧ Names asked.range size.val b :=
  (answer.to.free asked size a hversion hheld hrest h).1 b

/-- A part is never empty, and lies in the file. -/
theorem a_part_has_bytes_and_lies_in_the_file (asked : Asked) (size offset len : Std.U64)
    (h : answer.to asked size = ok (.Part offset len)) :
    0 < len.val ∧ offset.val + len.val ≤ size.val :=
  (answer.to.from_part asked size _ (by simp) (by simp) (by simp) h).2.1 offset len rfl

/-- That there are no such bytes is said only of a file that has bytes, and
none of those that were asked for. -/
theorem outside_only_if_nothing_asked_for_is_there (asked : Asked) (size : Std.U64)
    (h : answer.to asked size = ok .Outside) :
    0 < size.val ∧ ∀ b, b < size.val → ¬ Names asked.range size.val b := by
  have hfits := answer.to.from_part asked size _ (by simp) (by simp) (by simp) h
  refine ⟨hfits.2.2.1 rfl, fun b hb hnames => ?_⟩
  have := (hfits.1 b).mpr ⟨hb, hnames⟩
  simp [Sends] at this

/-- A client that wants one version and no other is refused exactly when
the file is another, whatever else it asks. -/
theorem refused_exactly_when_it_is_another_version (asked : Asked) (size : Std.U64) :
    answer.to asked size = ok .Refused ↔ asked.«only» = .Different := by
  constructor
  · intro h
    by_contra h1
    by_cases h2 : asked.held = .Same
    · simp [answer.to.eq, h1, h2] at h
    · by_cases h3 : asked.rest_of = .Different
      · simp [answer.to.eq, h1, h2, h3] at h
      · exact (answer.to.free asked size _ h1 h2 h3 h).2.2.2.2 rfl
  · intro h1
    rw [answer.to.eq, ite_eq_left h1]

/-- A client is told that it holds the file already exactly when it does,
and is not refused. -/
theorem held_exactly_when_the_client_holds_it (asked : Asked) (size : Std.U64) :
    answer.to asked size = ok .Held ↔
      asked.«only» ≠ .Different ∧ asked.held = .Same := by
  constructor
  · intro h
    by_cases h1 : asked.«only» = .Different
    · simp [answer.to.eq, h1] at h
    · refine ⟨h1, ?_⟩
      by_contra h2
      by_cases h3 : asked.rest_of = .Different
      · simp [answer.to.eq, h1, h2, h3] at h
      · exact (answer.to.free asked size _ h1 h2 h3 h).2.2.2.1 rfl
  · rintro ⟨h1, h2⟩
    rw [answer.to.eq, ite_eq_right h1, ite_eq_left h2]

/-- A client that asks for the rest of a version that is gone is never sent
a part: it gets the whole of the version there is. -/
theorem the_rest_of_another_version_is_never_sent (asked : Asked) (size : Std.U64)
    (hversion : asked.«only» ≠ .Different) (hheld : asked.held ≠ .Same)
    (hrest : asked.rest_of = .Different) :
    answer.to asked size = ok .Whole := by
  rw [answer.to.eq, ite_eq_right hversion, ite_eq_right hheld, ite_eq_left hrest]

end model
