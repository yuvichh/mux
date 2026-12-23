-- What is proven about `model::parts`.
--
-- It says how a file is cut into the parts a store takes, which way a file
-- goes there, and when a part of it leaves.
--
--   * A file is never cut into more than 10,000 parts, and every part but
--     the last has 8 MiB at least. A store that puts them together refuses
--     neither.
--   * Every chunk of a file is in one part and in no other, and the parts
--     follow one another without a gap. Sending them all sends the file.
--   * A file goes in parts only if the store takes them in any order and
--     nobody wants the bytes again. If somebody does, it is held or made
--     whole on this machine, however large it is.
--   * What is held in memory never comes to more than it may.
--   * As many requests are made as were asked for, or more: then no more
--     than the place says it pays to make, for files that come to 128 MiB
--     at most on average.
--   * A request that is cut to end at a seam brings a chunk at least, ends
--     where a part ends, and is longer or shorter by less than a part.
--   * A part that is whole always leaves, and one without its first chunk
--     never does.
--   * The size that is found for the parts of an object is a whole number of
--     MiB that makes as many parts as there are, and one is found whenever
--     there is one.
--   * None of it can fail: no sum is too large, and nothing is divided by
--     zero.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

/-! ## How a file is cut -/

/-- How many chunks of `size` bytes a part has, of a file of `chunks`: as
many as make 8 MiB, or more if there would be too many parts. -/
def eachOf (chunks size : Nat) : Nat :=
  max (8388607 / max size 1 + 1) (chunks / 10000 + 1)

/-- How many parts there are, if each has `each` chunks. -/
def partsOf (chunks each : Nat) : Nat :=
  if chunks = 0 then 0 else (chunks - 1) / each + 1

/-- What `Cut::of` gives. It cannot fail. -/
@[step]
theorem parts.Cut.of.spec (chunks : U64) (chunk_size : U32) :
    parts.Cut.of chunks chunk_size ⦃ cut =>
      cut.chunks = chunks ∧ cut.each.val = eachOf chunks.val chunk_size.val ⦄ := by
  unfold parts.Cut.of eachOf
  simp only [parts.LEAST_PART, parts.MOST_PARTS]
  have cut : ∀ size : U64, size.val = max chunk_size.val 1 →
      (do
        let i ← 8388608#u64 - 1#u64
        let i1 ← i / size
        let enough ← i1 + 1#u64
        let i2 ← chunks / 10000#u64
        let few ← i2 + 1#u64
        if enough < few then ok { chunks, each := few }
        else ok { chunks, each := enough : parts.Cut }) ⦃ cut =>
          cut.chunks = chunks ∧
          cut.each.val = max (8388607 / max chunk_size.val 1 + 1) (chunks.val / 10000 + 1) ⦄ := by
    intro size value
    step as ⟨i, less⟩
    step as ⟨i1, share⟩
    have : i1.val ≤ 8388607 := by
      rw [share, less]; exact Nat.div_le_self _ _
    step as ⟨enough, one⟩
    step as ⟨i2, most⟩
    have : i2.val ≤ chunks.val := by
      rw [most]; exact Nat.div_le_self _ _
    step as ⟨few, another⟩
    have first : enough.val = 8388607 / max chunk_size.val 1 + 1 := by
      rw [one, share, less, value]
    have second : few.val = chunks.val / 10000 + 1 := by
      rw [another, most]
    split
    · simp only [WP.spec_ok, true_and]
      rw [← first, ← second]
      scalar_tac
    · simp only [WP.spec_ok, true_and]
      rw [← first, ← second]
      scalar_tac
  split
  · simpa using cut 1#u64 (by simp_all)
  · have : 1 ≤ chunk_size.val := by scalar_tac
    simpa using cut (core.convert.num.FromU64U32.from chunk_size) (by simp; omega)

/-- What `count` gives. It cannot fail for a cut that was made by `of`. -/
@[step]
theorem parts.Cut.count.spec (cut : parts.Cut) (some : 1 ≤ cut.each.val) :
    parts.Cut.count cut ⦃ r => r.val = partsOf cut.chunks.val cut.each.val ⦄ := by
  unfold parts.Cut.count partsOf
  split
  · simp_all
  · have : cut.chunks.val ≠ 0 := by scalar_tac
    step as ⟨less, value⟩
    step as ⟨full, share⟩
    have : full.val ≤ less.val := by rw [share]; exact Nat.div_le_self _ _
    step as ⟨r, one⟩
    simp_all

