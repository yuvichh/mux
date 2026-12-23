# Performance

How speed is measured, what guards it, and what has been learnt: what
helped and what did not, so the same ground is not covered twice.

The measurements are run with five recipes: `just bench`, `just transfer`,
`just far`, `just fetch` and `just delta`. The `justfile` says what each
one is and how it is run.

## Instruction counts

`just bench` prints the count of every benchmark in
`benches/instructions.rs`, and only two counts taken on the same machine
with the same compiler may be compared: another compiler or processor gives
other figures.

### Running them

They need Linux, because Valgrind does not run on current macOS or on
Windows. They need Valgrind 3.20 or later, from the system's packages, and a
`gungraun-runner` of the version that `gungraun` has in `Cargo.lock`.

### The gate

Two builds of the same code can differ by a few instructions, because the
path of the source tree ends up in the binary. Beyond that the counts are
exact.

A pull request that has to raise a count beyond the limit set in
`benches/instructions.rs` records the count before and after in this
document, and says in its description what the extra instructions buy.

A pull request that adds a hot path adds a benchmark for it. A new benchmark
has nothing to be compared with, so it passes the first time.

## Timed transfer

`benches/transfer.rs` lists the settings. Put `MUX_BENCH_DIR` on a RAM disk
or tmpfs, or the disk is what gets measured.

The `Bench` workflow keeps the output of each night's run as an artifact.
That list of runs is the history. A hosted machine is shared and its
hardware changes, so read the history for a trend over weeks and not for the
difference between two nights.

### Figures

All figures below are loopback transfers of a 1 GiB file from one seeder
unless stated. Loopback has no loss, no latency and no network card, so they
show CPU cost per byte, not what a real network delivers. Treat differences
under about 15% as noise.

| Machine | Throughput | CPU seconds per GiB | Indexing |
| --- | ---: | ---: | ---: |
| Linux, Intel Core i5-10200H (4 cores), data on tmpfs, 17 November 2026 | 441 MiB/s | 6.82 | 11,114 MiB/s |
| The same machine, with connections made by iroh, 18 November 2026 | 472 MiB/s | 6.52 | 10,592 MiB/s |

The three sections that follow, up to "Changes that did not help", come
from one laptop (Apple M4) and a Linux container running on it. The sections
after those name their own machines.

## Where the CPU goes

**macOS.** About 70% of CPU time is system time, and it tracks the number of
packets, not the number of bytes. macOS sends and receives one UDP packet per
system call.

| Datagram size | Throughput | CPU seconds per GiB |
| ---: | ---: | ---: |
| 1452 bytes | 394 MiB/s | 8.50 |
| 4000 bytes | 880 MiB/s | 4.15 |
| 9000 bytes | 1391 MiB/s | 2.66 |

**Linux.** This was measured with quinn, the QUIC library before iroh's.
quinn handed the kernel many packets per call, so the same transfer ran at
680 to 830 MiB/s and 5 to 6 CPU seconds per GiB without any tuning. A `perf`
profile shows no single hotspot. Roughly a fifth of samples are BLAKE3, a
fifth are the kernel copying data to and from user space, under a tenth is
AES-GCM, and the rest is spread across QUIC bookkeeping and scheduling. That
profile includes the benchmark's own data generation and indexing, so read
it as proportions, not exact shares.

## Changes that helped

| Change | Platform | Effect |
| --- | --- | --- |
| Datagrams up to 8952 bytes when path MTU discovery allows. Measured with quinn, and no longer in effect: with iroh a datagram stops at 1472 bytes | macOS | 365 → about 1350 MiB/s on loopback; needs a route with a large MTU |
| The same | Linux | Within noise |
| Batched UDP calls (`fast-apple-datapath`). Measured with quinn. The feature is still on with iroh, where the gain was not measured again and the large datagrams are gone | macOS | 16–21% at the standard datagram size, 20–30% with large datagrams |

## Changes that did not help

Each was built and measured, then dropped.

| Change | Result |
| --- | --- |
| Keep files open instead of reopening per chunk | No change in throughput or CPU (8.6 vs 9.1 CPU seconds per GiB, inside the noise) |
| Reuse chunk buffers instead of allocating per request | No change (3.74 vs 3.71 CPU seconds per GiB) |
| Larger UDP socket buffers (2 to 7 MiB) | Fewer lost packets with three seeders, but no gain in throughput |
| More seeders on loopback | Throughput stays flat; the downloader is the limit |

## Part files

