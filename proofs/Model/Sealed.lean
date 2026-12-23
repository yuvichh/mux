-- What is proven about `model::sealed`.
--
-- An encrypted file is a header and then blocks, each of which holds 65,536
-- bytes of the file and has 16 bytes more. This module works out how large
-- one form of a file is from the size of the other, and which blocks have to
-- be read for a range of either.
--
--   * The size of the encrypted form says the size of the file, and no
--     encrypted form has a size that says another one. So a file whose end
--     was cut off anywhere but between two blocks is found out by its size.
--   * The blocks read for a range of a file hold all of the range, beginning
--     where `skip` says, and are blocks the file has.
--   * The same is true of a range of the encrypted form.
--   * Where blocks are in the one form and in the other are the same blocks:
--     both are as many bytes apart as the tags of those blocks and of the
--     blocks before them.
--   * On a file of a size that has an encrypted form, and a range that lies
--     in it and is not empty, none of these can fail.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

open sealed

/-- The size of the encrypted form of a file of `size` bytes. -/
def sealedSize (size : Nat) : Nat :=
  32 + size / 65536 * 65552 + (if size % 65536 = 0 then 0 else size % 65536 + 16)

/-! ## The two sizes -/

/-- The size of a file, worked out from the size of its encrypted form. -/
theorem sealedSize_iff (encrypted size : Nat) :
    encrypted = sealedSize size ↔
      32 ≤ encrypted ∧
        (((encrypted - 32) % 65552 = 0 ∧ size = (encrypted - 32) / 65552 * 65536) ∨
          (16 < (encrypted - 32) % 65552 ∧
            size = (encrypted - 32) / 65552 * 65536 + ((encrypted - 32) % 65552 - 16))) := by
  unfold sealedSize
  split <;> omega

/-- No two sizes have encrypted forms of one size. -/
theorem sealedSize_injective (a b : Nat) (h : sealedSize a = sealedSize b) : a = b := by
  have ha := (sealedSize_iff (sealedSize a) a).mp rfl
  have hb := (sealedSize_iff (sealedSize a) b).mp h
  omega

/-- What `sealed_size` gives. It cannot fail. -/
@[step]
theorem sealed.sealed_size.spec (size : U64) :
    sealed.sealed_size size ⦃ r =>
      (size.val ≤ 4611686018427387904 → ∃ e, r = some e ∧ e.val = sealedSize size.val) ∧
      (4611686018427387904 < size.val → r = none) ⦄ := by
  unfold sealed.sealed_size
  step*
  all_goals simp_all [sealedSize, sealed.LARGEST, sealed.BLOCK, sealed.TAG, sealed.HEADER,
    sealed.SEALED_BLOCK]
  all_goals first | done | scalar_tac

/-- What `opened_size` gives. It cannot fail, and gives a size exactly for
the encrypted form of a file of that size. -/
@[step]
theorem sealed.opened_size.spec (encrypted : U64) :
    sealed.opened_size encrypted ⦃ r => ∀ size : U64,
      r = some size ↔ (size.val ≤ 4611686018427387904 ∧ encrypted.val = sealedSize size.val) ⦄ := by
  unfold sealed.opened_size
  simp only [sealedSize_iff]
  step*
  all_goals simp_all [sealed.LARGEST, sealed.BLOCK, sealed.TAG, sealed.HEADER,
    sealed.SEALED_BLOCK]
  all_goals first
    | done
    | (intro size; constructor
       · intro h; subst h; scalar_tac
       · intro h; apply UScalar.eq_of_val_eq; scalar_tac)
    | scalar_tac

/-! ## The blocks a range is in -/

