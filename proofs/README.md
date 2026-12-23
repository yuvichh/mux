# Proofs

The logic in `model` that decides what happens to files is translated
from Rust to Lean 4 and proven here. A proof holds for every input, where a
test covers only the inputs someone tried.

## What is proven

The modules of `crates/model` that are translated are listed in
`PROVEN_MODULES` in `xtask/src/main.rs`, and the test
`the_committed_proofs_are_of_the_listed_modules` in `xtask/src/rules.rs`
holds the committed Lean files to that list. Each holds decisions and
nothing else, such as which file, offset and length each chunk has, or which
names a manifest may use.

The theorems are in `Model/`, one file per module, each beginning with a
plain statement of what it proves. `Model/Reconcile.lean` proves exactly
when two-way sync keeps both copies, copies in each direction, removes an
unchanged counterpart under deletion propagation or reports a conflict,
and proves how `--conflict` policies resolve conflicts. For each path,
swapping the arguments reverses the decision, an edit survives, nothing
is deleted unless requested and deleted by the other side while unchanged,
and a successful step brings both copies into agreement so the next step
does nothing. These results assume accurate digest comparisons and
faithful reads, writes and removals. They cover the decision for a single
file. They do not cover filesystem operations or crash recovery.

`Model/Ahead.lean` proves how much `mux mount` fetches when somebody reads:
all that they ask for, no byte twice as long as they go on, no more in all
than twice as much as the reading came along, and never further ahead than
the limit. Whoever reads one piece somewhere causes that piece alone to be
fetched.

`Model/Alike.lean` proves how two files are compared with as little reading
as will tell. The answer is right whatever the places say of the files: a
hint that does not match, such as an ETag that is no MD5, never makes two
files different. If a place gives a digest or a hint of one file, at most the
other is read for the first comparison. The proof takes a digest to belong
to one file only. That the digests are worked out right is tested.

`Model/Answer.lean` proves what `mux serve` answers a request for a file
with. The bytes sent are exactly those that were asked for and that the
file has, a part never reaches past the end, and a client that wants the
rest of a version that is gone is never sent a part of another. Reading
the headers and comparing the versions they name is tested.

`Model/Change.lean` proves when `mux serve --write` changes something: exactly
when it can be done, nobody else holds a lock on it, and every condition of
the request is met. What is there is replaced by what is moved or copied only
with leave, and "something new is there" is said exactly when nothing was. A
lock on a folder is on all that lies in it if it was taken so. Finding out
what is there, and doing what was decided, is tested.

`Model/Draft.lean` proves when `mux mount --write` saves a file that somebody
writes to: whenever it is closed after something was written, never when the
place has it already or it was removed, and what was written is never thrown
away.

`Model/Fresh.lean` proves when a place that is shown by `mux mount` or
`mux serve` is listed again: whenever somebody uses a listing that is older
than a second and than ten times as long as it took. So no more than a tenth
of the time goes into it. What is shown without waiting is never older than a
second or a thousand times as long as it took.

`Model/Pairing.lean` proves which of the files that a sync would remove are
taken for one that it would send: only one of the same size and time, none
for two files, and none is left out that would do for a file without one. A
small file is read to compare it, wherever it is, and a large one only on
this machine. That the two hold the same before one is moved is tested.

`Model/Sealed.lean` proves where the bytes of a file are in its encrypted
form. Two sizes never have encrypted forms of one size, so a file whose end
is missing anywhere but between two blocks is found out by its size. The
blocks read for a range of either form are blocks the file has, and hold all
of the range. That the encryption itself is that of rclone is tested against
what rclone wrote.

`Model/Retry.lean` proves when a request to a store that went wrong is made
again: at most five times, each wait four times the one before, and 34.1
seconds of waiting in all, unless the store says how long to wait. A store
that asks for more than 30 seconds is not asked again, and one that never was
reached is not waited for. That what went wrong is told right is tested.

`Model/Parts.lean` proves how a file is cut into the parts a store takes: no
more than 10,000, each of 8 MiB at least but the last, and every chunk in
one of them and in no other. A file goes in parts only if the store takes
them in any order and nobody wants its bytes again, a request that is cut to
end at a seam ends at one and brings a chunk at least, and what is held in
memory stays within what may be. The size of parts that is worked out for an
object of S3 makes as many parts as it has, and one is found whenever a whole
number of MiB does. That the store has the parts it said it has
is up to the store, and is tested against one that forgets them.

`Model/Room.lean` proves the sums of `mux df`: blocks are counted in bytes
exactly or not at all, what is free is never less than nothing, and a number
is worked out only from two that are known.

`Model/HardLink.lean` proves exactly when each row of the version 2
hard-link table is accepted. Both entry indices are in bounds, the target
is earlier and is not the root, and the alias follows the previous alias.
Both must be regular files of equal length, with matching metadata and
chunk digests, and the target cannot itself be an alias. As with the
other decisions, tests check what the decoder supplies to the decision:
the previous index, file sizes, earlier aliases and equality comparisons.

`Model/AttrLimit.lean` proves the exact bounds on a version 3 attribute's
row and entry indices, name length and value length, given the decoder's
namespace and entry-kind checks. The byte comparisons, ordering and
filesystem calls are tested separately.

`Model/Account.lean` proves that an account ID cannot be the all-ones
sentinel and that the name length is bounded, given the caller's checks
on its characters. It also proves that a local name lookup takes priority
over the recorded number and that a missing lookup uses that number.
The lookup itself and the operating system's permission checks are tested.

`Model/AclLimit.lean` proves the bounds on ACL rows and entry references,
that the two fields cannot both be empty, and that defaults require an
eligible directory. It also proves that applying a list requires both a
receiver request and a matching ACL kind. The caller supplies eligibility
and kind equality. Native ACL parsing and filesystem operations are tested.