Downloads used to be written straight into files under their final names.
They now go to a part file that is flushed and renamed into place when whole
([#14](https://github.com/yuvichh/mux/issues/14)). Measured on Linux
(Intel Core i5-10200H), before and after:

| Measurement | Before | After |
| --- | ---: | ---: |
| One 1 GiB file, tmpfs: throughput | 436 MiB/s | 435 MiB/s |
| One 1 GiB file, tmpfs: CPU seconds per GiB | 6.85 | 6.78 |
| 2000 files of 128 KiB, btrfs: CPU seconds per GiB | 8.07 | 9.94 |
| `build_artifact`, instructions | 5,149,624 | 5,191,641 (+0.8%) |
| `decode_artifact`, instructions | 5,998,194 | 6,040,211 (+0.7%) |
| `read_chunks`, instructions | 945,405 | 909,772 (-3.8%) |

For a large file nothing changes. The manifest checks rose by under one
percent, which is the new rule that no name may end in `.mux-part`.

Many small files cost about a quarter more CPU, all of it in the kernel.
Each file was then flushed and renamed as its last chunk arrived, while other
files were still being written, where before every file had been flushed in
one pass at the end. Wall time for that case is not in the table: on this
disk it ranged from 7 to 190 MiB/s between identical runs, before and after.

One version was built, measured and dropped:

| Change | Result |
| --- | --- |
| Flush the directory after every rename | CPU for 2000 small files rose from 8.1 to 13.1 seconds per GiB, and throughput fell several times over. Directories are now flushed once, when the download completes. A power cut before that can undo a rename, and the next run finds the file whole under its part name and renames it again. |

Since [#132](https://github.com/yuvichh/mux/issues/132) files are flushed
together and not each by itself: see
[Small files and the flush](#small-files-and-the-flush).

`store_chunks` replaces `write_chunks`. The old benchmark measured a bare
write of 7,701 instructions for 16 chunks. Storing a chunk now includes
checking it against the manifest, which a download always did, one step
earlier, so the figure is nearly all hashing: 16 times `hash_chunk`.

## Manifest format 1

The manifest gained a format version, entries for directories and links,
permissions and times, and a content id kept apart from the artifact id
([#15](https://github.com/yuvichh/mux/issues/15)). Instructions,
before and after:

| Benchmark | Before | After |
| --- | ---: | ---: |
| `build_artifact` | 5,191,641 | 5,422,858 (+4.5%) |
| `decode_artifact` | 6,040,211 | 5,009,843 (-17.1%) |

Building checks more than it did: every entry's directory has to be listed,
and there are two identifiers to derive. Decoding got cheaper, although it
checks more too, because of one choice that was measured first.

| Change | Result |
| --- | --- |
| Derive the artifact id from the whole encoded manifest, and the content id from the content | Tried first. The content, which is nearly all of a manifest, is hashed twice. |
| Derive the artifact id from the content id and the metadata | Kept. The content is hashed once, and the artifact id still pins it. |

No other benchmark moved.

## Places and the engine

Storage was split in two
([#17](https://github.com/yuvichh/mux/issues/17)). A place, such as a local
folder, only moves bytes. The engine's store checks each chunk and decides
when a file is whole, for whatever place it is given. A chunk goes through
the same steps as before, and they cost the same:

| Measurement | Before | After |
| --- | ---: | ---: |
| `read_chunks`, instructions | 909,183 | 908,460 (-0.1%) |
| `store_chunks`, instructions | 41,931,238 | 41,929,685 (0.0%) |
| One 1 GiB file, throughput | 423 MiB/s | 416 MiB/s |
| One 1 GiB file, CPU seconds per GiB | 6.77 | 6.81 (+0.6%) |
| 1 GiB in 2000 files, throughput | 438 MiB/s | 430 MiB/s |
| 1 GiB in 2000 files, CPU seconds per GiB | 6.88 | 6.95 (+1.0%) |

The timed rows are the median of five loopback runs on the Linux machine in
the table above. The runs of one build differ from each other by more than
the two builds differ, so the timed rows show no change.

The instruction benchmarks run the store's steps on one thread, through the
folder. The engine runs the same steps on a thread that may wait.

One design was measured and dropped:

| Change | Result |
| --- | --- |
| Every operation on a place returns a future, and a folder does each one on a thread of its own choosing | Tried first. Checking a chunk and writing it became two hand-offs between threads where there had been one, and CPU seconds per GiB rose by 1.3% (6.86 against 6.77). |
| Reading returns a future. Writing is a plain call, which the engine makes on the thread that has just checked the chunk | Kept. One hand-off for each chunk, as before. |

The loop that fetches chunks then moved from `peer` to the engine, where it
works for any supplier and not only for another machine. It gained four
rules that keep a transfer from stalling (see
`crates/engine/src/transfer.rs`), and each chunk that arrives is now stored
and counted in a task of its own. None of it shows in the
figures:

| Measurement | Before | After |
| --- | ---: | ---: |
| All eight instruction benchmarks | | identical, to the instruction |
| One 1 GiB file | 414 MiB/s, 6.83 CPU s/GiB | 386 MiB/s, 6.80 CPU s/GiB |
| 1 GiB in 2000 files | 431 MiB/s, 6.88 CPU s/GiB | 434 MiB/s, 6.95 CPU s/GiB |
| One 1 GiB file from two seeders | 654 MiB/s, 6.68 CPU s/GiB | 646 MiB/s, 6.65 CPU s/GiB |

## Connections by iroh

`peer` made its connections with quinn until
[#19](https://github.com/yuvichh/mux/issues/19) moved it to
[iroh](https://github.com/n0-computer/iroh), which reaches machines behind
routers and has a QUIC of its own. The same loopback transfer, before and
after:

| Machine | quinn | iroh |
| --- | ---: | ---: |
| Linux, Intel Core i5-10200H, 1 GiB on tmpfs, median of five | 441 MiB/s, 6.82 CPU s/GiB | 472 MiB/s, 6.52 CPU s/GiB |
| macOS, Apple M4, 512 MiB, median of five | about 1,350 MiB/s (measured when large datagrams went in) | 328 MiB/s, 9.84 CPU s/GiB |

On Linux nothing was lost. On macOS loopback the rate fell to a quarter,
and the reason is the size of a datagram. With quinn a datagram grew to
8952 bytes where the route could carry it, and on macOS, which pays for
each packet with a system call, that was worth nearly four times the
throughput. An iroh endpoint accepts datagrams of up to 1472 bytes and has
no setting for more.

This is the cost on a route with a large MTU, which is loopback and a
network of jumbo frames. On the usual 1500-byte network a datagram could
not grow past 1472 bytes before either, and the figure to compare with is
the 365 MiB/s that macOS reached at that size. With chunks sent one after
another ([#80](https://github.com/yuvichh/mux/issues/80)) the same macOS
transfer runs at 361 MiB/s and 7.7 CPU seconds per GiB.

What iroh adds to the binary and to the list of crates that ship is in the
pull request for #19.

### Over links like real ones

The rows of "Links like real ones" below, with quinn and with iroh, both
with the change of #80. MiB/s, one run each, 18 November 2026.

| Link, round trip | File | quinn | iroh |
| --- | ---: | ---: | ---: |
| 1 Gbit/s, 100 ms | 1 GiB | 91.3 | 90.4 |
| 1 Gbit/s, 20 ms | 1 GiB | 107.1 | 108.3 |
| 100 Mbit/s, 50 ms | 128 MiB | 10.7 | 10.6 |
| 100 Mbit/s, 200 ms | 128 MiB | 8.8 | 8.7 |
| 100 Mbit/s, 600 ms | 128 MiB | 5.5 | 5.3 |
| 0.5 Mbit/s, 50 ms | 4 MiB | 0.056 | 0.056 |
| 100 Mbit/s, 50 ms, 1% loss | 64 MiB | 1.03 | 0.59 |

Nothing is lost on a link without loss. With loss iroh's QUIC did worse in
each of three runs (0.57 to 0.68, against 0.78 to 1.06 in four runs with
quinn). Both are far below what the link carries, and what closes that gap
is the congestion control:
[#82](https://github.com/yuvichh/mux/issues/82) has the first figures for
both.

### The other congestion control

`--congestion bbr` is BBR in its third version here, where the library
used before had the first. It is measured under
[Packets lost for other reasons](#packets-lost-for-other-reasons).

### Between two real machines

A laptop on Wi-Fi fetched 20 MiB from a machine on the same home network,
with a ticket that named the seeder by its key and gave no address. The
two met by way of a public relay, and iroh found the direct route between
them by itself within the first second: the log shows the connection move
from the relay to the seeder's address on the home network. It took 21.6
seconds, and the checksums were equal. `ssh` moves the same 20 MiB over
the same link in 21.3 seconds. That link carries 10 Mbit/s, which is what
the seeder's network card had agreed with its switch.

## Next to scp, rsync and sftp

mux is meant to take the place of `scp`, `rsync` and `curl`, so it is timed
next to them. This is a copy **from a machine reached by SSH**
(`mux cp host:path folder/`, [#131](https://github.com/yuvichh/mux/issues/131)),
over SFTP on one SSH connection, with nothing of mux on the other machine.

A laptop (macOS 26, Apple silicon) copied from a Linux machine on the same
home network, three times with each tool, the tools taking turns. The link
carries about 17 MiB/s. Both ends have OpenSSH 10.5. The other machine has
rsync 3.5, and the laptop the `openrsync` that macOS ships.

| | One file of 512 MiB | 3,000 files of 16 KiB (47 MiB) |
| --- | ---: | ---: |
| `mux cp` | 16.9 to 17.3 MiB/s | 2.6 to 4.6 s (was 9.4 to 11.2 s) |
| `scp -r` | 15.6 to 21.4 MiB/s | 104 to 134 s |
| `sftp -r` | 16.1 to 17.8 MiB/s | 107 to 141 s |
| `rsync -a` | 16.2 to 19.2 MiB/s | 2.2 to 4.1 s |

- **A large file** goes as fast as the link carries it, with every tool.
- **Many small files** are where the tools differ. `scp` and `sftp` take
  each file in turn and wait for each answer: 35 to 47 milliseconds a file.
  mux has many files in flight on the one connection, and is thirty times
  as fast as they are. `rsync` sends everything as one stream, and is a
  little faster than mux: 2.0 to 3.6 s in the runs that gave mux 2.6 to
  4.6 s.
- **What held mux back there was not the network.** When the table was
  first made mux took 9.4 to 11.2 s, three to four times as long as
  `rsync`, and the same files copied from one folder to another on the
  laptop took 11 s where `cp -R` takes under one. It was the flush that
  makes a named file whole after a power cut, paid once for each file.
  It is now paid once for many: see [the next part](#small-files-and-the-flush).
- A copy of the 512 MiB file that was killed after nine seconds and run
  again kept the 140 MiB it had and fetched the rest. `scp` starts again.
  A second run of a finished copy of the 3,000 files reads nothing and
  takes 0.3 s.

The same copies were timed again once the flush was shared, with `rclone`
1.76 beside the others. The link carried about 26 MiB/s that day. Three
rounds of the small files and two of the large one, the tools taking
turns:

| | One file of 512 MiB | 3,000 files of 16 KiB (47 MiB) |
| --- | ---: | ---: |
| `mux cp` | 20.1 to 20.3 s | 2.4 s |
| `rsync -a` | 19.2 to 20.9 s | 2.0 to 2.4 s |
| `scp` | 19.6 to 19.9 s | not timed again |
| `rclone copy` | 23.1 to 23.3 s | 104 to 116 s |
| `rclone copy --transfers 16 --checkers 16` | | 39 to 65 s |

`rclone` reached the machine with `--sftp-ssh "ssh host"`, so that it used
the same `ssh` as the others. On small files mux is now level with
`rsync`, and forty times as fast as `rclone` as it comes.

**The other way**, to the Linux machine (`mux cp folder host:path`,
[#140](https://github.com/yuvichh/mux/issues/140)). The laptop's link
carried 15 to 20 MiB/s upward that day. Four rounds of the small files and
two of a file of 256 MiB:

| | One file of 256 MiB | 3,000 files of 16 KiB (47 MiB) |
| --- | ---: | ---: |
| `mux cp` | 16.3 to 17.8 s | 3.4 to 4.4 s |
| `rsync -a` | 15.6 to 17.1 s | 2.5 to 3.3 s |
| `scp` | 14.8 to 18.0 s | 105 s, once |

- A large file goes as fast as the link carries it, with each of them.
- Small files take mux a third longer than `rsync`, and `scp` thirty times
  as long as mux. Each small file is three exchanges with the other machine
  (make it, write it, name it), and a round trip was 5.6 ms. What makes
  that quick is having 128 files on their way at once.
- How it got there, on the same 3,000 files: 10.0 s as first written;
  4.5 to 5.8 s with no notes kept for a file of one chunk, which had been
  two more exchanges for each file before the first byte of it, and 32
  files at once; 3.4 to 4.4 s with 128. The exchange that names a file
  could still be left unwaited for, and is the next thing to try.
- **A flush for each file on the other machine** (`fsync@openssh.com`) was
  tried and is not done: the small files took 5.1 to 26.2 s with it where
  they took 3.3 to 6.5 s without in the same three rounds, and the large
  file 18.6 to 42.4 s where it took 16.6 to 19.7 s. `scp`, `rsync` and
  `sftp` do not flush either.

The tools that need no SSH are in [Next to croc and sendme](#next-to-croc-and-sendme).

## Small files and the flush

mux gives a file its final name only when its bytes will last through a
power cut. That takes a flush, and a flush costs the same for one file as
for a thousand. It used to be done for each file
([#132](https://github.com/yuvichh/mux/issues/132)). Now a file that is
whole waits under its part name, and all that wait are flushed together and
then named. [How it works](how-it-works.md) says what that is on each
system and when it is done.

What each way of flushing costs was timed first, by a program that does
nothing else: it writes 3,000 files of 16 KiB under part names, makes them
last, and renames them. Three runs each, the ways taking turns.

| For each file | Once for all | macOS, APFS | Linux, btrfs |
| --- | --- | ---: | ---: |
| nothing | nothing | 0.26 to 0.31 s | 0.09 to 0.12 s |
| `F_FULLFSYNC` on macOS, `fsync` on Linux: what mux did | nothing | 11.9 to 12.5 s | 2.6 to 6.7 s |
| `fsync` | one `F_FULLFSYNC` | 0.32 s | |
| `fsync` | one `F_FULLFSYNC` for each 256 files | 0.34 to 0.36 s | |
| `fsync` | one `F_FULLFSYNC` for each 64 files | 0.50 to 0.53 s | |
| nothing | one flush of the file system (`syncfs`; on macOS `fsync_volume_np`) | 0.34 to 0.35 s | 0.35 to 1.4 s |
| nothing | one flush of the file system for each 256 files | 0.64 to 0.68 s | 0.68 to 3.0 s |

On macOS an `fsync` costs next to nothing and one `F_FULLFSYNC` about four
milliseconds, so the first is done for each file and the second once. On
Linux an `fsync` costs one to two and a half milliseconds on this disk and
`syncfs` about fifty, whatever the number of files, so `syncfs` is done
once. The Linux machine was in use, and its last round was two to four
times slower in every row.

Then `mux cp` itself, before and after, next to the tools it is to take the
place of. The same 3,000 files, 47 MiB, the tools taking turns.

| | macOS, folder to folder | Linux, folder to folder | From the Linux machine over SSH (Wi-Fi) |
| --- | ---: | ---: | ---: |
| `mux cp` before | 9.9 to 11.1 s | 0.79 to 0.83 s | 11.0 to 12.3 s |
| `mux cp` now | 0.42 to 0.55 s | 0.22 to 0.24 s | 2.6 to 4.6 s |
| `cp -R` | 0.60 to 0.65 s | 0.10 s | |
| `rsync -a` | 0.60 to 0.64 s | 0.19 to 0.22 s | 2.0 to 3.6 s |

- **On macOS** (Apple silicon, APFS; five rounds) mux is twenty times as
  fast as it was, and faster than `cp -R` and `rsync`, neither of which
  makes anything last.
- **On Linux** (btrfs with compression on an encrypted disk; eight rounds)
  it is three to four times as fast as it was, level with `rsync`, and
  takes a little over twice what `cp` takes. The figures are those of the
  first four rounds. In the other four something else used the disk, and
  mux took 1.0 to 3.7 s before and 0.22 to 1.0 s now. `cp` was run with
  `--reflink=never`. Left to itself it copies no bytes on btrfs, and takes
  0.05 s. mux checks every byte it copies and flushes three or four times
  in the whole copy, which `cp` does not. How much of the difference each
  of the two is was not measured.
- **Over SSH** the laptop copied from the Linux machine, four rounds. mux
  is now within a second of `rsync`.
- **One file of 512 MiB** on macOS took 0.35 to 0.40 s before and 0.35 to
  0.39 s now, six rounds: nothing changes for a large file, which is
  flushed by itself as it always was.

How often to flush is not a number that suits every disk. The time from
one flush to the next is ten times what the last one took, at least ten
milliseconds and at most a second. So the flushes take about a tenth of a
copy at most, wherever it runs.

Looked at and not done:

| Change | Why not |
| --- | --- |
| A lighter flush for each file, trusting the file system to write a file's bytes before a rename of it | ext4 promises that only for a rename that replaces a file, not for a new name, and nothing promises it for APFS. |
| On macOS, a flush of the whole volume and no `fsync` for each file | No faster than `fsync` for each and one `F_FULLFSYNC` (the table above), and it also writes out what every other program has waiting. |
| A thread that names the files that wait after a while | A folder that acts later by itself can meet a second opening of the same folder. Files are named as chunks arrive and when the copy ends, which needs no thread. A file can wait longer than a second only while nothing arrives at all. |
| A flag that turns the flush off | Out of scope: a file with a final name is whole, with no exception to remember. |

Not measured: ext4 and XFS, where `fsync` and `syncfs` cost differently
from btrfs, and Windows, where each file is still flushed by itself.

## Four words: before the copy starts

`mux send` and `mux get` with four words spent most of their time on things
that are not the copy ([#138](https://github.com/yuvichh/mux/issues/138)).
Both ends on one network, finding each other by way of the public relays, a
folder of 4 MiB, four or five runs each:

| | Before | Now |
| --- | ---: | ---: |
| `mux send` until a person is shown the words | 3.6 s | 0.1 to 0.2 s |
| `mux get WORDS` | 4.8 to 5.0 s | 1.8 to 1.9 s |
| `send`, and a `get` started by a program the moment it has the words | 8.5 s | 5.5 s |

Where the five seconds of `get` went, from its log with a time on each
line:

| Step | Before | Now |
| --- | ---: | ---: |
| Find the other machine by its key, and reach it | 1.5 s | 1.5 s |
| Shut down the node that asked what the words stand for | 1.0 s | |
| Reach the other machine again, with a second node | 1.2 s | |
| Copy 4 MiB | 0.15 s | 0.15 s |
| Shut down | 1.0 s | 0.25 s at most |

- **One node** now asks what the words stand for and fetches it.
- **Shutting down** a node tells the other machines at once, and then
  listens for three round trips in case they did not hear: a second,
  through a relay. A command that has what it came for now waits a quarter
  of a second at most. This is so for every command that ends by itself,
  not only for `get`.
- **`send` shows the words** as soon as what it sends is hashed, while it
  makes itself reachable. A program reading its standard output gets them
  only when the machine can be reached, so one that fetches at once finds
  it: that is the 3.6 s of the 5.5 s in the last row.

What is left is the finding. Of the 1.5 s, 0.25 s is the lookup of the key,
0.55 s the connection to the relay and 0.7 s the handshake through it. The
3.5 s a sender needs to be reachable is iroh's report on the network, which
on a network with no working IPv6 waits three seconds for an answer that
does not come. Neither was changed.

## Next to croc and sendme

`mux send` and `mux get` are for two machines that cannot `ssh` to one
another. The tools people reach for there are `croc` and `sendme`, and
`sendme` is built on the same library as mux (iroh).

A Linux machine sent and a laptop on Wi-Fi received, both on one home
network, each tool as it comes: its own relays, its own defaults, nothing
told about the other machine. croc 11.6.5 and sendme 0.37.1, the builds
their projects release. The receiver was started by a program the moment
the sender had shown its code or ticket, and is timed from then to its end.
The tools took turns.

| | Until a program has the code | 8 files, 4 MiB | 3,000 files of 16 KiB | One file of 512 MiB |
| --- | ---: | ---: | ---: | ---: |
| `mux send`, `mux get` | 3.6 to 3.8 s | 2.0 to 2.4 s | 3.8 to 3.9 s | 12.6 to 20.6 s |
| `sendme` | 3.6 to 3.7 s | 2.5 to 3.0 s | 4.7 to 5.8 s | 12.9 to 21.0 s |
| `croc` | 0.1 to 0.5 s | 6.1 to 8.3 s | 26.5 to 40.5 s | 142 to 229 s |

Three or four runs of the small folder, three to five of the 3,000 files,
six of the large file for mux and sendme and two for croc.

- **A large file**: mux and sendme are level, and the link is the limit.
  It carried 25 MiB/s when the runs began and 40 MiB/s when they ended,
  and the two tools moved together: 20.3 and 21.0 s in the first round of
  four, 12.6 and 12.9 s in the last.
- **Many small files**: mux takes three quarters of the time sendme does,
  and a tenth of croc's. One of croc's five runs ended without the two
  sides finding each other.
- **croc was slow here for a reason that is not croc's design.** It said
  it received from the home network's public address: the bytes went out
  to the router and back, at 2 to 4 MiB/s. On a network where its search
  for the other machine works it is faster than this.
- **The wait before a code.** croc has a code at once, because all it
  needs is its relay. mux and sendme need 3.6 s: iroh's report on the
  network, which here waits three seconds for an answer over IPv6 that
  does not come. mux shows the words to a person after 0.1 to 0.2 s all the
  same, and holds them back only from a program
  ([above](#four-words-before-the-copy-starts)).
- What each makes last: mux flushes every file to the disk before it has
  its name. croc and sendme do not flush.

Not timed: `magic-wormhole`.

## Files with holes

A file of 4 GiB with 4 MiB of data in each of four places, and nothing but
holes between them, copied on a laptop (Apple M4) to the same external disk
(APFS) on 2026-12-23. `cp` clones the file, which copies nothing.

| Copy | Time | Room it takes |
| --- | ---: | ---: |
| `mux cp disk out`, before | 4.9 s | 4 GiB |
| `mux cp disk out` | 1.0 s | 16 MiB |
| `rsync -a` | 17.8 s | 4 GiB |
| `rsync -aS` | 12.3 s | 52 MiB |
| `cp` | 0.04 s | 16 MiB |
| `mux cp TICKET out/` from a second mux on the same machine, before | 19.7 and 24.5 s | 4 GiB |
| `mux cp TICKET out/` likewise | 0.1 and 0.2 s | 16 MiB |

Each stretch of 64 KiB that is all zeros is held against what the file has
there, and is written only if that is something else. A chunk of zeros whose
digest is known is taken to be in a new file from the start, so it is not
fetched.

It costs nothing that can be measured for a file without holes. 1 GiB of
random bytes on a RAM disk, seven runs of each in turn: a median of 0.53
seconds before and 0.54 after, with 0.38 to 1.14 and 0.34 to 1.02 seconds
between the fastest and the slowest.

What is left is the reading: 4 GiB of zeros are read from the holes and
hashed, at 4 GiB/s.

## Web downloads

`just fetch URL` fetches one web address into a folder, three times, and
reports throughput and CPU seconds per GiB
([#18](https://github.com/yuvichh/mux/issues/18)). The server is whatever
answers at the address, so other tools can be timed fetching the same file
from the same server:

```console
$ just fetch http://127.0.0.1:8098/big.bin 4      # four streams
$ just fetch http://127.0.0.1:8098/big.bin 1      # one stream
$ time curl -s -o big.bin http://127.0.0.1:8098/big.bin
$ time aria2c -q -x 4 -s 4 --file-allocation=none -o big.bin http://127.0.0.1:8098/big.bin
```

`benches/web.rs` lists the settings.

The figures are for a 1 GiB file of random bytes, served by nginx 1.30
(`sendfile on`) on the Linux machine in the table above, with the file and
the copy both on tmpfs. Each is the median of five runs on 18 November
2026.

| Tool | Connections | Throughput | CPU seconds per GiB |
| --- | ---: | ---: | ---: |
| mux | 4 | 2,746 MiB/s | 1.30 |
| mux | 1 | 1,532 MiB/s | 0.71 |
| curl 8.22 | 1 | 2,301 MiB/s | 0.39 |
| aria2c 1.37 | 4 | 1,499 MiB/s | 0.59 |
| aria2c 1.37 | 1 | 1,134 MiB/s | 0.82 |

How to read them:

- This is loopback, so the figures show CPU cost per byte. On a real
  network the network is the limit: 2,746 MiB/s is 23 Gbit/s.
- mux hashes every byte as it stores it and notes the digest, so that the
  copy can be carried on after an interruption and seeded when it is whole.
  `curl` and `aria2c` were run as above and check nothing.
- Over one stream mux is slower than `curl`. A chunk is hashed and written
  before the next one is read, so the two do not overlap.
- Four streams cost more CPU for each byte than one, 1.30 against 0.71, and
  most of the difference is system time (0.82 against 0.37). Where it goes
  is not known: it needs a profiler that can see into the kernel, which
  this machine does not have.

One change was measured, before a copy was made to start at the first chunk
of a file, which moved neither figure:

| Change | Result |
| --- | --- |
| What arrives is appended to a buffer, and a chunk is cut from its front | First version. 2,535 MiB/s and 1.35 CPU s/GiB over four streams, 1,392 MiB/s and 0.75 over one. |
| Each byte is copied once, from where it arrived into a buffer of the chunk's size | Kept. 2,758 MiB/s and 1.28 over four streams, 1,495 MiB/s and 0.72 over one. |

### Checking against each kind of digest

2026-12-23, an Apple M4, macOS 26.7. One file of 1 GiB from `mux serve` on the
same machine to its disk, without `--hash` and with each kind of digest. A
file is read back once it is whole, and then worked out on one thread. The
disk slows down after some gigabytes and made single runs up to seven times as
long, so this is the quickest of eight, each kind in turn:

| Digest | Whole copy | More than without |
| --- | --- | --- |
| none | 0.76 s | |
| `quickxor:` | 0.83 s | 0.07 s |
| `dropbox:` | 1.02 s | 0.26 s |
| `sha256:` | 1.07 s | 0.31 s |
| `blake3:` | 1.22 s | 0.46 s |
| `md5:` | 1.96 s | 1.20 s |

A copy from OneDrive or Dropbox is now checked, and that costs less than what
Google Drive's SHA-256 always did. MD5 cannot be split over threads. At
10 Gbit/s it would make a copy from a bucket take more than twice as long, so
the MD5 a bucket gives is used to compare files and not to check copies.
Comparing 1 GiB with a bucket takes 1.3 s of MD5 here, and used to take a
download.

### Digests over SSH

2026-12-23, the small Linux machine of [a mounted place](#a-mounted-place). A
machine reached by SSH is stood for by OpenSSH's `sftp-server` and by a shell,
each behind `netem`, and by a fifth of a second for the second `ssh`. Before,
all of a file came over the connection. Now the other machine is asked for its
digest. Twice each, the mean:

| | 20 ms, 1 Gbit/s | | 40 ms, 200 Mbit/s | |
| --- | --- | --- | --- | --- |
| | read | asked for | read | asked for |
| `mux hash` of 256 MiB | 13.2 s | 1.3 s | 30.9 s | 1.5 s |
| `mux cp --checksum` of 256 MiB that are there | 27.2 s | 1.4 s | 56 s | 1.6 s |
| `mux check` of 100 small files | 15.2 s | 6.6 s | 24.2 s | 12.4 s |

Small files were still compared one after another, and most of that time was
waiting. [That is over](#many-files-compared).

| Change | Result |
| --- | --- |
| The answer is written in three pieces: the listing, the digest and the end | First version. 0.12 s for each small file at 20 ms: every piece waits until the one before has arrived. |
| It is written all at once | Kept. 0.07 s. |

### Many files compared

2026-12-23, the same machine. `mux hash`, `mux check`, `--checksum`, a sync
and a two-way sync worked on one file after another. Now they work on 16 at a
time, a machine reached by SSH is asked for the next digest before the last
one is there, and a bucket is asked for 32 objects at a time. A file is read
on while what came of it is hashed on another thread.

20 ms away with 1 Gbit/s, twice each, the mean. The bucket is
`rclone serve s3`, and `rclone` is 1.76.1:

| | one after another | 16 at a time | rclone |
| --- | --- | --- | --- |
| `mux check` of 300 small files over SSH | 15.8 s | 2.4 s | |
| the same where only SFTP is allowed | 44.3 s | 4.7 s | |
| `mux hash` of 128 MiB where only SFTP is allowed | 7.0 s | 3.8 s | |
| `mux hash` of 300 small objects of a bucket | 8.3 s | 0.67 s | |
| `mux sync --dry-run` of 300 files that are in a bucket | 8.3 s | 0.41 s | |
| `mux check` of 300 files in a bucket, by their MD5 | 0.15 s | 0.13 s | 0.20 s |
| `mux cp` of 128 MiB over SSH | 4.1 s | 3.9 s | |
| `mux cp` of 300 small files over SSH | 2.4 s | 2.4 s | |

The last two are there to see that a copy has not become slower. On the machine
itself, three times each, the middle value:

| | one after another | 16 at a time | rclone |
| --- | --- | --- | --- |
| `mux check` of 4 files of 200 MiB | 0.96 s | 0.52 s | 1.43 s |
| `mux check` of 5,000 small files | 0.79 s | 0.10 s | 0.54 s |
| `mux hash` of one file of 200 MiB | 0.21 s | 0.14 s | |
| `mux hash` of 5,000 small files | 0.46 s | 0.06 s | |

Reading 16 files at a time takes memory: `mux check` of 16 files of 48 MiB
against a bucket held 41 MiB at most, where it held 11.

### Large objects compared

2026-12-23, an Apple M4. The tag of an object that was sent in parts is made of
the MD5s of the parts, and it was not used: the object was fetched. Now the
same is worked out from the file that is here. 1 GiB that was sent in parts of
8 MiB, three times each, the middle value. The bucket is a stand-in that
answers after 20 ms and sends 80 MB a second, and `rclone` is 1.76.1:

| | time | bytes fetched |
| --- | --- | --- |
| `mux check`, the object is fetched | 13.5 s | 1 GiB |
| `mux check`, by its tag | 1.3 s | none |
| `rclone check`, which says that the hash "could not be checked" | 0.4 s | none |
| `rclone check --download` | 13.6 s | 1 GiB |

### Files that were moved

2026-12-23, the same machine. A folder with one file of 256 MiB and 300 small
ones was renamed and synced again with `--delete`. That sent all of it and
removed what was there. Now the files are compared where they are, and moved.
20 ms away with 1 Gbit/s, two or three times each, the mean; the bucket is
`rclone serve s3`, and `rclone` is 1.76.1 with `--track-renames`:

| Destination | sent again | moved | rclone |
| --- | --- | --- | --- |
| a machine over SSH | 127 s | 3.4 s | |
| a bucket | 46.8 s | 3.2 s | 5.1 s |
| a folder in memory, no delay | 126 ms | 199 ms | 691 ms |

Moving a file over SSH first took four round trips, one after another: is the
file still as it was, is nothing at the new path, both once more in the function
that renames, and the renaming. It takes two now, as both paths are looked at
together. That took the whole from 9.2 s to 6.0 s with `sftp-server` behind a TCP
connection. With OpenSSH itself, as in the table, it was 4.2 s, and 3.4 s once 64
files were moved at a time instead of 16.

What did not get faster is the folder in memory: two files are read where one was
read and written. On a disk it is the other way round, as what was written is read
again to check it. One renamed file of 2 GiB on an Apple M4 with APFS, three
times each, the middle value: 3.6 s sent again, 2.5 s moved.

### Many files saved and removed

2026-12-23, the same machine. What a sync replaces or removes was saved in the
trash and removed one file after another, with every folder on the way there
looked at for each of them. `mux rm -r` and `mux mv` in a bucket went on in the
same way. Now the folders are made first, and then 64 files are asked for at a
time over SSH, 32 in a bucket and 16 in a drive. 300 small files in four folders,
20 ms away with 1 Gbit/s, twice each, the mean. The other machine is reached
by OpenSSH 10.6, the bucket is `rclone serve s3`, and `rclone` is 1.76.1:

| | one after another | many at a time | rclone |
| --- | --- | --- | --- |
| `mux sync --delete` that takes them away, over SSH | 93.6 s | 1.7 s | |
| `mux rm -r` over SSH | 17.3 s | 1.3 s | |
| `mux sync --delete` that takes them away, in a bucket | 40.8 s | 1.9 s | 5.0 s, `--backup-dir` |
| `mux rm -r` in a bucket | 16.5 s | 0.94 s | 1.1 s, `purge` |
| `mux mv` of their folder in a bucket | 24.0 s | 0.91 s | 8.0 s, `moveto` |

How many at a time, for the sync that takes them away:

| At a time | over SSH | in a bucket |
| --- | --- | --- |
| 16 | 3.2 s | 3.1 s |
| 32 | 2.2 s | 1.9 s |
| 64 | 1.7 s | 1.2 s |
| 128 | 1.5 s | 0.9 s |

`sftp` of OpenSSH has 64 requests on their way, too. A bucket takes a connection
for each, so it stays at the 32 that mux has elsewhere.

What did not help: writing the requests that wait to `ssh` in one piece. It is 8%
faster if they go straight to a TCP connection, and makes no difference with
`ssh`, which puts them together itself.

## Serving a folder

2026-12-23, an Apple M4, macOS 26.7, everything on loopback and in the page
cache. `mux serve` next to Apache 2.4.67 as macOS ships it, with `sendfile` and
the event module, and Python 3.13's `http.server`. One file
of 1 GiB with `curl`, five times each in turn; one file of 1 KiB with
`ab -k -c 32`, 30,000 requests (3,000 for Python), three times each in turn.
The middle value:

| Server | 1 GiB | 1 KiB | slowest 1% of the small ones |
| --- | --- | --- | --- |
| `mux serve` | 15.7 GB/s | 63,900 requests/s | 1 ms |
| Apache | 14.7 GB/s | 60,500 requests/s | 5 ms |
| Python | 7.7 GB/s | 7,300 requests/s | 32 ms |

Mux copies the bytes through its own memory, in pieces of up to 1 MiB with two
read ahead, and is no slower for it than a server that does not. It held 22 MiB
of memory after all of this. The server adds 0.23 MB to the binary: its HTTP
library was there already, for the client.

### Writing through it

2026-12-23, the same machine. `mux serve --write` next to `rclone serve webdav`
1.76.1, each over an empty folder on the disk, with `curl` as the client: one
file of 1 GiB, and 2,000 files of 4 KiB over 16 connections. Five times each
in turn, the middle value:

| Server | 1 GiB | 2,000 small files |
| --- | --- | --- |
| `mux serve --write` | 1.18 s | 0.20 s |
| `rclone serve webdav` | 3.36 s | 0.16 s |

Listing the 2,000 files, moving 100 of them in their folder and removing them
takes both about as long. The small files are 20 µs slower each, most of it
for giving a file its name only once it is whole.

A server knows what is in its place without listing it for every request, so
each change is noted there too. That must not cost more in a large place. The
same 2,000 small files into a place that holds 100,000:

| Change | Result |
| --- | --- |
| The listing is copied if another request reads it, and changed | First version. 0.57 to 1.21 s. In a profile the copying was the most work after that of the disk. |
| It lies in blocks of 256 that copies share, and one block is copied | Kept. 0.20 s, as in an empty place. |

## A mounted place

2026-12-23, Linux 7.3 in a virtual machine with four cores of an Apple M4,
all files in memory and nothing cached by the system before each step. `mux
mount` as it was before it could write, `mux mount --write`, and `rclone
mount --vfs-cache-mode full` 1.76.1, over a folder. Five times each in turn,
the middle value:

| | before | `mux mount --write` | `rclone mount` |
| --- | --- | --- | --- |
| Read 512 MiB | 0.56 s | 0.45 s | 1.06 s |
| Read 1,000 small files | 0.20 s | 0.23 s | 0.51 s |
| Write 512 MiB | | 0.43 s | 1.10 s |
| Write 1,000 small files | | 0.42 s | 0.59 s |
| Remove them | | 0.23 s | 0.32 s |

And over a bucket with a round trip of 20 ms, `rclone serve s3` behind
`netem`, three times each:

| | before | `mux mount --write` | `rclone mount` |
| --- | --- | --- | --- |
| Read 64 MiB | 13.7 s | 6.9 s | 0.70 s |
| 16 programs read 160 small files | 4.39 s | 0.31 s | 4.76 s |
| Write 64 MiB | | 2.6 s | not compared |
| Write 10 small files | | 0.57 s | not compared |

rclone says that a file is written before it sends any of it, and sends it
five seconds later. With mux it is in the bucket by then. The 6.9 seconds were
those of a mount that asks for what the system asks for, 128 KiB at a time.
See below for what became of them.

What was tried for the 1,000 small files, where one at a time counts:

| Change | Result |
| --- | --- |
| Every request is handed to another thread, so that none waits for one before it | First version. 0.35 s. |
| Each is begun where it arrives, and handed over only if it has to wait | Kept. 0.28 s. |
| Nothing is asked when a file is closed that was only read | Kept. 0.23 s. It also keeps a file that somebody else still writes to from being saved half done. |

### Reading ahead

2026-12-23, the same machine. One file of 256 MiB is read in order from a
bucket behind `netem`, three times each, the middle value. A connection
carries about 35 MB/s here at 100 ms, because the server's system holds no
more than 4 MiB for it:

| Round trip | asked for as the system does | read ahead | `rclone mount` | `mux cp` |
| --- | --- | --- | --- | --- |
| 20 ms | 27.2 s | 1.09 s | 2.25 s | 0.86 s |
| 100 ms | | 4.7 s | 8.8 s | 3.0 s |

64 MiB from a machine reached by SSH, 20 ms away: 22.5 s before, 1.6 s now. A
local file of 512 MiB: 0.45 s before, 0.18 s now, because it is there when the
system asks for it. The mount held 60 MB of memory in the end, and 30 MB
before.

What was tried, with 256 MiB at 100 ms unless it says something else:

| Change | Result |
| --- | --- |
| As much ahead as was read before, up to 16 MiB, asked for again when half is used up | First version. 7.5 s. |
| Up to 4 MiB, up to 64 MiB | 8.4 s and 6.1 s. |
| Requests of 4 MiB at the most, so that there are more | No faster. The same bytes are asked for at the same time. |
| Up to 32 MiB, asked for again when an eighth is used up | Kept. 4.7 s: more connections are busy all the time. |
| Two or four times as much ahead as was read before | 3 to 10% faster for files of 2 to 128 MiB. Not kept: a program that reads only the beginning of a file would have three or five times as much fetched. |

### Folder by folder

2026-12-23, the same machine. A place with 5,000 files in 1,110 folders,
three deep, on a server 20 ms away that is `rclone serve` behind `netem`.
Before, a mount listed all of the place first. Now it looks into a folder when
somebody does. Two or more times each, the middle or the mean value. What the
system itself has kept for a second is included, as it is for whoever uses a
mount:

| WebDAV | listed first | folder by folder | `rclone mount` |
| --- | --- | --- | --- |
| Mount it and list the top | 1.56 s | 0.06 s | 0.09 s |
| Read one file three folders down | 0.02 s | 0.13 s | 0.10 s |
| `find` | 0.36 s | 0.84 s | 31 s |
| `find` once more | 0.13 s | 0.18 s | 0.96 s |
| `find` two seconds later | 0.35 s | 0.62 s | 0.99 s |
| Memory in the end | 37 MB | 45 MB | 62 MB |

| SSH | listed first | folder by folder | `rclone mount` |
| --- | --- | --- | --- |
| Mount it and list the top | 4.7 s | 0.39 s | 0.37 s |
| Read one file three folders down | 0.07 s | 0.32 s | 0.59 s |
| `find` | 0.35 s | 2.6 s | 122 s |
| `find` once more | 0.13 s | 0.51 s | 1.0 s |
| `find` two seconds later | 0.33 s | 0.47 s | 1.0 s |

With the time it takes to mount, the first `find` ends sooner than before. A
folder on this machine is as fast as it was: `ls -lR` of 1,000 files takes
46 ms, and 1,000 small files are read in 0.23 s.

What was tried, with the place on the WebDAV server:

| Change | Result |
| --- | --- |
| Whoever goes through the place is looked ahead of, by 64 folders | First version. `find` takes 1.75 s. |
| What was listed more than a second ago is listed again before it is shown, if that took less than a quarter of a second | First version. `find` once more takes 1.8 s: it waits for every folder again. |
| It is waited for only if it took a thousandth of its age, and else shown as it is and listed again meanwhile, 16 at a time | Kept. 0.18 s. |
| A folder is listed without asking first whether it is one | Kept. It is one question instead of two, and the first `find` takes 0.84 s. |
| 16, 32 or 128 folders ahead | 3.3 s, 1.6 s and 0.51 s. 128 is not kept: a drive that is asked for more than some hundred things a second refuses. |
| 8 or 64 at a time listed again meanwhile | No faster. |

## Links like real ones

Loopback has no distance, no limit of speed and no loss. A real link has
all three, and some faults show only with them. So transfers are also timed
over a link made to behave like a real one.

One Linux machine holds two networks of its own, joined by a virtual cable.
They are made with `unshare`, which needs no root, and are gone when the
command ends. Each end of the cable is held to a rate by `tbf`, which also
cuts the bundles of packets the kernel hands over into single packets, and
is given a delay, a loss and a queue of a tenth of a second by `netem`. The
seeder or the web server is in one network and the downloader in the
other. The MTU is 1500.

`just far` is a shorter form of this, for the first look: the timed
transfer as it is, over the loopback of one such network. Both directions
then share a queue.

### A fixed number of requests

Until [#80](https://github.com/yuvichh/mux/issues/80) a machine was asked
for four chunks at a time. A request takes a round trip before its first
byte comes back, so a fast link to a far machine carried nothing for most
of each round trip. On a slow link the four shared it, none finished
within the time a transfer waits for a chunk, and the transfer gave up.

Now the number follows how long a chunk takes to come: see
`crates/model/src/pace.rs`.

MiB/s for the whole command, one run each, on an Intel Core i5-10200H with
the files on tmpfs, 18 November 2026. curl and aria2c fetch from nginx, and
so does `mux cp`. `mux get` fetches from `mux seed`.

| Link, round trip | File | curl | aria2c, 4 connections | `mux cp` from the web | `mux get` before | `mux get` after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 Gbit/s, 100 ms | 1 GiB | 26.5 | 95.7 | 80.1 | 33.8 | **91.3** |
| 1 Gbit/s, 20 ms | 1 GiB | 111.1 | 106.1 | 97.2 | 108.3 | 107.1 |
| 100 Mbit/s, 50 ms | 128 MiB | 11.0 | 10.5 | 9.5 | 10.7 | 10.7 |
| 100 Mbit/s, 200 ms | 128 MiB | 9.3 | 9.2 | 5.7 | 8.7 | 8.8 |
| 100 Mbit/s, 600 ms | 128 MiB | 5.2 | 3.4 | 3.6 | 3.8 | **5.5** |
| 0.5 Mbit/s, 50 ms | 4 MiB | 0.060 | | 0.034 | gives up after 60 s | **0.056** |
| 100 Mbit/s, 50 ms, 1% loss | 64 MiB | 0.48 | 2.17 | 1.86 | 0.84 | 1.03 |

1 Gbit/s is 119 MiB/s, 100 Mbit/s is 11.9 and 0.5 Mbit/s is 0.060.

- **Far and fast:** 2.7 times the rate. Four chunks of 1 MiB in a round
  trip of 100 ms can be 40 MiB/s at the very most.
- **Slow:** it works where it could not. One chunk is asked for at a time,
  and it is there in 17 seconds.
- **Near, or not fast:** no change, as there should be none.
- **Loopback**, where the CPU is the limit: 6.75 CPU seconds per GiB
  before and 5.55 after, with the builds taken in turn three times. The
  rate is the same within what that benchmark can tell apart: 423 to
  443 MiB/s before, 407 to 468 after.

The CPU is saved by the order in which a seeder sends. With every chunk
that was asked for sharing the connection a slice at a time, as a QUIC
connection does unless told otherwise, 64 requests in flight cost 8.3 CPU
seconds per GiB: each packet woke another reader. A seeder now sends the
chunks one after another, in the order they were asked for, by giving each
a lower priority than the one before.

### What these runs show and this did not change

- **Loss.** With 1% of packets lost, one connection is held back by its
  congestion control, which halves its rate at each loss. `mux get` is one
  QUIC connection and does twice as well as one TCP connection, but tools
  that open four connections get four times one. A congestion control that
  does not take every loss for congestion (BBR) was measured next: see
  "Packets lost for other reasons" below
  ([#82](https://github.com/yuvichh/mux/issues/82)).
- **`mux cp` from the web, far away.** At 200 ms it reached 62% of curl.
  It is faster than curl there now: see "A reader left open" and
  "Requests that end where the reading does" below
  ([#84](https://github.com/yuvichh/mux/issues/84)).
- **curl at 1 Gbit/s and 100 ms** is held to 26.5 MiB/s by the size of the
  receive window that Linux gives one TCP connection. It is the figure for
  one connection with nothing tuned, not a limit of TCP.
- **600 ms.** Every tool spends most of a 128 MiB file getting up to speed.
- A transfer counted progress in whole chunks. With no chunk stored for the
  stall timeout it was taken for stalled, even while bytes arrived. `mux cp`
  from the web over 0.5 Mbit/s gave up on an 8 MiB file after 100 seconds
  for that reason. Progress is now counted in bytes
  ([#83](https://github.com/yuvichh/mux/issues/83)): the same copy takes
  145 seconds, and `mux get` of the same file 142, at 93% of what the link
  carries. Loopback costs the same CPU as before within a hundredth (5.59
  CPU seconds per GiB against 5.55), and the first row of the table reads
  91.5 MiB/s.

### A reader left open

A request to a web server is for the rest of the file from where it
starts. A stream that comes to a part another stream has fetched starts a
request elsewhere. The reader it left was kept open, in case somebody read
on from it. Nobody did, and the server went on sending into it until the
connection's window was full, over the same link the other streams were
using.

nginx was made to log each request and the bytes it sent. A 128 MiB file
over 100 Mbit/s at 200 ms:

| | Requests | Bytes the server sent | Time |
| --- | ---: | ---: | ---: |
| curl | 1 | 128.0 MiB | 13.2 s |
| `mux cp --streams 1` | 2 | 128.0 MiB | 13.6 s |
| `mux cp`, four streams, before | 13 | 201.0 MiB | 18.1 s |
| `mux cp`, four streams, after | 13 | 154.7 MiB | 17.5 s |

A reader is now closed as soon as the stream that was reading from it goes
elsewhere. `mux cp` with four streams, MiB/s, the median of three runs
with the builds taken in turn, and the range:

| Link, round trip | File | Before | After | curl |
| --- | ---: | ---: | ---: | ---: |
| 1 Gbit/s, 20 ms | 1 GiB | 98.8 (95.4 to 102.7) | 107.1 (107.0 to 108.0) | 111.1 |
| 1 Gbit/s, 100 ms | 1 GiB | 69.6 (66.5 to 79.4) | 83.4 (78.7 to 83.5) | 26.5 |
| 100 Mbit/s, 50 ms | 128 MiB | 9.2 (9.2 to 9.4) | 9.9 (9.8 to 9.9) | 11.0 |
| 100 Mbit/s, 200 ms | 128 MiB | 6.6 (6.3 to 6.7) | 7.6 (7.5 to 7.8) | 9.3 |
| 100 Mbit/s, 50 ms, 1% loss | 64 MiB | 1.91 | 1.91 | 0.48 |

What was left was the number of requests. Near the end of a copy a stream
that had finished its part took half of what another had left, again and
again, and each time that was a new connection that started slowly. One
stream was as fast as curl on these links, and four were still slower
where one connection can fill the link by itself.

### Requests that end where the reading does

Both faults had one root: a request never ended by itself, so a stream
that ran into what another had fetched had to cut its answer off. That
threw the connection away and wasted what was on its way.

A stream now reserves a run of chunks and asks for those and no more. The
answer ends by itself and the connection carries the next request. See
`crates/model/src/run.rs` for how long a run is.

**The design was timed before it was built.** curl can fetch parts of a
file over connections it uses again (`curl -Z --parallel-max 4` with a
list of ranges), so it can act the design out. 128 MiB over 100 Mbit/s at
200 ms:

| | Seconds |
| --- | ---: |
| curl, one request | 13.4 |
| 4 parts over 4 connections | 13.2 to 13.4 |
| 8 parts over 4 connections | 12.6 |
| 16 parts over 4 connections | 12.9 |
| 32 parts over 4 connections | 14.0 |

Too few parts, and the connections do not end together. Too many, and
each start of a part costs a round trip.

**The result.** `mux cp` from nginx with four streams against curl, MiB/s,
the median of three runs with the tools taken in turn, and the range
(four runs of each mux for the lossy row, and one of curl). 18 November
2026, the machine and method of the tables above:

| Link, round trip | File | curl | `mux cp` before | `mux cp` after |
| --- | ---: | ---: | ---: | ---: |
| 100 Mbit/s, 50 ms | 128 MiB | 11.05 (11.02 to 11.06) | 9.89 (9.89 to 10.16) | 11.09 (11.04 to 11.09) |
| 100 Mbit/s, 200 ms | 128 MiB | 9.40 (9.27 to 9.60) | 7.93 (7.59 to 8.18) | **9.78** (9.78 to 9.80) |
| 100 Mbit/s, 600 ms | 128 MiB | 5.05 (4.93 to 5.21) | 3.93 (3.87 to 4.08) | **5.49** (5.34 to 5.54) |
| 1 Gbit/s, 20 ms | 1 GiB | 111.3 (111.0 to 111.7) | 107.6 (105.5 to 107.6) | 111.0 (110.9 to 111.1) |
| 1 Gbit/s, 100 ms | 1 GiB | 26.6 (26.5 to 26.6) | 86.7 (85.4 to 95.6) | **91.1** (90.1 to 92.1) |
| 100 Mbit/s, 50 ms, 1% loss | 64 MiB | 0.47 | 1.90 (1.85 to 1.93) | **1.91** (1.89 to 1.92) |
| 0.5 Mbit/s, 50 ms | 4 MiB | 0.0569 | 0.0566 | 0.0569 |

- Where one connection fills the link (the first, fourth and last rows)
  `mux cp` is now as fast as curl, to within half of one per cent. No
  tool can be faster there: the link is the limit.
- Far from the server it is faster than curl, by 4% at 200 ms and 9% at
  600 ms. Four connections get up to speed sooner than one.
- Where one connection is held back by itself, it stays three to four
  times as fast as curl: by the receive window at 1 Gbit/s and 100 ms, and
  by loss in the row below it. "How many streams" below goes further
  there.

What the server counted, for the same runs:

| Link, round trip | | Requests | Connections | Sent for the file |
| --- | --- | ---: | ---: | ---: |
| 100 Mbit/s, 200 ms, 128 MiB | before | 12 to 15 | 11 to 13 | 155 to 161 MiB |
| | after | 7 to 9 | 4 | 130 to 131 MiB |
| 1 Gbit/s, 100 ms, 1 GiB | before | 6 to 11 | 4 to 9 | 1,038 to 1,057 MiB |
| | after | 9 to 11 | 4 | 1,024 MiB |

**What went wrong on the way**, because the first two versions of the
rule looked right and were not:

- A stream's speed was first taken from its last chunk. A link gives its
  bytes in bursts, and the stream that finishes first is more often than
  not one that just had a quick chunk. It looked faster than it was and
  took too much. Speed is now taken over the whole run.
- A stream with nothing to do first took over half of whatever another
  had left, if that was more than two seconds of work. At 600 ms one
  connection gets ahead and carries most of the link, and the others
  crawl. They finished early and cut the fast one's answer off. Its next
  request began on a new connection, which at 600 ms needed eight seconds
  for 2 MiB, and the whole copy waited for it: times went from 21.7 to
  28.4 seconds from run to run. The rule now compares speeds. A stream
  takes what it could fetch by the time the other would get there, so a
  slow one takes next to nothing from a fast one. Five runs then fell
  between 23.4 and 24.2 seconds.

### How many streams

Each stream is a connection, with its own congestion control and its own
window. Where one connection is held back by itself, more of them carry
more ([#88](https://github.com/yuvichh/mux/issues/88)). `mux cp` with
four, eight and sixteen, MiB/s, two runs each:

| Link, round trip | File | 4 | 8 | 16 |
| --- | ---: | ---: | ---: | ---: |
| 100 Mbit/s, 50 ms, 1% loss | 64 MiB | 1.85 and 1.89 | 3.76 and 4.40 | 6.23 and 7.13 |
| 1 Gbit/s, 100 ms | 1 GiB | 85.7 and 88.9 | 98.7 and 98.9 | 96.8 and 97.6 |
| 100 Mbit/s, 200 ms | 128 MiB | 9.62 and 9.80 | 9.75 and 9.88 | 9.38 and 9.50 |
| 1 Gbit/s, 20 ms | 1 GiB | 110.8 and 111.0 | 111.1 and 111.3 | 111.5 and 112.1 |

Eight cost nothing where four were enough, and gave twice as much with
loss. Sixteen gave more again with loss, and began to cost far from the
server. So the default is eight, where it was four. It could not have
been before requests ended where the reading does: a stream that was not
needed then cost a connection each time it moved.

With eight, against curl, the median of three runs taken in turn and the
range (four runs for the lossy row, and one of curl):

| Link, round trip | File | curl | `mux cp` |
| --- | ---: | ---: | ---: |
| 100 Mbit/s, 50 ms | 128 MiB | 11.03 (11.01 to 11.05) | 11.05 (10.98 to 11.09) |
| 100 Mbit/s, 200 ms | 128 MiB | 9.60 (9.46 to 9.61) | **9.98** (9.94 to 10.01) |
| 100 Mbit/s, 600 ms | 128 MiB | 4.97 (4.86 to 5.13) | **5.27** (4.83 to 5.28) |
| 1 Gbit/s, 20 ms | 1 GiB | 111.5 (111.1 to 111.6) | 111.7 (110.5 to 111.7) |
| 1 Gbit/s, 100 ms | 1 GiB | 26.6 (26.4 to 26.6) | **98.4** (98.4 to 99.7) |
| 100 Mbit/s, 50 ms, 1% loss | 64 MiB | 0.41 | **3.66** (3.25 to 3.83) |
| 0.5 Mbit/s, 50 ms | 4 MiB | 0.0569 | 0.0569 |

**A server that will not take eight.** Servers limit the connections they
take from one address. A source was made to take two readers at a time
and refuse a third. The copy stalled for ninety seconds and failed: one
refused request counted as the whole server failing, every stream was
stopped, and the retry made the same requests again. That fault was
there with four streams too, against a server that takes fewer.

A request that is refused, or starved, now steps aside if the server's
other requests carry on, and the server is used with those it takes. The
same copy then finishes with two streams and no waiting.

The number does not yet follow the link, which is the rest of #88.

**Over HTTPS.** A server that offers HTTP/2 could have had all four
streams on one connection, which would lose what four connections are
for ([#89](https://github.com/yuvichh/mux/issues/89)). It did not: the
server's log shows HTTP/1.1 and four connections. `mux` sets up TLS
itself and never offered HTTP/2, so the HTTP/2 code in the binary was
never used. It has been taken out, which makes the binary 0.65 MiB
smaller (6.82 to 6.18 MiB on Linux) and leaves seven crates fewer in it.

nginx with a certificate and HTTP/2 on, MiB/s, two runs each:

| Link, round trip | File | curl (HTTP/2) | curl `--http1.1` | `mux cp` |
| --- | ---: | ---: | ---: | ---: |
| 100 Mbit/s, 200 ms | 128 MiB | 9.18 and 9.43 | 9.58 and 9.58 | 9.41 and 9.49 |
| 1 Gbit/s, 100 ms | 1 GiB | 26.6 and 26.7 | 27.0 and 27.0 | 80.8 and 84.9 |
| 100 Mbit/s, 50 ms, 1% loss | 64 MiB | 0.41 | 0.45 | 1.71 and 1.92 |

Over HTTPS each new connection costs a round trip more to set up than
over HTTP, which is why `mux cp` is level with curl at 200 ms here and
not ahead of it.

### Packets lost for other reasons

A connection has to decide how fast it may send. The usual way (CUBIC)
takes every lost packet for a sign of a full link and halves its rate. On
a link that loses packets for other reasons, such as Wi-Fi, a mobile
network or a long route, it stays far below what the link carries. BBR
measures what the link carries and holds that rate, whatever is lost.

`--congestion bbr` chooses it. It is the sender's choice, so it is given
to the machine that holds the data. CUBIC is still what is used unless it
is asked for ([#82](https://github.com/yuvichh/mux/issues/82)).

`mux get` from `mux seed` with each, MiB/s, the median of three runs
taken in turn (one of CUBIC and of curl where there is loss), 18 November
2026, the machine and method of the tables above. BBR here is its third
version, as iroh's QUIC has it:

| Link, round trip | File | CUBIC | BBR | curl |
| --- | ---: | ---: | ---: | ---: |
| 100 Mbit/s, 50 ms, 1% loss | 64 MiB | 0.71 | **8.36** | 0.43 |
| 100 Mbit/s, 200 ms, 2% loss | 64 MiB | 0.06 | **6.97** | 0.08 |
| 1 Gbit/s, 20 ms | 1 GiB | 108.1 | 105.8 | |
| 1 Gbit/s, 100 ms | 1 GiB | 91.1 | 85.7 | |
| 100 Mbit/s, 200 ms | 128 MiB | 8.78 | 8.82 | |
| 100 Mbit/s, 600 ms | 128 MiB | 5.44 | 5.08 | |

- With loss it is twelve times as fast at 50 ms, and over a hundred times
  at 200 ms with 2% lost: nine seconds where CUBIC took eighteen minutes.
  The curl run on that link was stopped after five minutes, at the rate
  shown.
- Without loss it is level at 100 Mbit/s and 200 ms, and 2 to 7% slower
  on the other three links.
- It does not send more to do so. The bytes that crossed the link for each
  byte of the file were 1.053 to 1.054 with either.

**What it does to others.** A `mux get` and a `curl` download of the same
128 MiB file were started together over 100 Mbit/s at 50 ms, three times
each. The link carries both in about 22 seconds. With fair shares both
end then. One that ends well before has taken more than half while it
ran. Seconds until each was done:

| The queue at the slow point | `mux get` with | `mux get` done | curl done |
| --- | --- | ---: | ---: |
| deep (100 ms) | (two curls, for comparison) | 22.3, 22.8, 22.3 | 22.8, 16.7, 22.7 |
| | CUBIC | 13.4, 13.7, 13.4 | 23.0, 22.9, 23.0 |
| | BBR | 25.7, 36.6, 25.0 | 13.8, 13.7, 14.2 |
| shallow (10 ms) | (two curls, for comparison) | 23.4, 22.8, 21.6 | 21.1, 21.4, 23.2 |
| | CUBIC | 13.2, 13.3, 13.6 | 28.0, 23.1, 26.2 |
| | BBR | 25.2, 24.0, 25.2 | 19.7, 21.4, 19.7 |

- With CUBIC, a `mux get` has about four fifths of the link while the
  curl download runs, with either queue. It is this QUIC library's CUBIC
  against Linux's, and it is what happens today by default.
- With BBR and a shallow queue the two share about evenly, the curl
  download a little ahead.
- With BBR and a deep queue it is the other way round from CUBIC: the curl
  download has about four fifths, and the transfer waits for it.

So of the two, BBR is the one that is kinder to what else is on the link,
and by far the faster where packets are lost. What it costs is a few
percent on a clean fast link, and its turn on a link with a deep queue
that a TCP download is filling.

The library used before iroh had the first version of BBR. That one gave
9.99 MiB/s on the first row, was level or ahead on clean links, and with a
shallow queue left a curl download a twentieth of the link. Its figures
are in the history of this page.

## From a bucket

Cloud storage is read through Apache OpenDAL
([#155](https://github.com/yuvichh/mux/issues/155)). What was measured is
what it costs to have it, and one real bucket next to `curl`.

**The binary.** 10.71 MiB without the `cloud` feature and 15.68 MiB with
it, on macOS and Apple silicon. The 5 MiB are the four stores and what
signs a request to each. The budget went from 12 MiB to 18.

**Adding WebDAV.** On macOS Apple silicon, `just size` with WebDAV and
thin LTO reported 19,134,624 bytes, over the 18,874,368-byte budget.
Setting `opt-level = "s"` for `cloud` alone made it larger (19,254,064
bytes), so that change was dropped. Switching the release profile from
thin to fat LTO instead gave 16,050,432 bytes. Benchmarks keep thin LTO
so the instruction counts stay comparable.

**One object from Amazon S3.** `s3://noaa-ghcn-pds/ghcnd-inventory.txt`,
34.73 MiB in `us-east-1`, read with no key from a home link on another
continent, 7 December 2026. `curl` fetched the same object from its web
address. The three were run one after another, five times over:

| | Runs, in seconds | Median |
| --- | --- | --- |
| `mux cp s3://…`, 8 streams | 15.69, 12.22, 15.03, 13.02, 13.03 | 13.03 s |
| `mux cp s3://… --streams 1` | 12.54, 14.67, 13.40, 14.94, 12.63 | 13.40 s |
| `curl` | 12.59, 12.77, 17.74, 11.34, 12.43 | 12.59 s |

- The three are level: this link carries 2.7 MiB/s, and one stream fills
  it. Eight streams add nothing where nothing is lost.
- Earlier the same evening the link was worse, and three runs of each gave mux
  15.9, 21.8 and 15.3 s and `curl` 112.4, 35.2 and 29.2 s. Several streams
  are what help when one of them stalls. Six runs are not enough to put a
  number on it.
- Before the first byte mux asks two things `curl` does not: which region
  the bucket is in, and what the object is. Each is a connection of its
  own, and a TLS handshake to Amazon took 0.67 s from here. `AWS_REGION`
  saves the first.
- Every copy had the bytes `curl` had.

**A locked bucket with no key.** The refusal first took 10 s to arrive: a
key was looked for at the address a cloud answers its own machines at, and
on any other machine nothing answers there. That address is now waited for
one second, and only after a store has refused.

### Many folders

A bucket lists everything below a path at once. A drive and a WebDAV server
have to be asked for each folder by itself, and mux asked for one, waited, and
asked for the next. It now asks for 16 at a time, as it does over SSH
([#249](https://github.com/yuvichh/mux/issues/249)).

`mux ls webdav://` of 1,110 folders with 5,000 files in them, on
`rclone serve webdav`, 20 ms there and back (`tc netem`), in a virtual machine
with Linux on Apple silicon, 23 December 2026. Medians of three runs, which
differed by less than 2%, or 4% for mux as it is now:

| | |
| --- | --- |
| One folder at a time | 31.30 s |
| 16 at a time | 2.05 s |
| rclone 1.76.1, `lsf -R` with its 8 at a time | 13.46 s |

- Not measured: a real drive. What each allows in a minute is not said by all
  of them, and one that asks to be left alone is waited for.

### Only the top

`mux ls` and `mux tree` with `--max-depth` listed all of a place and showed
the top of it. They now ask only for what does not lie deeper
([#251](https://github.com/yuvichh/mux/issues/251)). `s3://noaa-ghcn-pds`,
2,014,598 names in `us-east-1`, from a home link on another continent, 23
December 2026:

| | |
| --- | --- |
| The whole bucket, one run | 342.9 s |
| With `--max-depth 1`, 17 names, three runs | 2.75, 1.45, 1.41 s |

- A bucket is listed a thousand names to a request, and says below which name
  the next begin. So the requests for a whole bucket wait for each other. Its
  folders do not, and are asked for 16 at a time where the depth is limited.

### To a bucket

A bucket puts a large object together from parts, and takes them in any
order. The engine brings the chunks of a file in any order too. So a file goes
to S3 or Google Cloud Storage while it arrives, and is not made whole on this
machine first ([#236](https://github.com/yuvichh/mux/issues/236)).

The store is `rclone serve s3` on the same machine, everything is on a RAM
disk, and rclone 1.76.1 copies the same next to it. Medians, macOS and Apple
silicon, 23 December 2026. "Before" is `main` without this change.

| | Before | Now | rclone |
| --- | --- | --- | --- |
| 512 MiB from a folder, 5 runs | 1.63 s | 1.45 s | 2.83 s |
| 2,000 files of 10 KiB from a folder, 5 runs | 0.41 s | 0.20 s | 0.38 s |
| The same, CPU seconds | 1.24 | 0.35 | 0.78 |
| 128 MiB, web to store, 40 MB/s, 3 runs | 6.93 s | 3.77 s | 4.54 s |
| The same with 40 ms there and back, 3 runs | 7.22 s | 4.11 s | 4.26 s |
| 64 MiB at 9 MB/s, 40 ms there and back, 2 runs | 15.52 s | 8.88 s | 8.36 s |
| 32 MiB at 2.5 MB/s, 40 ms there and back, 1 run | 27.26 s | 21.05 s | 14.31 s |
| The most memory, 512 MiB from a folder, 2 runs | 118 MiB | 172 MiB | 72 MiB |

In the runs from the web to the store each has a link of its own, a proxy
that lets so many bytes a second through each way for all connections
together. 128 MiB take 3.36 s at 40 MB/s, so that is the least a copy can
take.

- A copy took the time of the download and then that of the upload. The two
  now go on at the same time.
- rclone is ahead on slow links. It reads the file from its start with one
  request. Mux has eight chunks of 1 MiB on their way at once and passes one
  on when it is whole, so the store waits for the first of them. That is the
  same few seconds for a file of any size, and shows for a small one.
- What is on its way is in memory and no longer on the disk: that is where
  the other 54 MiB come from.

What led there, one change at a time. 128 MiB at 40 MB/s, with no delay and
with 40 ms there and back:

| | | |
| --- | --- | --- |
| Each file is made whole here first | 6.89 s | 7.21 s |
| Parts, each sent when it is whole, 8 requests | 5.13 s | 5.32 s |
| A part leaves with its second chunk | 4.42 s | 4.62 s |
| A request ends where a part ends | 3.95 s | 4.28 s |
| A part leaves with its first chunk, if the pace is known | 3.76 s | 4.07 s |

- With 32 requests at a time, which small files need, 32 parts of a large
  file arrive side by side and the first is whole after 256 MiB. The number
  now goes by the size of the files.
- `--bwlimit` of `rclone serve s3` is no slow link. It limits how quickly the
  store writes parts to its disk, which it does in order: whoever sends the
  one that is missing waits for all that come after it. Sending a part before
  it is whole made no difference there, and takes 0.7 s off over a link.
- Not measured: a real bucket.

#### Through a folder of this machine

A drive takes a file whole and in order, and so does Azure as mux speaks to
it. The engine writes a file in any order, reads back what it wrote, and keeps
notes beside it. So a file that goes there is made whole in a folder of this
machine first, and is read again to be sent
([#159](https://github.com/yuvichh/mux/issues/159)).
`just store` measures what that costs with the network taken away: one
file is copied into a folder, and into a store that is kept in memory, turn
and turn about.

1 GiB, three runs each way, on macOS and Apple silicon with the data on
the internal SSD, 7 December 2026:

| To | Runs, MiB/s | Median | CPU seconds per GiB |
| --- | --- | --- | --- |
| A folder | 623, 802, 294 | 623 MiB/s | 0.92 |
| A store in memory | 651, 952, 255 | 651 MiB/s | 1.19 |

- The way through a folder costs 0.27 CPU seconds for each GiB, which is
  the reading back, and no time that this disk shows: a copy to a folder
  waits for its bytes to be safe on the disk, and what is on its way to a
  bucket does not have to be.
- The third run of each was three times as slow as the others, which is
  this disk and not the copy. CPU time is the figure to compare.
- A link that carries 650 MiB/s to a store is rarer than a disk that
  does. What the way through a folder asks for is room: as much as the
  largest file of the copy.

## The web and machines in one transfer

A ticket can name a web address that holds the same file
([#20](https://github.com/yuvichh/mux/issues/20)). A transfer then has
suppliers of very different speeds, and its end used to wait for the
slowest of them ([#104](https://github.com/yuvichh/mux/issues/104)).

The made-up link again, with the web server behind 8 Mbit/s and 50 ms, and
a machine that holds the file with nothing in its way. A 64 MiB file in
chunks of 1 MiB. Seconds, three runs each:

| Fetched from | Before | After |
| --- | ---: | ---: |
| The machine alone | 0.14, 0.14, 0.16 | 0.14, 0.14, 0.14 |
| The machine and the web server | 9.30, 9.49, 9.30 | 1.16, 1.16, 1.16 |
| The web server alone | 70.7 | |

Before, the server sent 9.7 to 10.1 MiB of the 64. Eight chunks were being
read from it when the machine had brought all the rest, and the transfer
waited for them: 8 MiB at under a megabyte a second. After, it sent
2.3 MiB, and none of that was waited for.

Two things changed, and each is half of it.

**What a slow supplier has still to ask for is taken over at once.** That
was already the rule, but three things held it back. A fetcher that found
nothing to take over looked again only a second later, and nothing told it
when a slow run's speed became known. A take-over had to gain two seconds
whoever took over, where one that is fifty times faster should need a
fiftieth. And a machine, which answers many requests at once, was judged
by how long one answer takes and not by how often one comes. Which
supplier stored how much, in each tenth of a second of a 2 MiB transfer
with a server paced at 640 KiB/s, is what showed the first of these:

| Tenth of a second | The two machines | The web server |
| --- | ---: | ---: |
| 1st | 1.45 MiB | 36 KiB |
| 2nd to 10th | nothing | about 64 KiB each |
| 11th | 90 KiB | 28 KiB |

The machines stood idle for nine tenths of a second and took over the
rest on the second look. With the three changes that transfer takes 0.65 s
where it took 1.5 s, and the server gives 4% of the file where it gave
45%.

**The chunk a slow supplier is reading is fetched from a quick one as
well.** Whichever copy comes first is kept. A request is looked at after a
second, and how much of its chunk has come says how long the whole will
take, so a server that needs eight seconds for a megabyte is known for it
before the megabyte is there. That one look is the second that the mixed
transfer still takes over the machine alone.

On the made-up network of the engine's tests, a supplier that needs eight
seconds for a chunk beside one that needs three thousandths of one: the
transfer ended after 8 s, after 3 s with the take-over alone, and after
1 s with the look as well.

With a server ten times as fast (80 Mbit/s) and a 256 MiB file:

| Fetched from | Before | After |
| --- | ---: | ---: |
| The machine alone | 0.52, 0.52, 0.54 | 0.51, 0.52, 0.52 |
| The machine and the web server | 3.29, 2.87, 3.10 | 1.18, 1.24, 1.21 |
| The web server alone | 28.4 | |

The server sent 31 to 35 MiB before and 14 to 16 MiB after. Here the
server's first chunks take it under a second, so the mixed transfer ends
when they come or at the look, whichever is first. It is still slower
than the machine alone by what that takes: a transfer that a machine
finishes in half a second is not helped by a server fifty times slower,
and now costs a second for it and not three or nine.

Nothing else got slower. `mux cp` from a web server alone, before and
after, seconds, three runs each taken in turn:

| Link, round trip | File | Before | After |
| --- | ---: | ---: | ---: |
| 100 Mbit/s, 50 ms | 128 MiB | 11.61, 11.66, 11.60 | 11.57, 11.57, 11.57 |
| 100 Mbit/s, 200 ms | 128 MiB | 13.23, 12.80, 12.83 | 12.81, 12.92, 12.98 |
| 100 Mbit/s, 600 ms | 128 MiB | 28.39, 26.72, 26.04 | 27.04, 23.41, 26.44 |
| 1 Gbit/s, 20 ms | 1 GiB | 9.26, 9.25, 9.21 | 9.19, 9.23, 9.21 |
| 1 Gbit/s, 100 ms | 1 GiB | 10.81, 10.47, 10.70 | 11.00, 10.72, 10.49 |
| 100 Mbit/s, 50 ms, 1% loss | 64 MiB | 17.17, 16.54, 17.93 | 13.61, 16.08, 15.99 |

The server's log shows the same numbers of requests, connections and
megabytes sent before and after, within what they vary by from run to run.
The streams to one server are one supplier: none of them fetches a chunk
another of them is reading.

The two times at 600 ms, about 23 s and about 27 s, are in both columns
and are not from this change. The slower runs have two or three
connections more than the eight streams: a stream whose answer was cut
off starts on a new connection, and at 600 ms that costs about two
seconds each time ([#88](https://github.com/yuvichh/mux/issues/88)).

## Sending only what changed

A destination that holds an older version of a file should not have to
fetch the whole of the newer one
([#74](https://github.com/yuvichh/mux/issues/74)). `just delta` compares
three ways of finding what it can keep, on three kinds of change:

- **Same place.** The new file is cut into chunks of one size, and a chunk
  is kept if the old file has the same bytes at the same place. This is
  the baseline when the digests are known.
- **Search.** The same chunks, and a chunk is kept if the old file has its
  bytes anywhere. The old file is gone through once with a hash that rolls
  from each byte to the next, as `rsync` and `zsync` do.
- **Cut by content.** Both files are cut where their bytes say, so that a
  cut falls in the same place after something is inserted before it.

What would still have to be fetched, for a file of 256 MiB in chunks of
1 MiB, on the Linux machine in the table above:

| Change | Same place | Search | Cut by content, about 1 MiB | Cut by content, about 64 KiB |
| --- | ---: | ---: | ---: | ---: |
| Grown by 1% (2.6 MiB) | 2.6 MiB | 2.6 MiB | 4.8 MiB | 2.6 MiB |
| 4 KiB changed in the middle | 1.0 MiB | 1.0 MiB | 0.7 MiB | 0.05 MiB |
| 4 KiB inserted a third of the way in | 171 MiB | 1.0 MiB | 1.6 MiB | 0.3 MiB |

For a file of 1 GiB the last row is 683 MiB, 1.0 MiB, 1.5 MiB and 0.05 MiB.

What each costs:

| | Same place | Search | Cut by content, about 1 MiB | About 64 KiB |
| --- | ---: | ---: | ---: | ---: |
| Going through the old file | nothing more | 320 MiB/s | 1,110 MiB/s | |
| What the source says of each GiB, beside the bytes | 32 KiB | 40 KiB | 36 KiB | 576 KiB |
| Chunks of one size | yes | yes | no | no |

BLAKE3 goes through the same file at 3,800 MiB/s on this machine. The
figure for the search is all of the destination's work: hashing the chunks
it looks for, rolling through the old file, and checking each chunk it
finds with BLAKE3.

**The choice is the search.**

- The way before, same place, fails on the commonest change to a large file
  that is not an append: something put in or taken out near its start.
  Everything after it has moved, and all of it is fetched.
- The search fetches one chunk and what is new, in all three cases.
- Cutting by content does about as well at the same size of chunk, and
  better at a smaller one. But it gives up chunks of one size. The layout
  that says where each chunk lies is proven for chunks of one size, and a
  source whose bytes are not known beforehand, such as a web server, can
  only be asked for chunks of one size. Small chunks also make the list of
  digests sixteen times as long.
- The search costs a pass over the old file at 320 MiB/s, and only for a
  file that has changed. That is 2.7 Gbit/s, faster than the links on which
  it saves anything.

Two things the measurement changed:

| Change | Result |
| --- | --- |
| The checksum of `rsync`: two sums of 16 bits | First version. In 256 MiB it matched by chance 18 times, each ruled out by hashing a chunk. The number grows with the size of the file times its number of chunks: millions for a file of 100 GiB. |
| A rolling hash of 64 bits: each byte times a power of an odd number | Kept. No match by chance in 256 MiB or in 1 GiB, at the cost of two multiplications for each byte. |
| Asking a table at every byte whether a chunk starts there | First version: 170 MiB/s on a laptop. |
| A bit for each of a million values of the hash, and the table asked only where the bit is set | Kept: 570 MiB/s on the same laptop. |

A file can make the rolling hash match repeatedly with the wrong bytes.
Per file, the receiver stops after at most 4,096 false matches, or one
more than the number of full chunks in the old file, whichever is smaller.
Each candidate must pass its BLAKE3 check.

An end-to-end check used `mux cp TICKET FOLDER/` from Linux to macOS on
the 10 Mbit/s LAN. The old file contained 24 MiB of pseudorandom data.
The source inserted 4 KiB at offset 8 MiB + 29 bytes. With 1 MiB chunks,
the earlier seeder supplied 16 MiB + 4 KiB of file data in 17.79 s.
The seeder with hints supplied 1 MiB + 4 KiB in 1.89 s on the first
request and 1.71 s on a second request to the same seeder. All copies
matched the source byte for byte. Each timing is one run with a release
seeder and debug receiver, starting after the ticket was ready.

Computing hints during indexing increased sender user CPU for a 512 MiB
Linux fixture from 0.22 s to 0.79 s (medians of three). The sender now
computes hints on request, in pages covering at most 16 MiB of source
data, and caches them for the lifetime of the share. Without a request,
the same test measured 0.22 s before and 0.23 s after. Each page costs
eight bytes of hash data per chunk.

The rolling loop is written in safe Rust. It is the first candidate for a
version with `unsafe` or SIMD, if a link is fast enough for the scan to
limit the transfer.

## Encrypted places

One file of 1 GiB that does not compress, copied on a RAM disk of a laptop
(Apple M4) on 2026-12-23, with a release build and with rclone 1.76.1. Five runs
of each, one after the other in turn, and every file that came back was
compared with the first one.

| Copy | Runs, in seconds | Median | CPU seconds |
| --- | --- | ---: | ---: |
| `mux cp FILE FOLDER/`, not encrypted | 0.26, 0.26, 0.26, 0.29, 0.41 | 0.26 s | 0.87 |
| `mux cp FILE crypt:FOLDER` | 0.54, 0.54, 0.54, 0.55, 0.57 | 0.54 s | 3.29 |
| `rclone copy FILE E:` | 4.60, 4.60, 4.61, 4.61, 4.73 | 4.61 s | 4.66 |
| `mux cp crypt:FOLDER//FILE FOLDER/` | 0.55, 0.56, 0.59, 0.64, 1.02 | 0.59 s | 3.23 |
| `rclone copy E:FILE FOLDER/` | 0.69, 0.70, 0.72, 0.79, 0.79 | 0.72 s | 2.16 |

A GiB costs about 2.4 CPU seconds more when it is encrypted. The chunks of a
copy are encrypted by several cores at once, so it still goes at 1.9 GiB/s,
which is more than a disk or a network brings. Making the keys of the
password takes 50 ms at the start of a command.

rclone needs less CPU to decrypt. Its Salsa20 is written for the
instructions of the processor, and the one here is plain Rust. On one core
the `salsa20` crate does 1.12 GB/s, and a version that works on four blocks
at a time did 1.90 GB/s. It was not kept: it is a cipher of our own to look
after, and with several cores the crate is not what limits a copy.

## Method notes

- Compare CPU seconds per GiB first. Wall time on a laptop moves with disk
  state and temperature; on a nearly full SSD it ranged from 85 to 360 MiB/s
  between identical runs. Put `MUX_BENCH_DIR` on a RAM disk or tmpfs.
- Alternate the builds being compared (A, B, A, B) so drift does not look
  like a result.
- macOS `sample` reports where threads spend wall time, including time
  blocked in a system call. It does not show CPU use. An early reading of it
  pointed at file opens and reads; measurement showed they cost nothing.
- For a real CPU profile, run the benchmark under `perf` on Linux.

## Not yet measured

- Two machines over a real network, at 1, 10 or 25 Gbit/s.
- How much of a transfer between machines behind routers goes direct, and
  how much by way of a relay.
- x86 servers, where BLAKE3 and AES-GCM have different costs.
- Windows.
- A real link with a real router, to check the made-up one against.
- Many machines fetching from one, and one fetching from many, over links
  like real ones.
- Web downloads over a real network.
- A bucket over a fast link, and from a machine in the same region.
- A bucket of many small objects, next to `aws s3 sync` and `rclone`.
- A copy to a real bucket, and to one of many small files.
- Google Cloud Storage, Azure, Google Drive, Dropbox and OneDrive: none was
  read from a real account.
- The search for moved chunks on files that are not random: text, images of
  disks with long runs of zeros, archives.
- Where the system time of several web streams goes.