/-- The blocks read for a range hold all of it, and `skip` says where in
them it begins. The last of them holds the last byte of the range, so none
is read for nothing. -/
@[step]
theorem sealed.run_of.spec (range : Range) (block : U64)
    (hblock : 0 < block.val) (hlen : 0 < range.len.val)
    (hend : range.offset.val + range.len.val ≤ U64.max) :
    sealed.run_of range block ⦃ run =>
      run.first.val * block.val + run.skip.val = range.offset.val ∧
      run.skip.val < block.val ∧
      0 < run.count.val ∧
      (run.first.val + run.count.val - 1) * block.val < range.offset.val + range.len.val ∧
      range.offset.val + range.len.val ≤ (run.first.val + run.count.val) * block.val ⦄ := by
  have hsplit := Nat.div_add_mod range.offset.val block.val
  have hrest := Nat.mod_lt range.offset.val hblock
  have hcomm := Nat.mul_comm block.val (range.offset.val / block.val)
  have hlast := Nat.div_add_mod (range.offset.val + (range.len.val - 1)) block.val
  have hlastrest := Nat.mod_lt (range.offset.val + (range.len.val - 1)) hblock
  have hlastcomm := Nat.mul_comm block.val ((range.offset.val + (range.len.val - 1)) / block.val)
  have hmono : range.offset.val / block.val ≤ (range.offset.val + (range.len.val - 1)) / block.val :=
    Nat.div_le_div_right (by omega)
  have hsmall := Nat.div_le_self (range.offset.val + (range.len.val - 1)) block.val
  unfold sealed.run_of
  step*
  have hcount : first.val + i3.val = last.val + 1 := by scalar_tac
  have hbefore : first.val + i3.val - 1 = last.val := by omega
  refine ⟨ by simp only [first_post, i4_post]; omega, by simp only [i4_post]; omega, by scalar_tac,
    ?_, ?_ ⟩
  · rw [hbefore, last_post, i1_post, i_post]
    omega
  · rw [hcount, Nat.add_mul, last_post, i1_post, i_post]
    omega

/-- Where some blocks are, in a file that ends at `end`. -/
@[step]
theorem sealed.range_of.spec (run : Run) (block last : U64)
    (hfirst : run.first.val * block.val ≤ last.val)
    (hfits : (run.first.val + run.count.val) * block.val ≤ U64.max)
    (hcount : run.first.val + run.count.val ≤ U64.max) :
    sealed.range_of run block last ⦃ range =>
      range.offset.val = run.first.val * block.val ∧
      range.offset.val + range.len.val
        = min ((run.first.val + run.count.val) * block.val) last.val ⦄ := by
  have hmul := Nat.add_mul run.first.val run.count.val block.val
  unfold sealed.range_of
  step*

/-- The blocks of `run` are some that a file of `size` bytes has. -/
def Has (run : Run) (size : Nat) : Prop :=
  0 < run.count.val ∧ (run.first.val + run.count.val - 1) * 65536 < size

/-- What blocks of a file hold of it. -/
@[step]
theorem sealed.held_by.spec (run : Run) (size : U64) (h : Has run size.val)
    (hsize : size.val ≤ 4611686018427387904) :
    sealed.held_by run size ⦃ held =>
      held.offset.val = run.first.val * 65536 ∧
      held.offset.val + held.len.val
        = min ((run.first.val + run.count.val) * 65536) size.val ⦄ := by
  obtain ⟨ hcount, hlast ⟩ := h
  unfold sealed.held_by
  step
  all_goals simp_all [sealed.BLOCK]
  all_goals scalar_tac

/-- Where the same blocks are in the encrypted form. -/
@[step]
theorem sealed.sealed_in.spec (run : Run) (size encrypted : U64) (h : Has run size.val)
    (hsize : size.val ≤ 4611686018427387904) (hform : encrypted.val = sealedSize size.val) :
    sealed.sealed_in run encrypted ⦃ there =>
      there.offset.val = 32 + run.first.val * 65552 ∧
      there.offset.val + there.len.val
        = min (32 + (run.first.val + run.count.val) * 65552) encrypted.val ⦄ := by
  obtain ⟨ hcount, hlast ⟩ := h
  have hlarge : sealedSize size.val ≤ 32 + size.val + (size.val / 65536 + 1) * 16 := by
    unfold sealedSize; split <;> omega
  have hheader : 32 ≤ sealedSize size.val := by unfold sealedSize; omega
  have hstart : run.first.val * 65552 ≤ encrypted.val - 32 := by
    rw [hform]; unfold sealedSize; split <;> omega
  unfold sealed.sealed_in
  step*
  all_goals simp_all [sealed.HEADER, sealed.SEALED_BLOCK]
  all_goals scalar_tac