/-- The part that has a chunk. -/
@[step]
theorem parts.Cut.part_of.spec (cut : parts.Cut) (chunk : U64) (some : 1 ≤ cut.each.val) :
    parts.Cut.part_of cut chunk ⦃ r => r.val = chunk.val / cut.each.val ⦄ := by
  unfold parts.Cut.part_of
  step*

/-- A part begins before the last chunk, if there is such a part. -/
theorem begins_in_file {chunks each part : Nat} (h : part < partsOf chunks each) :
    part * each < chunks := by
  unfold partsOf at h
  split at h
  · omega
  · have : part ≤ (chunks - 1) / each := by omega
    have : part * each ≤ (chunks - 1) / each * each := Nat.mul_le_mul_right _ this
    have := Nat.div_mul_le_self (chunks - 1) each
    omega

/-- After the last part there is nothing. -/
theorem ends_the_file {chunks each part : Nat} (some : 1 ≤ each)
    (h : partsOf chunks each ≤ part) : chunks ≤ part * each := by
  unfold partsOf at h
  split at h
  · omega
  · have : (chunks - 1) / each < part := by omega
    have := (Nat.div_lt_iff_lt_mul (by omega)).mp this
    omega

/-- What `chunks_of` gives: the chunks of a part, as far as the file has
them. It cannot fail. -/
@[step]
theorem parts.Cut.chunks_of.spec (cut : parts.Cut) (part : U64) (some : 1 ≤ cut.each.val) :
    parts.Cut.chunks_of cut part ⦃ first after =>
      first.val = min (part.val * cut.each.val) cut.chunks.val ∧
      after.val = min ((part.val + 1) * cut.each.val) cut.chunks.val ⦄ := by
  unfold parts.Cut.chunks_of
  step as ⟨many, count⟩
  split
  case isTrue past =>
    have := ends_the_file (chunks := cut.chunks.val) (part := part.val) some (by scalar_tac)
    simp only [WP.spec_ok, WP.uncurry']
    constructor
    · omega
    · rw [Nat.add_mul]; omega
  case isFalse inside =>
    have := begins_in_file (part := part.val) (chunks := cut.chunks.val)
      (each := cut.each.val) (by scalar_tac)
    step as ⟨first, start⟩
    step as ⟨left, rest⟩
    split
    · simp only [WP.spec_ok, WP.uncurry']
      constructor
      · omega
      · rw [Nat.add_mul]; scalar_tac
    · step as ⟨after, stop⟩
      constructor
      · omega
      · rw [Nat.add_mul]; scalar_tac

/-! ## That a store takes the parts, and that they are the file -/

/-- There is a chunk in every part. -/
theorem eachOf_some (chunks size : Nat) : 1 ≤ eachOf chunks size := by
  unfold eachOf
  omega

/-- A store takes no more than 10,000 parts, and is never sent more. -/
theorem at_most_ten_thousand_parts (chunks size : Nat) :
    partsOf chunks (eachOf chunks size) ≤ 10000 := by
  unfold partsOf
  split
  · omega
  · have : chunks / 10000 + 1 ≤ eachOf chunks size := by unfold eachOf; omega
    have : (chunks / 10000 + 1) * 10000 ≤ eachOf chunks size * 10000 :=
      Nat.mul_le_mul_right _ this
    have : (chunks - 1) / eachOf chunks size < 10000 :=
      (Nat.div_lt_iff_lt_mul (eachOf_some chunks size)).mpr (by omega)
    omega

/-- Every part but the last is whole, and has 8 MiB at least. -/
theorem no_small_part (chunks size part : Nat) (bytes : 1 ≤ size)
    (more : part + 1 < partsOf chunks (eachOf chunks size)) :
    min ((part + 1) * eachOf chunks size) chunks - min (part * eachOf chunks size) chunks
      = eachOf chunks size ∧
    8388608 ≤ eachOf chunks size * size := by
  constructor
  · have := begins_in_file more
    rw [Nat.add_mul] at *
    omega
  · have : 8388607 / size + 1 ≤ eachOf chunks size := by
      unfold eachOf
      rw [Nat.max_eq_left bytes]
      omega
    have : (8388607 / size + 1) * size ≤ eachOf chunks size * size :=
      Nat.mul_le_mul_right _ this
    have := Nat.lt_div_mul_add (a := 8388607) (b := size) (by omega)
    rw [Nat.add_mul] at *
    omega

/-- A chunk of the file is in the part that `part_of` says, which there
is, and in no other. -/
theorem in_one_part (chunks each chunk part : Nat) (some : 1 ≤ each) (inside : chunk < chunks) :
    chunk / each < partsOf chunks each ∧
    ((min (part * each) chunks ≤ chunk ∧ chunk < min ((part + 1) * each) chunks) ↔
      part = chunk / each) := by
  constructor
  · unfold partsOf
    have : chunk / each ≤ (chunks - 1) / each := Nat.div_le_div_right (by omega)
    split <;> omega
  · constructor
    · intro ⟨first, after⟩
      exact (Nat.div_eq_of_lt_le (by omega) (by omega)).symm
    · intro same
      subst same
      have := Nat.div_mul_le_self chunk each
      have := Nat.lt_div_mul_add (a := chunk) (b := each) (by omega)
      rw [Nat.add_mul]
      omega

/-- The parts follow one another, from the start of the file to its end. -/
theorem without_a_gap (chunks each : Nat) (some : 1 ≤ each) :
    min (0 * each) chunks = 0 ∧
    min (partsOf chunks each * each) chunks = chunks := by
  have := ends_the_file some (Nat.le_refl (partsOf chunks each))
  omega

/-! ## Which way a file goes -/

/-- What `way` gives. It cannot fail. -/
theorem parts.way.spec (many : U64) (any_order again : Bool) :
    parts.way many any_order again ⦃ r =>
      (r = parts.Way.Whole ↔ many.val ≤ 1) ∧
      (r = parts.Way.Parts ↔ 1 < many.val ∧ any_order = true ∧ again = false) ⦄ := by
  unfold parts.way
  by_cases one : many ≤ 1#u64
  · have : many.val ≤ 1 := by scalar_tac
    simp only [one, ite_true, WP.spec_ok]
    simp; omega
  · have : 1 < many.val := by scalar_tac
    simp only [one, ite_false]
    cases any_order <;> cases again <;> simp <;> omega

/-- What `fits` gives, as if no number were too large. It cannot fail. -/
theorem parts.fits.spec (held more most : U64) :
    parts.fits held more most ⦃ r => (r = true ↔ held.val + more.val ≤ most.val) ⦄ := by
  unfold parts.fits
  split
  · step as ⟨left, rest⟩
    simp only [decide_eq_true_eq]
    constructor <;> intro <;> scalar_tac
  · simp only [WP.spec_ok]
    constructor
    · intro no; cases no
    · intro; scalar_tac

/-! ## How many requests there are, and where one ends -/

/-- What is asked for is done. Where it is more, it is no more than it pays
to make, and that many files of the average size come to 128 MiB at most.
It cannot fail. -/
theorem parts.at_once.spec (bytes files asked small : U64) :
    parts.at_once bytes files asked small ⦃ r =>
      asked.val ≤ r.val ∧
      (asked.val < r.val →
        r.val ≤ small.val ∧ r.val * (bytes.val / files.val) ≤ 134217728) ⦄ := by
  unfold parts.at_once
  simp only [parts.SIDE_BY_SIDE]
  split
  · simp
  · split
    · simp
    · have : files.val ≠ 0 := by scalar_tac
      step as ⟨each, average⟩
      have enough : ∀ e : U64, 1 ≤ e.val → each.val ≤ e.val →
          (do
            let many ← 134217728#u64 / e
            if many ≤ asked then ok asked
            else if many < small then ok many else ok small) ⦃ r =>
              asked.val ≤ r.val ∧
              (asked.val < r.val →
                r.val ≤ small.val ∧ r.val * (bytes.val / files.val) ≤ 134217728) ⦄ := by
        intro e one most
        step as ⟨many, share⟩
        have share : many.val * e.val ≤ 134217728 := by
          rw [share]; exact Nat.div_mul_le_self _ _
        have fewer : ∀ r : Nat, r ≤ many.val → r * (bytes.val / files.val) ≤ 134217728 := by
          intro r less
          rw [← average]
          exact Nat.le_trans (Nat.mul_le_mul less most) share
        split
        · simp
        · split
          · simp only [WP.spec_ok]
            refine ⟨by scalar_tac, fun _ => ⟨by scalar_tac, fewer _ (Nat.le_refl _)⟩⟩
          · simp only [WP.spec_ok]
            refine ⟨by scalar_tac, fun _ => ⟨Nat.le_refl _, fewer _ (by scalar_tac)⟩⟩
      split
      · simpa using enough 1#u64 (by scalar_tac) (by simp_all)
      · simpa using enough each (by scalar_tac) (Nat.le_refl _)

/-- The largest number, as the translation has it. -/
theorem largest : (core.num.U64.MAX).val = U64.max := by
  simp [U64.rMax, U64.max, U64.numBits]

/-- A request that is to bring a chunk at least still does. It is longer or
shorter by less than a part, and ends where a part ends, unless no number
could say where that is. It cannot fail. -/
theorem parts.to_a_seam.spec (at_ length each : U64) (some : 1 ≤ length.val) :
    parts.to_a_seam at_ length each ⦃ r =>
      1 ≤ r.val ∧ r.val < length.val + max each.val 1 ∧ length.val < r.val + max each.val 1 ∧
      (at_.val + length.val + each.val ≤ U64.max → 1 ≤ each.val →
        (at_.val + r.val) % each.val = 0) ⦄ := by
  unfold parts.to_a_seam
  have top := largest
  generalize core.num.U64.MAX = most at *
  have as_it_is : ∀ least : U64.max < at_.val + length.val + each.val ∨
      (1 ≤ each.val → (at_.val + length.val) % each.val = 0),
      1 ≤ length.val ∧ length.val < length.val + max each.val 1 ∧
      length.val < length.val + max each.val 1 ∧
      (at_.val + length.val + each.val ≤ U64.max → 1 ≤ each.val →
        (at_.val + length.val) % each.val = 0) := by
    intro least
    refine ⟨some, by omega, by omega, fun small => ?_⟩
    rcases least with large | even
    · omega
    · exact even
  split
  case isTrue alone =>
    simp only [WP.spec_ok]
    refine as_it_is (Or.inr fun one => ?_)
    have : each.val = 1 := by scalar_tac
    rw [this]; exact Nat.mod_one _
  case isFalse together =>
    have : at_.val ≤ most.val := by rw [top]; scalar_tac
    step as ⟨room, left⟩
    split
    case isTrue far =>
      simp only [WP.spec_ok]
      exact as_it_is (Or.inl (by scalar_tac))
    case isFalse near =>
      step as ⟨stop, sum⟩
      step as ⟨over, rest⟩
      have small : over.val < each.val := by
        rw [rest]; exact Nat.mod_lt _ (by scalar_tac)
      split
      case isTrue even =>
        simp only [WP.spec_ok]
        refine as_it_is (Or.inr fun _ => ?_)
        rw [← sum, ← rest]; simp_all
      case isFalse uneven =>
        have : 1 ≤ over.val := by scalar_tac
        have seam : (stop.val - over.val) % each.val = 0 :=
          Nat.sub_mod_eq_zero_of_mod_eq (by rw [Nat.mod_eq_of_lt small, rest])
        have : over.val ≤ stop.val := by rw [rest]; exact Nat.mod_le _ _
        have forward : ∀ short : U64, short.val = each.val - over.val →
            (do
              let i1 ← most - stop
              if short > i1 then ok length else length + short) ⦃ r =>
                1 ≤ r.val ∧ r.val < length.val + max each.val 1 ∧
                length.val < r.val + max each.val 1 ∧
                (at_.val + length.val + each.val ≤ U64.max → 1 ≤ each.val →
                  (at_.val + r.val) % each.val = 0) ⦄ := by
          intro short value
          step as ⟨i1, room⟩
          split
          · simp only [WP.spec_ok]
            exact as_it_is (Or.inl (by scalar_tac))
          · step as ⟨r, longer⟩
            refine ⟨by omega, by omega, by omega, fun _ _ => ?_⟩
            have : at_.val + r.val = stop.val - over.val + each.val := by omega
            rw [this, Nat.add_mod_right, seam]
        step as ⟨short, value⟩
        split
        · split
          · step as ⟨r, shorter⟩
            refine ⟨by scalar_tac, by scalar_tac, by scalar_tac, fun _ _ => ?_⟩
            have : at_.val + r.val = stop.val - over.val := by scalar_tac
            rw [this, seam]
          · exact forward short value
        · exact forward short value

/-! ## When a part leaves -/

/-- What `pace` gives. It cannot fail. -/
theorem parts.pace.spec (in_a_row millis usual : U64) :
    parts.pace in_a_row millis usual ⦃ r =>
      (in_a_row.val < 2 → r = usual) ∧
      (2 ≤ in_a_row.val → r.val = millis.val / (in_a_row.val - 1)) ⦄ := by
  unfold parts.pace
  split
  · simp only [WP.spec_ok, implies_true, true_and]
    intro; scalar_tac
  · step as ⟨gaps, less⟩
    step as ⟨r, value⟩
    refine ⟨fun _ => by scalar_tac, fun _ => by rw [value, less]⟩

/-- What `leaves` gives: a part that is whole always leaves, one without
its first chunk never does, and any other if a chunk takes five seconds
at most. It cannot fail. -/
theorem parts.leaves.spec (in_a_row all pace : U64) :
    parts.leaves in_a_row all pace ⦃ r =>
      (r = true ↔ all.val ≤ in_a_row.val ∨ (0 < in_a_row.val ∧ pace.val ≤ 5000)) ⦄ := by
  unfold parts.leaves
  simp only [parts.PACE_MILLIS]
  split
  · simp only [WP.spec_ok, true_iff]
    left; scalar_tac
  · split
    · simp only [WP.spec_ok, decide_eq_true_eq]
      constructor
      · intro; right; constructor <;> scalar_tac
      · intro h; scalar_tac
    · simp only [WP.spec_ok]
      constructor
      · intro no; cases no
      · intro; scalar_tac

/-! ## How large the parts of an object were -/

/-- An object of `size` bytes comes in `count` parts of `part` bytes, the
last perhaps with fewer, and `part` is a whole number of MiB. -/
def MayBe (size count part : Nat) : Prop :=
  0 < size ∧ 0 < part ∧ partsOf size part = count ∧ part % 1048576 = 0

/-- What `is_cut` gives. It cannot fail. -/
@[step]
theorem parts.is_cut.spec (size count part : U64) :
    parts.is_cut size count part ⦃ r =>
      (r = true ↔ 0 < size.val ∧ 0 < part.val ∧ partsOf size.val part.val = count.val) ⦄ := by
  unfold parts.is_cut partsOf
  split
  · split
    · step as ⟨less, value⟩
      step as ⟨full, share⟩
      have : full.val ≤ less.val := by rw [share]; exact Nat.div_le_self _ _
      step as ⟨r, one⟩
      have some : size.val ≠ 0 := by scalar_tac
      simp only [decide_eq_true_eq, some, ite_false]
      rw [← value, ← share, ← one]
      constructor
      · intro same; subst same; refine ⟨by scalar_tac, by scalar_tac, rfl⟩
      · intro ⟨_, _, same⟩; scalar_tac
    · simp only [WP.spec_ok]
      constructor
      · intro no; cases no
      · intro; scalar_tac
  · simp only [WP.spec_ok]
    constructor
    · intro no; cases no
    · intro; scalar_tac

/-- The usual sizes are whole numbers of MiB. -/
@[step]
theorem parts.USUAL.spec :
    parts.USUAL ⦃ a => ∀ part ∈ a.val, part.val % 1048576 = 0 ⦄ := by
  unfold parts.USUAL
  simp only [parts.MIB]
  step*
  simp_all [Array.make]

/-- A size that was found among the usual ones may be it. -/
@[step]
theorem parts.sent_in_loop.spec (size count : U64) :
    parts.sent_in_loop size count 0#u64 0#usize ⦃ usual =>
      0 < usual.val → MayBe size.val count.val usual.val ⦄ := by
  unfold parts.sent_in_loop
  apply loop.spec_decr_nat
    (measure := fun (s : U64 × Usize) => 10 - s.2.val)
    (inv := fun (s : U64 × Usize) => 0 < s.1.val → MayBe size.val count.val s.1.val)
  · intro ⟨usual, next⟩ found
    simp only [parts.sent_in_loop.body]
    step as ⟨a, whole⟩
    step as ⟨s, same⟩
    split
    · have here : next.val < a.val.length := by scalar_tac
      have sought : (if usual = 0#u64 then do
            let i1 ← Array.index_usize a next
            let b ← parts.is_cut size count i1
            if b then Array.index_usize a next else ok usual
          else ok usual) ⦃ r => 0 < r.val → MayBe size.val count.val r.val ⦄ := by
        split
        · step as ⟨i1, value⟩
          step as ⟨b, cut⟩
          split
          · step as ⟨r, again⟩
            have ⟨bytes, large, many⟩ := cut.mp (by assumption)
            have : r = i1 := by rw [again, value]
            rw [this]
            exact ⟨bytes, large, many, whole i1 (by rw [value]; exact List.getElem_mem _)⟩
          · simpa using found
        · simpa using found
      step with sought as ⟨usual1, better⟩
      step as ⟨next1, one⟩
      exact ⟨better, by scalar_tac⟩
    · simpa using found
  · intro no; scalar_tac

/-- With larger parts there are no more of them. -/
theorem fewer_if_larger {size small large : Nat} (some : 0 < small) (less : small ≤ large) :
    partsOf size large ≤ partsOf size small := by
  unfold partsOf
  split
  · omega
  · have := Nat.div_le_div_left (a := size - 1) less some
    omega

/-- If any size may be it, then so may the fewest MiB that make no more
parts than there are, and those are no more than it. -/
theorem the_fewest_mib {size count part : Nat} (may : MayBe size count part) :
    ((size - 1) / count / 1048576 + 1) * 1048576 ≤ part ∧
    partsOf size (((size - 1) / count / 1048576 + 1) * 1048576) = count := by
  obtain ⟨some, large, same, mib⟩ := may
  have many : 0 < count := by
    rw [← same]; unfold partsOf
    split
    · omega
    · exact Nat.succ_pos _
  have all : size - 1 < part * count := by
    have := ends_the_file (chunks := size) (each := part) (part := count) large (by omega)
    rw [Nat.mul_comm]; omega
  have least : (size - 1) / count < part := (Nat.div_lt_iff_lt_mul many).mpr all
  generalize near : (size - 1) / count = l at *
  have first : (l / 1048576 + 1) * 1048576 ≤ part := by omega
  refine ⟨first, ?_⟩
  have := fewer_if_larger (size := size) (by omega) first
  have : size - 1 < (l / 1048576 + 1) * 1048576 * count := by
    have : size - 1 < (l + 1) * count := by
      rw [← near]
      have := Nat.lt_div_mul_add (a := size - 1) (b := count) many
      rw [Nat.add_mul]; omega
    exact Nat.lt_of_lt_of_le this (Nat.mul_le_mul_right _ (by omega))
  have : partsOf size ((l / 1048576 + 1) * 1048576) ≤ count := by
    unfold partsOf
    split
    · omega
    · have := (Nat.div_lt_iff_lt_mul (x := size - 1)
        (k := (l / 1048576 + 1) * 1048576) (y := count) (by omega)).mpr
        (by rw [Nat.mul_comm]; exact this)
      omega
  omega

/-- What `sent_in` gives may be the size of the parts, and it gives
nothing only if no size may be. It cannot fail. -/
theorem parts.sent_in.spec (size count : U64) :
    parts.sent_in size count ⦃ r =>
      (∀ part, r = some part → MayBe size.val count.val part.val) ∧
      (r = none → ∀ part : U64, ¬ MayBe size.val count.val part.val) ⦄ := by
  unfold parts.sent_in
  have top := largest
  simp only [parts.MIB]
  generalize core.num.U64.MAX = most at *
  split
  · simp only [WP.spec_ok]
    refine ⟨fun _ no => (by cases no), fun _ part may => ?_⟩
    have := may.1; scalar_tac
  · split
    · simp only [WP.spec_ok]
      refine ⟨fun _ no => (by cases no), fun _ part may => ?_⟩
      obtain ⟨some, large, same, _⟩ := may
      unfold partsOf at same
      split at same <;> scalar_tac
    · step as ⟨usual, found⟩
      split
      · simp only [WP.spec_ok]
        refine ⟨fun part same => ?_, fun no => by cases no⟩
        cases same
        exact found (by scalar_tac)
      · step as ⟨i, less⟩
        step as ⟨least, share⟩
        step as ⟨i1, room⟩
        split
        · simp only [WP.spec_ok]
          refine ⟨fun _ no => (by cases no), fun _ part may => ?_⟩
          have := (the_fewest_mib may).1
          rw [← less, ← share] at this
          have : U64.max = 18446744073709551615 := by simp [U64.max, U64.numBits]
          scalar_tac
        · step as ⟨i2, mibs⟩
          step as ⟨i3, another⟩
          step as ⟨part, value⟩
          have value : part.val = ((size.val - 1) / count.val / 1048576 + 1) * 1048576 := by
            rw [value, another, mibs, share, less]
          step as ⟨b, cut⟩
          split
          · simp only [WP.spec_ok]
            refine ⟨fun _ same => ?_, fun no => by cases no⟩
            cases same
            have ⟨a, b, c⟩ := cut.mp (by assumption)
            exact ⟨a, b, c, by omega⟩
          · simp only [WP.spec_ok]
            refine ⟨fun _ no => (by cases no), fun _ other may => ?_⟩
            have := (the_fewest_mib may).2
            have := cut.mpr ⟨may.1, by omega, by rw [value]; exact this⟩
            contradiction

end model
