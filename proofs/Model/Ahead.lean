-- What is proven about `model::ahead`.
--
-- `read` says how much of a file is fetched when somebody reads a piece of
-- it through a mount, and `goes_on` whether they go on with what they, or
-- somebody else, read before.
--
--   * All that is asked for and that the file has is fetched.
--   * What is fetched follows what was fetched before without a gap, and no
--     byte is fetched twice as long as a reading goes on.
--   * In all, no more is fetched than twice as much as the reading has come
--     along. Whoever reads one piece somewhere fetches that piece alone.
--   * No more than the limit is ever fetched ahead of the reading, and
--     nothing past the end of the file.
--   * All readers together do not read further ahead than they may.
--   * None of it can fail: no sum is too large and no difference below
--     zero.
module
public import Aeneas
public import Model.Funs
@[expose] public section
open Aeneas Aeneas.Std Result

namespace model

/-- What `begin` and `read` keep: a reading has not come further than the
file was asked for, and that is at most twice as far as the reading came. -/
def Sound (it : ahead.Stretch) : Prop :=
  it.start.val ≤ it.next.val ∧ it.next.val ≤ it.till.val ∧
  it.till.val - it.start.val ≤ 2 * (it.next.val - it.start.val)

/-- What `begin` gives. It cannot fail. -/
@[step]
theorem ahead.begin.spec (offset : U64) :
    ahead.begin offset ⦃ r =>
      Sound r ∧ r.start = offset ∧ r.next = offset ∧ r.till = offset ⦄ := by
  unfold ahead.begin Sound
  simp

/-- What `goes_on` gives. It cannot fail. -/
@[step]
theorem ahead.goes_on.spec (it : ahead.Stretch) (offset behind : U64) (sound : Sound it) :
    ahead.goes_on it offset behind ⦃ r =>
      r = true ↔ offset.val ≤ it.till.val ∧ it.start.val ≤ offset.val ∧
        it.next.val ≤ offset.val + behind.val ⦄ := by
  obtain ⟨began, come, _⟩ := sound
  unfold ahead.goes_on
  step*

/-- Where a piece of a file ends. -/
def endOf (offset len size : Nat) : Nat :=
  max offset (min size (offset + len))

/-- What `end_of` gives. It cannot fail. -/
@[step]
theorem ahead.end_of.spec (offset len size : U64) :
    ahead.end_of offset len size ⦃ r =>
      r.val = endOf offset.val len.val size.val ∧ offset.val ≤ r.val ∧
      r.val ≤ offset.val + len.val ∧ r.val ≤ max offset.val size.val ⦄ := by
  unfold ahead.end_of endOf
  step*
  all_goals scalar_tac

/-- What `larger` gives. It cannot fail. -/
@[step]
theorem ahead.larger.spec (one other : U64) :
    ahead.larger one other ⦃ r => r.val = max one.val other.val ⦄ := by
  unfold ahead.larger
  step*
  all_goals scalar_tac

/-- What `smaller` gives. It cannot fail. -/
@[step]
theorem ahead.smaller.spec (one other : U64) :
    ahead.smaller one other ⦃ r => r.val = min one.val other.val ⦄ := by
  unfold ahead.smaller
  step*

/-- What `read` gives. It cannot fail. -/
@[step]
theorem ahead.read.spec (it : ahead.Stretch) (offset len size limit : U64) (sound : Sound it) :
    ahead.read it offset len size limit ⦃ r =>
      Sound r ∧ r.start = it.start ∧
      r.next.val = max it.next.val (endOf offset.val len.val size.val) ∧
      it.till.val ≤ r.till.val ∧
      r.till.val ≤ max it.till.val (r.next.val + min (it.next.val - it.start.val) limit.val) ∧
      r.till.val ≤ max (max it.till.val r.next.val) size.val ⦄ := by
  obtain ⟨began, come, twice⟩ := sound
  unfold ahead.read Sound
  step*
  all_goals scalar_tac

/-- All that is asked for and that the file has is fetched, by then or
before. -/
theorem ahead.read.fetches (it : ahead.Stretch) (offset len size limit : U64) (sound : Sound it) :
    ahead.read it offset len size limit ⦃ r =>
      ∀ at_ : Nat, at_ < offset.val + len.val → at_ < size.val → at_ < r.till.val ∨
        at_ < offset.val ⦄ := by
  apply WP.spec_mono (ahead.read.spec it offset len size limit sound)
  intro r ⟨⟨_, come, _⟩, _, next, _⟩ at_ asked there
  unfold endOf at next
  omega

/-- Nothing is fetched further ahead than the limit, but for what was
fetched under another one. -/
theorem ahead.read.is_limited (it : ahead.Stretch) (offset len size limit : U64)
    (sound : Sound it) (before : it.till.val ≤ it.next.val + limit.val) :
    ahead.read it offset len size limit ⦃ r => r.till.val ≤ r.next.val + limit.val ⦄ := by
  apply WP.spec_mono (ahead.read.spec it offset len size limit sound)
  intro r ⟨_, _, next, _, till, _⟩
  omega

/-- Whoever reads one piece somewhere fetches that piece and nothing else. -/
theorem ahead.read.alone (offset len size limit : U64) (it : ahead.Stretch)
    (new : it.start = offset ∧ it.next = offset ∧ it.till = offset) :
    ahead.read it offset len size limit ⦃ r =>
      r.till.val = endOf offset.val len.val size.val ⦄ := by
  obtain ⟨start, next, till⟩ := new
  have sound : Sound it := by unfold Sound; simp_all
  apply WP.spec_mono (ahead.read.spec it offset len size limit sound)
  intro r ⟨⟨_, come, _⟩, _, comes, _, most, _⟩
  have : offset.val ≤ endOf offset.val len.val size.val := by
    unfold endOf; omega
  simp_all
  omega

/-- What `share` gives. It cannot fail. All readers together have no more
than there is. -/
@[step]
theorem ahead.share.spec (readers all most : U64) :
    ahead.share readers all most ⦃ r =>
      r.val ≤ most.val ∧ readers.val * r.val ≤ all.val ⦄ := by
  unfold ahead.share
  split
  · step*
  · step as ⟨each, value⟩
    step as ⟨r, least⟩
    have fits : readers.val * each.val ≤ all.val := by
      rw [value]; exact Nat.mul_div_le _ _
    have less : r.val ≤ each.val := by omega
    have := Nat.mul_le_mul_left readers.val less
    constructor <;> omega

end model