/-- The same blocks are as much larger in the encrypted form as their tags
are: nothing else is read, and nothing of them is left out. -/
theorem sealed.same_blocks (run : Run) (size encrypted : U64) (h : Has run size.val)
    (hsize : size.val ≤ 4611686018427387904) (hform : encrypted.val = sealedSize size.val) :
    (do let held ← sealed.held_by run size
        let there ← sealed.sealed_in run encrypted
        ok (held, there))
      ⦃ held there => there.len.val = held.len.val + run.count.val * 16 ⦄ := by
  step as ⟨ held, hoffset, hend ⟩
  step as ⟨ there, hoffset', hend' ⟩
  obtain ⟨ hcount, hlast ⟩ := h
  rw [hform] at hend'
  unfold sealedSize at hend'
  split at hend' <;> omega

/-! ## Reading a range -/

/-- To read a range of a file, `blocks_of` names blocks the file has, and
what they hold has the range in it, `skip` bytes from its start. -/
theorem sealed.blocks_of.holds_the_range (range : Range) (size : U64)
    (hlen : 0 < range.len.val) (hin : range.offset.val + range.len.val ≤ size.val)
    (hsize : size.val ≤ 4611686018427387904) :
    (do let run ← sealed.blocks_of range
        let held ← sealed.held_by run size
        ok (run, held))
      ⦃ run held =>
        Has run size.val ∧
        held.offset.val + run.skip.val = range.offset.val ∧
        run.skip.val + range.len.val ≤ held.len.val ⦄ := by
  unfold sealed.blocks_of
  step as ⟨ run, hfirst, hskip, hcount, hlast, hall ⟩
  · simp [sealed.BLOCK]
  simp [sealed.BLOCK] at hfirst hskip hlast hall
  have hhas : Has run size.val := ⟨ hcount, by omega ⟩
  step as ⟨ held, hoffset, hend ⟩
  exact ⟨ hhas, by omega, by omega ⟩

/-- A block that begins before the encrypted form ends begins before the file
does. -/
theorem before_the_end (block size : Nat) (h : 32 + block * 65552 < sealedSize size) :
    block * 65536 < size := by
  have hsplit := Nat.div_add_mod size 65536
  have hrest := Nat.mod_lt size (show 0 < 65536 by decide)
  unfold sealedSize at h
  generalize size / 65536 = whole at *
  generalize size % 65536 = rest at *
  split at h
  · have hless : block < whole := by omega
    omega
  · have hless : block ≤ whole := by omega
    omega

/-- To give a range of the encrypted form, counted from the end of its
header, `blocks_of_sealed` names blocks the file has. In the encrypted form
they have the range in them, `skip` bytes from where they begin. -/
theorem sealed.blocks_of_sealed.holds_the_range (range : Range) (size encrypted : U64)
    (hlen : 0 < range.len.val) (hin : 32 + range.offset.val + range.len.val ≤ encrypted.val)
    (hsize : size.val ≤ 4611686018427387904) (hform : encrypted.val = sealedSize size.val) :
    (do let run ← sealed.blocks_of_sealed range
        let there ← sealed.sealed_in run encrypted
        ok (run, there))
      ⦃ run there =>
        Has run size.val ∧
        there.offset.val + run.skip.val = 32 + range.offset.val ∧
        run.skip.val + range.len.val ≤ there.len.val ⦄ := by
  unfold sealed.blocks_of_sealed
  step as ⟨ run, hfirst, hskip, hcount, hlast, hall ⟩
  · simp [sealed.SEALED_BLOCK]
  simp [sealed.SEALED_BLOCK] at hfirst hskip hlast hall
  have hhas : Has run size.val :=
    ⟨ hcount, before_the_end _ _ (by rw [← hform]; omega) ⟩
  step with sealed.sealed_in.spec run size encrypted hhas hsize hform as ⟨ there, hoffset, hend ⟩
  exact ⟨ hhas, by omega, by omega ⟩

end model