`Model/Types.lean` and `Model/Funs.lean` are generated from the Rust, by
[Charon](https://github.com/AeneasVerif/charon) and
[Aeneas](https://github.com/AeneasVerif/aeneas). Do not edit them by hand.
When a change to the Rust alters them, commit them together with it.

## Are the statements right?

A proof shows that the code does what a statement says. It does not show
that the statement says what was meant. A check of names could be proven
"never to accept an unsafe name" and reject every name there is. Three
things are done about that.

**Statements say what comes back, for every input.** "Exactly when", not
"only if", and in words defined apart from the code: a bit is set, a path
is made of safe names, a count is the number of chunks not in place.

**A condition is one that something meets.** Where a statement holds only
for a bitfield that is tidy, or an assembly that is well formed, another
proof shows that the functions that build such a thing give one, and that
those that change it keep it one.

**Deliberate bugs are put in, and the proofs have to notice.** Each small
change that `cargo mutants` can make to the seven modules is made in turn:
an operator swapped, a function made to return a constant. The Lean is
generated again and every proof checked. A change that every proof
survives shows something the statements do not say.

This was first done on 18 November 2026
([#91](https://github.com/yuvichh/mux/issues/91)):

| | Changes | Noticed | Not noticed |
| --- | ---: | ---: | ---: |
| The proofs as they were | 348 | 293 | 55 |
| Those 55, against the proofs as they are | 55 | 52 | 3 |
| All 348 again, against the proofs as they are | 348 | 345 | 3 |

What the 55 showed:

- Ten functions had no statement at all, among them the count of the bits
  that are set, the check of a bitfield from another machine, and whether
  an assembly is complete. Forty-two of the 55 were changes to those.
- Behind those was a fault. A bitfield can have bits set past its end, in
  the unused part of its last byte, and the count counted them. With
  three of four chunks in place and one such bit set, as many bits are
  set as there are chunks, and an assembly said it was complete with a
  chunk missing. An assembly now takes only a bitfield that the check
  accepts, and it is proven that `new`, `full`, `set` and `clear` never
  make one with such a bit.
- Two functions were proven only not to fail: the one that makes a letter
  small and the one that knows a part file's name. So nothing proved that
  a name the checks accept is not the name of a part file. With the `!`
  taken away from "and it is not a part file's name", every proof still
  passed.
- The checks of names and link targets were proven in one direction. A
  name of exactly the greatest length allowed could be refused, and a
  link target likewise, and every proof still passed.

A change counts as noticed when any proof fails, and that may be a lemma
about a loop which is stronger than the statement about the function. So
the statements were read as well, for the two shapes that hide a weak one:
one direction only, and "cannot fail" with nothing about the result.
Reading found what the bugs did not:

- Every check of a path was proven never to accept what is unsafe, and
  nothing said it accepts what is safe. They are now proven to accept
  exactly the safe names, paths and link targets.
- `claim` was proven to hand out a chunk that can be claimed. It is now
  proven to hand out the first one going round from the cursor, which is
  what a transfer relies on to read chunks in a row.

The last row is the whole run made a second time, to see that nothing the
old proofs noticed had slipped out of the new ones. It had not: the three
left over are the same three.

The three that are still not noticed change nothing, so no statement
could notice them. Each turns `<` into `<=`, or `>` into `>=`, at a place
where that cannot matter:

- in `Bitfield::full`, "there is at least one byte", asked where the
  length has just been found not to be a multiple of eight;
- in `Layout::locate`, "what is left of the file is less than a chunk",
  where being equal gives the same length either way;
- in `precedes`, "this byte is smaller than that one", asked right after
  finding that the two are not the same.

The run is made by hand for now, on a machine with the Lean tools: about
two hours. It is not yet a recipe.

## What is trusted

A proof is only as good as what it rests on. Here that is:

- Lean's kernel, and the Rust compiler.
- Charon and Aeneas: that the Lean they produce means the same as the Rust.
- What a decision is told. `mirror::step`, `mirror::reconcile`, `listing::fate` and `object`
  are each shown one thing and told the rest: whether two files hold the
  same, whether a path was listed before, how much of a file this machine
  holds. The theorems are about a decision that is told the truth. That
  the code around it tells the truth is tested, on generated inputs and by
  the conformance suites, and is not proven: it is made of maps, strings
  and answers from a disk or a store, which the translator does not read.
- `Model/FunsExternal.lean`: models, written by hand, of the three
  standard-library functions the code calls that Aeneas does not define
  (`u32::try_from(u64)`, `usize::try_from(u64)` and `u8::count_ones`).
  `cargo xtask proofs` fails if the code starts calling one that has no
  model, so this list cannot grow unnoticed.

Nothing here says anything about disks, networks or time. Those are covered
by tests, fuzzing and simulation.

## Writing code that can be proven

The translator accepts a plain subset of Rust, and the test
`proven_modules_are_written_plainly` in `xtask/src/rules.rs` holds the
proven modules to it.

## Setting up

1. Install [elan](https://github.com/leanprover/elan), the Lean version
   manager. It reads `lean-toolchain` and fetches the right Lean.
2. Download the Aeneas release named by `AENEAS_RELEASE` in
   `xtask/src/main.rs` for your platform, unpack it, and put the folder on
   your path. It contains both `aeneas` and the matching `charon`.
3. In this directory, run `lake exe cache get` once. It downloads the
   compiled maths library instead of building it, which would take hours.
4. Run `just proofs` from the repository root.

To move to a newer Aeneas, change `AENEAS_RELEASE`, the `rev` in
`lakefile.toml` and `lean-toolchain` together. The last two come from the
Aeneas repository at that release: `backends/lean/lean-toolchain`.
