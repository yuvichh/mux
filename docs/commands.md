# Commands

This describes the commands of release 0.5.
Drive uploads, remote sync, two-way sync, file inspection and mounts
are available in the source tree after 0.5.0. Release 0.4 talks to this
version, and knows nothing of cloud storage. Release 0.3 had `cp`, `sync`
and `probe`, with tickets that carried no secret, and it does not talk to
this version: see [who may fetch](#who-may-fetch). Release 0.2.0 had `seed`,
`get` and `id` only, under the name `p2rent`.

Progress and notes for people go to standard error. What a command produced
goes to standard output, so it can be piped.

## The short way: `mux send` and `mux get`

```console
$ mux send ./photos
seeding  photos  (4.29 MiB, 7 chunks)
code     polar-bulb-catalog-range
on the other machine, run:  mux get polar-bulb-catalog-range
sent     to 1 machine, which has all of it  (4.29 MiB uploaded)
```

```console
$ mux get polar-bulb-catalog-range
./photos	4500007	verified
```

`mux send <PATH>...` offers files or folders to one other machine and gives
**four words** for them. `mux get` with those words, on any other machine,
fetches them into the current folder. Both commands end by themselves:
`send` when the other machine has said it has everything.

- The words are all there is to pass on. They can be read out, typed from
  another screen, or sent in a chat.
- They are read however they are typed: `Polar Bulb Catalog Range`, with
  dots or commas between them, and each word by its first four letters
  (`pola-bulb-cata-rang`).
- They are for **the first machine that uses them**, and no other. A second
  machine that has them ends with 7.
- Other words find nothing, and end with 3.
- Neither machine needs an address or a port of the other: they find each
  other by way of the relays. With `--no-relay`, `send` says what to add:
  `mux get WORDS --no-relay --at HOST:PORT`.
- A copy that was cut off carries on: run `mux get` with the same words
  again, while `send` still runs.
- **For a program**, `send` writes the words alone on standard output when
  that is not a terminal. It does so once this machine can be reached,
  which can be a few seconds after a person is shown them: a program that
  fetches the moment it has the words then finds the machine.

`mux get <WHAT> [FOLDER]` fetches anything that can be fetched: four words,
a ticket, a web address, or `host:path` on a machine reached by SSH. The
folder defaults to the current directory. In builds after 0.5.0, a ticket
or four words can also be fetched into an SSH or cloud folder.

```console
$ mux get https://example.org/big.iso
$ mux get server:/srv/site ./sites/
$ mux get 'mux://450b9c6b…' ./models/
```

For more than one machine, `mux send --ticket` gives a ticket in place of
the words and runs until it is stopped. `--to`, `--once` and `--swarm` go
with it: see [who may fetch](#who-may-fetch).

How four words can stand for an offer is in
[how it works](how-it-works.md#four-words-in-place-of-a-ticket).

## `mux cp`

```console
$ mux cp <SOURCE>... <DESTINATION>
```

Copies each source to the destination. A source is a web address, a file, a
folder, a place on a machine you can `ssh` to, a place in cloud storage, or
a ticket for what another machine offers. The destination is a folder, a
place on a machine you can `ssh` to, a bucket or Drive, or `peer:`,
which offers the sources to other machines.

```console
$ mux cp https://example.org/big.iso ./downloads/      # ./downloads/big.iso
$ mux cp https://example.org/big.iso ./image.iso       # under a name of its own
$ mux cp ./weights ./notes.txt /mnt/backup/            # a folder and a file
$ mux cp server:/var/log/app ./logs/                   # from a machine reached by SSH
$ mux cp s3://my-bucket/datasets/2026 ./data/          # from a bucket
$ mux cp ./weights s3://my-bucket/models/              # to a bucket
$ mux cp ./weights peer:                               # offer it, and print a ticket
$ mux cp 'mux://450b9c6b…' ./models/                   # ./models/weights, from whoever has it
```

The destination is read as `cp` reads it. If it is a folder, or is written
with a slash at its end, the copy goes inside it under the name the source
has. Otherwise it is the name the copy is given.

| Option | Meaning |
| --- | --- |
| `--hash <DIGEST>` | For a source on the web, or one object in cloud storage. The digest the source must have, such as `sha256:` and 64 hex characters: see [digests](#digests). A copy that does not have it is not kept. |
| `--mirror <URL>` | For a source on the web. Another address that holds the same file, read together with the source. Repeatable. It needs a digest of the file, from `--hash` or from a server that sends one: nothing else tells that two servers hold the same bytes. |
| `--streams <N>` | The most requests to make at once to each source, each for a part of a file. The default is 8. A server that refuses some of them is used with those it takes. With 1, a file is one request. |
| `--stall-timeout <SECONDS>` | Give up after this long with next to nothing received: under about a kilobyte a second on every stream. A slow link is waited for. The default is 60. |
| `--bwlimit <RATE>` | Limit bytes fetched per second across all streams, one chunk at a time (for example `500K`, `10M`, `2MB/s`). Also available on `sync`, `mv` and `get`. For a peer offer, set it on the receiver. Server-side moves and copies of backups do not fetch data. |
| `--copy-links`, `-L` | Follow symbolic links on local and SSH sources and copy their targets instead of storing links. Stops on broken links or directory loops. Also available on `sync`, `send`, `seed`, `ls`, `du`, `tree`, `hash` and `check`. |
| `--preserve hard-links` | Keep multiple names for the same regular file when copying a local Unix folder or offering it to a peer. Also available on `sync`, `send` and `seed`. |
| `--preserve xattrs` | Copy portable `user.*` extended attributes on Linux and macOS. Combine options with commas, or use `--preserve all` for hard links, user attributes, ownership and ACLs. |
| `--preserve acls` | Keep compatible access control lists on Linux and macOS. For peer transfers, request ACLs on both machines. |
| `--preserve owner` | Keep the owning user and group on Linux and macOS. For peer transfers, request ownership on both machines. |
| `--checksum`, `-c` | Compare existing destination files by content digest instead of size and modification time. Conflicts with `--size-only`. Where cloud storage gives a [digest](#digests), its files are not downloaded for that. |
| `--size-only` | Skip an existing destination file whenever its byte size matches, ignoring modification times. Conflicts with `--checksum`. |
| `--update`, `-u` | Skip files where the destination is strictly newer than the source. |
| `--ignore-existing` | Skip files that already exist at the destination. |
| `--dry-run` | Say what would be copied, in the same form as a result, and copy nothing. A source on the web is asked what it holds and for none of the file. |
| `--seed` | When the copy is whole, go on offering it to other machines until stopped: see [below](#the-web-and-other-machines-at-once). |
| `--to <NODE>`, `--once`, `--swarm` | For what is offered, with `peer:` or `--seed`: [who may fetch it](#who-may-fetch). |
| `--json` | Write for a program: see [below](#for-a-program). |

A flag may be written before, between or after the places.

### Standard input and output

Use a single `-` in place of one file. Write `./-` for a file literally
named `-`.

```sh
tar -cf - ./photos | mux cp - s3://my-bucket/photos.tar
mux cp server:/srv/photos.tar - | tar -tf -
mux get "$TICKET" - > received.bin
mux cp - - < input.bin > output.bin
```

`mux cp - DEST` reads standard input to the end before writing to a local
file, SSH path or cloud object. The copy uses a private temporary folder
so the transfer engine knows the length and can read chunks in any order.
If `DEST` is a folder, the file is named `stdin`. Each input is a new
copy even if the previous one was the same length.

`mux cp SOURCE -` and `mux get SOURCE -` write just the file bytes to
standard output. With `--json`, the output is a sequence of `data` events
with base64 pieces, as for `mux cat`. Ordinary reads stream directly.
Tickets, whole-file digests, mirrors and custom transfer limits use temporary
disk space before output. A one-time sender receives confirmation only
after mux has flushed the output. `mux cp - -` streams without waiting for
the end of input unless a bandwidth limit is set.

Pipes take one file, without `--dry-run`, filters, comparison, preservation
or sharing options. For folders, use an archive or copy to a directory.

### Keep hard links

```sh
mux cp --preserve hard-links ./photos ./backup/
mux sync --preserve hard-links ./photos ./backup/photos
mux send --preserve hard-links ./photos
```

On Linux and macOS, mux checks which selected names refer to the same
file. It transfers one copy of the bytes and gives it the other names on
the destination filesystem. Two independent files with identical bytes
remain independent. `mux probe` shows the number of extra names when
there are any. `bytes` in the final result counts every name; transfer
progress and `fetched` count the shared bytes once.

Set the flag on the sender. When there are hard links, the ticket uses
[manifest version 2](protocol.md#hard-links-version-2). A compatible
`mux get`, `mux cp` or one-way `mux sync` restores them automatically
to a local Unix folder. For older receivers, omit the flag on the sender.
Keep all names in a group on the same filesystem. Use the default
comparison or `--checksum`; per-file skip options can split groups.
Two-way sync, SFTP and cloud destinations do not support this option.

### Keep user attributes

```sh
mux cp --preserve xattrs ./project ./backup/
mux sync --preserve hard-links,xattrs ./project ./backup/project
mux send --preserve all ./project
```

On Linux and macOS, `--preserve xattrs` copies the `user.*` attributes
of selected regular files and directories, including empty and binary
values. It removes stale attributes in that namespace, even when the
file contents have not changed. Symbolic links, system attributes, ACLs
and macOS resource forks are outside this option. `mux probe` reports
the count when present, without printing names or values.

Set the option on the sender for a peer transfer. The receiver applies
the attributes from the [version 3 manifest](protocol.md#extended-attributes-version-3)
automatically. Use local Linux or macOS destinations and the default
comparison or `--checksum`. As with hard links, preservation is available
for one-way sync. A filesystem that refuses an attribute stops the copy.

### Keep owners and groups

```sh
mux cp --preserve owner ./project ./backup/
mux sync --preserve hard-links,owner ./project ./backup/project
mux send --preserve owner ./project
mux get --preserve owner WORDS ./backup/
```

For local copies and one-way sync on Linux and macOS, `owner` records
the user and group of each regular file and directory. The receiver looks
up each name locally and falls back to its numeric ID when the name is
missing or unknown. Symbolic links have no ownership record. `mux probe`
reports how many entries have records without printing account names.

For a peer transfer, include `owner` on the sender (`send`, `seed` or
`cp` to `peer:`) and the receiver (`get`, `cp` or `sync`). An offer with
ownership needs a receiver that reads [manifest version 4](protocol.md#ownership-version-4).
If the receiver omits `owner`, or lacks permission to set an owner or
group, mux still copies the data and reports how many paths skipped
ownership. A receiver requesting ownership from an older ticket gets an
error before the copy starts. Use the default comparison or `--checksum`.

### Keep access control lists

```sh
mux cp --preserve acls ./project ./backup/
mux sync --preserve all ./project ./backup/project
mux send --preserve acls ./project
mux get --preserve acls WORDS ./backup/
```

Linux copies POSIX access ACLs and directory default ACLs, including
numeric user and group IDs. macOS copies ordered extended ACLs, including
allow, deny and inheritance flags. One-way sync notices ACL-only edits
and removes stale ACLs even when the file bytes match. Symbolic links
are excluded. Use local destinations with the default comparison or
`--checksum`. For ACLs stored in Linux system attributes, request `acls`
explicitly: `xattrs` alone copies only the user namespace.

Peer offers with ACLs use [manifest version 5](protocol.md#access-control-lists-version-5).
Request `acls` on both the sender and receiver to restore them. If the
receiver omits the option, uses a different ACL format, or writes to a
filesystem without ACL support, mux reports the number of affected paths.
It does not translate permissions between Linux and macOS. Other errors,
including permission failures, stop the copy. `mux probe` reports the
number of paths with explicit ACLs.

### Filter a folder

In builds after 0.5.0, use `--exclude <PATTERN>` to skip an entry and
`--include <PATTERN>` to keep an exception. Repeat the flags in the order
you want them checked. **The first match wins.** Unmatched entries stay
in the transfer. Each folder you name starts a new root.

```sh
mux cp ./project gdrive://Backups/ --exclude node_modules/ --exclude .git/ --dry-run
mux sync ./site server:/srv/site --include access.log --exclude '*.log' --delete --dry-run
mux send ./photos --include '*/' --include '*.jpg' --exclude '*'
mux cp ./project peer: --exclude-from ./skip.txt
```

Quote wildcards so your shell passes them to mux. Patterns use `/` on every
platform. Names are case-sensitive, including names starting with a dot.

| Pattern | Example | What it matches |
| --- | --- | --- |
| Name | `.git` | The name at any depth. |
| `*` | `*.tmp` | Any run within a single name, including an empty run. |
| `?` | `part?.zip` | One byte within a name, as in Git. |
| Leading slash | `/out` | Only the entry at the root. |
| Internal slash | `src/*.rs` | Rust files immediately inside the top-level src folder. |
| Trailing slash | `cache/` | Directories named cache at any depth. A link is a separate entry. |
| `**` between slashes | `src/**/test` | A test entry anywhere under src, including directly under it. |
| Leading or trailing `**` | `**/log`, `docs/**` | A log entry at any depth, or everything inside docs. |

`--exclude-from <FILE>` and `--include-from <FILE>` insert UTF-8 pattern
files at that point in the command. Each nonblank line is one pattern.
Lines beginning with `#` are comments. Mux reads only the files you
specify. Brackets and exclamation marks are literal.

You can also narrow a folder by exact path list, size or age (repeatable
flags combine in order; size and age apply to regular files under a
folder):

| Option | Meaning |
| --- | --- |
| `--include-from <FILE>` | Read inclusion patterns from a file in rule order, one per line (repeatable). |
| `--files-from <FILE>` | Restrict to the listed paths relative to the root, one per line, skipping `#` comments and blank lines (repeatable). A listed folder includes its contents. Mux skips unrelated folders before opening them. |
| `--min-size <SIZE>` | Only include regular files of at least this size (for example `10K`, `5MiB`, `2MB`). |
| `--max-size <SIZE>` | Only include regular files of at most this size (for example `100M`, `1GiB`). |
| `--min-age <DURATION>` | Only include regular files older than or equal to this age (units `s`, `m`, `h`, `d`, `w`, `y`, for example `7d` or `1h30m`). |
| `--max-age <DURATION>` | Only include regular files newer than or equal to this age (for example `24h` or `30m`). |

Sizes and rates use bytes by default. `K` and `KiB` mean 1,024 bytes;
`KB` means 1,000. The same distinction applies through `P`. Age filters
skip files with no known modification time. A file omitted on the source
by size or age is protected from `sync --delete` even if its destination
copy would pass the filter. `--delete-excluded` removes that protection.

These rules work with local, SSH and cloud folders for `cp` and `sync`.
The root itself is always included, even when it is a single file. Once a
folder is excluded, mux skips its entire contents. To select only JPEGs
in the third example, the first rule keeps directories open for traversal.
A bucket can return all keys together. Mux skips excluded keys before
reading their contents.

For `send`, `seed` and `cp` to `peer:`, the manifest contains only the
selected entries. Choose filters when offering a folder. A receiver uses
the ticket as offered. Web addresses and tickets reject filter flags.

Use `cp --dry-run` or `sync --dry-run` to preview the selection. Excluded
paths are listed on standard error or as `excluded` events with `--json`.
An excluded folder gets one line for the whole subtree.

With `sync --delete`, exclusions also protect destination entries and
the directories needed to hold them. A replacement that would destroy a
protected entry stops the sync. To remove excluded destination entries
too, explicitly add `--delete-excluded` alongside `--delete`. Preview the
result first. The trash and mass deletion checks still apply. Two-way
sync applies the same filters to both sides and preserves the previous
comparison for excluded files.

### What a copy does

- It is written under a name ending `.mux-part` and renamed when it is
  whole, so a file with its final name is always a whole one.
- A copy that was interrupted is carried on with when the command is run
  again, if the server tells versions of the file apart (an `ETag` or a
  `Last-Modified`) and sends parts of it on request.
- If the file changes on the server while it is read, the copy ends with an
  error and nothing of it is kept.
- A file that is already there with the size and time the server gives is
  left alone and not read.
- In builds after 0.5.0, long runs of zeros are left out where the file has
  only zeros already, as `cp` and `rsync -S` do. An image of a disk that
  is mostly empty takes no more room than what is in it. What another machine
  is known to have only zeros in is not fetched. macOS keeps such holes if
  they are 16 MiB or longer, and Windows keeps none.

A folder is copied with everything in it: its files, the folders that hold
nothing, links that stay inside it, permissions and the time each file was
last changed. Special files, links that lead out of the folder, and copies
that were never finished are left out, and a note says how many. Every file
is written under a part name first, as above.

Copying a folder again copies only the files that are not there with the
size and the time of the source: the others are left alone and not read. So
a copy that was cut off is finished by running it again, and the files it
had finished are not fetched a second time. A file that was in flight is
carried on with, as above. `cp` removes nothing: making a folder the same
as another, with what was removed there removed here, is `sync`. A folder
cannot be copied into itself.

### Standard output

One line for each source, with tabs between its three parts: the path that
was written, its size in bytes, and how far it was checked.

| Checked | Meaning |
| --- | --- |
| `verified` | Every byte was compared with a digest given for the file. |
| `consistent` | No digest was known. The source stayed what it was throughout. For a folder, nothing checks that: its files are read once, as they are. A file that was there already with the size and time of the source was not read. |
| `already there` | Every file was there with the size and time the source gives, and nothing was read. |

### Digests

A digest of a file is written as its kind, a colon and hex characters.

| Kind | Hex characters | What it is |
| --- | --- | --- |
| `sha256:` | 64 | SHA-256, as `sha256sum` prints it. Google Drive, Hugging Face and container registries give it. |
| `blake3:` | 64 | BLAKE3, as `b3sum` prints it. |
| `md5:` | 32 | MD5, as `md5sum` prints it. It shows damage. It is no protection from someone who makes two files with one MD5 on purpose. |
| `dropbox:` | 64 | The content hash of Dropbox. |
| `quickxor:` | 40 | The quickXorHash of OneDrive. It shows damage, as MD5 does. |

`--hash` takes any of them. Google Drive, Dropbox and OneDrive give the
digest of a file with its name, and a copy from one of them is checked
against it. To compare two files, `mux check` and `--checksum` use the
digest that one side has, and read only the other. If neither has one, both
are read and compared by SHA-256.

In builds after 0.5.0, a machine reached by SSH [works out the
digest](#digests-over-ssh) of a file itself, if it can, and the file does not
come over the connection.

A bucket gives a hint. Google Cloud Storage has the MD5 of most objects, and
the ETag of an object in S3 is its MD5 unless it was sent in parts or
encrypted with a key from KMS. A file with that MD5 is the same, and the
object is not read. If the MD5 is another, the object is read and compared
by SHA-256. Large objects are sent in parts, by mux and by others, and the
ETag is then the MD5 of the MD5s of the parts, with how many there are. In
builds after 0.5.0 mux works out the same from the file that is here, if the
parts were as large as `aws`, `rclone`, `s3cmd` or the AWS console makes them,
or the smallest whole number of MiB that gives as many parts. A copy from a bucket is not checked against the MD5, which is
four times as slow to work out as SHA-256. The MD5 of a blob in Azure is
what its sender said, and mux does not use it.

### From a machine you can ssh to

```console
$ mux cp server:/srv/site ./
./site	31440012	consistent
```

A source written `host:path` is a file or a folder on another machine, the
way `scp` and `rsync` write one. **Nothing is installed there**, and nothing
is set up: mux runs the `ssh` of this system and asks for SFTP, which every
SSH server has on.

- `host` is whatever `ssh` takes: a name, an address, `user@host`, or a
  host of `~/.ssh/config`. Keys, agents, jump hosts and a password typed at
  the terminal work as they do for `ssh`.
- A path that does not begin with `/` is read from the home folder, and
  `server:` is the home folder. `server:~/site` is the same as
  `server:site`.
- To give a port, write `ssh://user@host:2222/srv/site`. There the path
  begins at the root, and `ssh://host/~/site` at the home folder.
- A folder is copied with its files, its empty folders, links that stay
  inside it, permissions and times. Times are kept to the second, which is
  all SFTP carries.
- A copy that was cut off carries on when the command is run again, and a
  file that is there with the same size and time is not read. So the second
  run of a finished copy reads nothing.
- The copy is `consistent`: each file was the one that was looked at, from
  its first byte to its last. A file that changes on the other machine
  while it is read ends the copy with 5.
- `mux sync server:/srv/site ./site` and `mux probe server:/srv/site` take
  the same places.

#### Digests over SSH

`mux hash`, `mux check` and `--checksum` need the digest of a file. In builds
after 0.5.0 the other machine is asked for it when more than 1 MiB would have
to be read:

- mux runs `ssh` a second time, once, for `sh` on that machine. It is told to
  run what is there: `sha256sum`, `shasum`, `sha256` or `openssl` for a
  SHA-256, and `md5sum`, `md5` or `openssl` for an MD5.
- That `ssh` never asks for a password. If yours needs one, or the machine
  allows only SFTP, has none of these programs or shows other files over SFTP
  than a shell sees, the files are read as before. The answer is the same and
  takes longer.
- To type a password once for both, let `ssh` share a connection:
  `ControlMaster auto`, `ControlPath ~/.ssh/%C` and `ControlPersist 1m` in
  `~/.ssh/config`.

### To a machine you can ssh to

```console
$ mux cp ./site server:/srv/
server:/srv/site	31440012	consistent
```

The destination is written the same way, and the copy follows the rules of
a copy into a folder. Nothing is installed there either.

- `server:/srv/` is a folder to put the copy in, under the name the source
  has. It is made if it is not there. `server:/srv/www`, with no slash at
  its end, is that folder if it is one, and otherwise the name the copy is
  given. `server:` is the home folder.
- The source may be a folder, a file, a web address, another machine,
  a cloud path or a ticket. A ticket keeps its original name.
- Each file is written under a name ending `.mux-part` beside its place,
  and gets its name in one step when every byte of it is there. So a copy
  that is cut off, or a machine that is switched off in the middle, leaves
  no half-written file under a name anything would open.
- Run again, it sends only the files that are not there with the size and
  the time of the source. A file that was in flight is begun again, unless
  it is larger than one piece (1 MiB): then it is carried on with.
- Files, empty folders, links that stay inside the folder, permissions and
  times go across. Times are kept to the second.
- **What is not promised there:** that a file lasts through a power cut of
  the *other* machine the moment it has its name. SFTP can flush one file
  at a time and nothing more, which made a copy of small files up to eight
  times as slow when it was tried, so mux does not ask for it. `scp`,
  `rsync` and `sftp` do not either.
- A server that is not OpenSSH's may lack the request that replaces a file
  in one step. There a file that is already there is removed and then
  replaced, and links are left out, with a note that says how many.
- `mux sync ./site server:/srv/site` updates that exact directory.
  A destination must name a file or folder below the server root.
  Sync compares regular files by size and modification time to the
  second. It refuses links and skips permission-only differences.
  The default trash uses the [OpenSSH hard-link extension](https://raw.githubusercontent.com/openssh/openssh-portable/master/PROTOCOL).
  If the server cannot make the backup, mux stops. Use `--no-trash`
  only when losing the original is acceptable.
- A file on this machine with a colon in its name is written `./name:1`,
  as for `scp`.
- `MUX_SSH` names another program to run in place of `ssh`, as `GIT_SSH`
  does for git.

[Performance](performance.md#next-to-scp-rsync-and-sftp) has both ways
timed next to `scp`, `rsync` and `sftp`.

### To a web address

```sh
mux cp ./report.pdf 'https://bucket.s3.amazonaws.com/report.pdf?X-Amz-Signature=…'
mux cp ./a.bin ./b.bin https://files.example.org/incoming/
tar -cf - ./photos | mux cp - https://files.example.org/incoming/photos.tar
```

A destination that is a web address is sent one file with `PUT`, as `curl
-T` sends one: to a signed upload address, or to a server that takes files.

- The source is one file from any place `cp` reads: this machine, a server,
  a bucket, a registry, another web address, a ticket or standard input.
  If the path ends with `/`, each file goes there under its own name.
- The file is sent as it is read. One whose digest is known, from `--hash`
  or from its source, is fetched and checked first, and not sent if it is
  wrong.
- What follows `?` in the address is shown in no result and no message: a
  signed address lets whoever has it write there.
- mux sends no login, and does not follow a server that sends the file on
  to another address. An upload that was cut off starts again.

### From the Hugging Face Hub

```sh
mux ls hf://hf-internal-testing/tiny-random-bert
mux probe hf://hf-internal-testing/tiny-random-bert/pytorch_model.bin --json
mux cp hf://hf-internal-testing/tiny-random-bert ./model --exclude '*.h5'
mux get hf://hf-internal-testing/tiny-random-bert@f171d7baecaf37b5da5a3616d8833b9969753535/config.json -
mux sync hf://datasets/lhoestq/demo1/data ./data
mux get hf://spaces/gradio/hello_world/README.md
```

`hf://owner/repo` names a whole model repository. Add `/path` for one
file or folder. Use `hf://datasets/owner/repo` for a dataset or
`hf://spaces/owner/repo` for a Space. Names in the file path are literal;
quote a path containing spaces. A trailing slash requests a folder.

Mux resolves `main` once and reads every file at that commit. To select
a branch, tag or commit, put `@revision` after the repository name. Write
slashes in a revision as `%2F`, as in `@refs%2Fpr%2F8`. For a repository
without an owner, use an explicit revision before a path, for example
`hf://gpt2@main/config.json`.

Public repositories need no credentials. For private or gated repositories,
obtain access on the Hub and set `HF_TOKEN` to a read token. To use another
Hub, set `HF_ENDPOINT` to its HTTPS URL. Mux only sends the token to that
origin. HTTP is accepted on loopback for local testing.

`probe` shows the SHA-256 supplied for each Git LFS file. Mux checks that
digest before committing the file or writing it to standard output. A Git
blob ID includes a header, so it identifies a version for resuming but
does not by itself make a download `verified`. Use `cp --hash` with a
known digest for an individual file. Git supplies no file times, so
`sync` compares equal-sized files by content unless you use `--size-only`.
Mux reads repository metadata up to 64 MiB and refuses incomplete listings.
The `web` feature provides `hf://` as a read-only source.

### From a container registry

```sh
mux ls oci://alpine:3.20
mux cp 'oci://alpine:3.20?platform=linux/arm64' ./images/
mux get oci://ghcr.io/org/model:v1
mux get oci://ghcr.io/org/model:v1/weights.bin
```

`oci://registry/repository:tag` names an image or an artifact, as `docker
pull` names it: a name with no registry is in Docker's own, and no tag
means `latest`. `@sha256:` and 64 hex characters in place of the tag name
one version for good. The tag is resolved once, and everything after that
is asked for by its digest.

- **An image is copied as an OCI layout**: a folder with `index.json`,
  `oci-layout` and `blobs/`, which `docker load`, `podman` and `skopeo`
  read. Every manifest and layer is as the registry has it, so its digest
  is the same. To load one into Docker:
  `tar -C ./images/alpine -cf - . | docker load`.
- **An artifact of named files is copied as those files**, as `oras pull`
  leaves them, and a Helm chart as the `.tgz` that `helm pull` leaves.
- An image for several platforms is copied for all of them. Add
  `?platform=linux/arm64`, and quote the place, for one. A variant such as
  `linux/arm/v7` may be named too.
- After a tag or a digest, `/path` names one file or folder of the copy, as
  `mux ls` lists it.
- The copy is `verified`: each blob is checked against the SHA-256 the
  registry names it by, and each manifest against the one that names it.
- `mux sync` brings a folder to what a tag names now, and fetches only the
  layers that are not there.

A private repository needs a login. Mux uses the one `docker login` or
`podman login` left: in the file `REGISTRY_AUTH_FILE` names, in
`config.json` in the folder `DOCKER_CONFIG` names or in `~/.docker`, or
with the credential helper that file names. A registry on this machine is
spoken to over HTTP, and every other over HTTPS.

The `web` feature provides `oci://` as a read-only source. Layers are not
unpacked.

### From a bucket or a drive

```console
$ mux cp s3://my-bucket/datasets/2026 ./data/
./data/2026	12045356	consistent
```

A source written with `s3://`, `gs://`, `az://`, `gdrive://`, `dropbox://`,
`onedrive://` or `webdav://` is an object or a folder in cloud storage. **There is no file of settings**: each store
is told who you are the way its own tool is, so a machine where `aws`,
`gcloud` or `az` works needs nothing more.

| Written | Where it is | Who you are |
| --- | --- | --- |
| `s3://bucket/path` | Amazon S3, or a store that speaks as it does | `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`, or the profile `AWS_PROFILE` names |
| `gs://bucket/path` | Google Cloud Storage | The file `GOOGLE_APPLICATION_CREDENTIALS` names, or what `gcloud auth application-default login` leaves |
| `az://container/path` | Azure Blob Storage | `AZURE_STORAGE_ACCOUNT`, with `AZURE_STORAGE_KEY` or `AZURE_STORAGE_SAS_TOKEN`. Or `AZURE_STORAGE_CONNECTION_STRING` alone |
| `gdrive://path` | Google Drive | [`mux login gdrive`](#mux-login-and-mux-logout). Or `MUX_GDRIVE_ACCESS_TOKEN`, or `MUX_GDRIVE_REFRESH_TOKEN` with `MUX_GDRIVE_CLIENT_ID` and `MUX_GDRIVE_CLIENT_SECRET` |
| `dropbox://path` | Dropbox | [`mux login dropbox`](#mux-login-and-mux-logout). Or `MUX_DROPBOX_ACCESS_TOKEN`, or `MUX_DROPBOX_REFRESH_TOKEN` with `MUX_DROPBOX_CLIENT_ID` |
| `onedrive://path` | OneDrive | [`mux login onedrive`](#mux-login-and-mux-logout). Or `MUX_ONEDRIVE_ACCESS_TOKEN`, or `MUX_ONEDRIVE_REFRESH_TOKEN` with `MUX_ONEDRIVE_CLIENT_ID` |
| `webdav://path` | [WebDAV](#webdav) collection at `MUX_WEBDAV_ENDPOINT` | Anonymous, `MUX_WEBDAV_USERNAME` and `MUX_WEBDAV_PASSWORD`, or `MUX_WEBDAV_TOKEN` |

- A bucket that is open to everyone needs no key. On a machine with no key
  in sight a bucket is read as anyone reads it, and only if it refuses is a
  key looked for further off, which is how a machine in Amazon's or
  Google's cloud is given one.
- The region of a bucket of Amazon's is read from `AWS_REGION`, and asked
  of Amazon if it is not there. A store that is not Amazon's, such as
  MinIO, Cloudflare R2 or Backblaze B2, is named in `AWS_ENDPOINT_URL`.
- A path that is one object is copied as a file. Any other path is a
  folder: everything below it. `s3://my-bucket` is all of the bucket, and
  `gdrive://` all of the drive.
- A bucket has no folders, only names with `/` in them. The folders on the
  way to an object are made, with the permissions `755`, and each file has
  `644` and the time the store gives for it.
- Left out, with a note that says how many: a name no folder could hold
  (`..`, nothing between two slashes, a `:` or a `\`), a second thing of
  one name, an object that is in the way of a folder (`a` beside `a/b`),
  and in a drive a document that has no bytes of its own, as a Google Doc
  or a Dropbox Paper document has none.
- A file is read in parts, `--streams` of them at a time, each a request
  of its own.
- A copy that was cut off carries on when the command is run again, and a
  file that is there with the same size and time is not read.
- A copy from Google Drive, Dropbox or OneDrive is `verified` against the
  [digests](#digests) the drive gives. One from a bucket is `consistent`,
  and with `--hash` one object is `verified`.
- S3, Google Cloud Storage and Azure send a part of an object only if it is
  still the version that was listed, and a drive is asked before each read.
  An object that changes while it is read ends the copy with 5.
- `mux sync s3://my-bucket/site ./site` and `mux probe s3://my-bucket/site`
  take the same places.

### To a bucket

```console
$ mux cp ./weights s3://my-bucket/models/
s3://my-bucket/models/weights	31440012	consistent
```

A destination written with `s3://`, `gs://` or `az://` is a bucket. The
source may be a file, a folder, a web address, a machine reached by SSH,
a cloud path or a ticket. The keys are read as they are
for [copying from one](#from-a-bucket-or-a-drive), and here they have to
let this machine write.

- The destination is read as `cp` reads one. Written with a `/` at its
  end, or with something below it in the bucket already, the copy goes
  inside it under the name the source has. Otherwise it is the name the
  copy is given: `mux cp ./a.txt s3://my-bucket/notes/b.txt`.
- **A file is in the bucket whole or not at all.** It is sent while it
  arrives, and this machine needs no room for it. A file of up to 8 MiB goes
  in one request. A larger one goes in parts, eight at a time, which the
  bucket puts together when the last has come. About 128 MiB are held in
  memory at most, or four parts of a file that is over 300 GiB.
- A copy that was cut off carries on when the command is run again on the
  same machine: the parts that are in the bucket stay there, and the others
  are fetched and sent. A file of up to 8 MiB starts over.
- **Parts that were sent take room in the bucket** until the copy is
  finished, and cost what other bytes there cost. If you do not run it
  again, have the bucket remove them: with a
  [lifecycle rule](https://docs.aws.amazon.com/AmazonS3/latest/userguide/mpu-abort-incomplete-mpu-lifecycle-config.html)
  for incomplete uploads, or by hand.
- Some copies make a file whole on this machine first, and read it again to
  send it: to Azure, to a directory bucket of S3 Express, what a ticket
  names, and a file over 8 MiB that is to have a certain digest. One from
  Dropbox, OneDrive, Google Drive or the Hugging Face Hub may have one, and
  one with `--hash` does. It is checked before any of it is sent.
- What is kept on this machine is in the cache of this user, or in the folder
  `MUX_STAGING` names: a record of the parts that were sent, and the files
  that are made whole first. Those need room for the largest of them, or for
  a few small ones. All of it is removed once the file is in the bucket.
- A file that is in the bucket with the same size and time is not sent
  and not read. The time a file was last changed is kept with its object
  as `mtime`, where rclone keeps it too, because a bucket's own time is
  when the object was sent.
- **A bucket that says it is busy, meets with a fault or hangs up is asked
  again,** up to five times: after 0.1, 0.4, 1.6, 6.4 and 25.6 seconds, or
  after as long as it says. Only what it did not take is sent again. One
  that never was reached is not waited for, so a wrong address is said at
  once. The same goes for listing, moving and removing what is in a bucket.
- A bucket has no folders, links or permissions. A link is left out, with
  a note that says how many. A folder with nothing in it is not made.

### WebDAV

```sh
export MUX_WEBDAV_ENDPOINT=https://files.example.org/dav/alice/
mux ls webdav://
mux cp ./notes.txt 'webdav://Meeting notes/'
mux get 'webdav://Meeting notes/notes.txt' -
mux sync ./photos webdav://Archive/Photos --dry-run
```

`webdav://` names the collection at the endpoint. Write names literally,
including spaces and `%`. Set the final HTTP or HTTPS URL directly: mux
does not follow redirects. Keep credentials out of the URL. For Basic
authentication set both username and password in the environment; for
bearer authentication set only the token. Use HTTPS for private shares.

Mux lists one folder at a time with `PROPFIND` and reads files with HTTP
byte ranges. Each upload streams a complete staged file in one `PUT`.
Empty directories are kept. The server sets file times, so one-way sync
**to WebDAV** compares equal-sized files by content by default, even in a
dry run. This can read files on both sides. `--size-only` skips that read.
`touch` can create an empty file but cannot retime an existing one.

Backups require server-side `COPY`, and moves use `MOVE`. Both require
a new destination name. Mux checks a collection is empty before removing
it and stops if a listing fails or omits the collection itself.

### To a drive

```sh
mux login dropbox
mux cp ./notes.txt dropbox://Projects/
mux cp ./photos gdrive://Archive/Photos
mux sync ./photos onedrive://Archive/Photos --dry-run
```

`gdrive://` is Google Drive, `dropbox://` is Dropbox and `onedrive://` is
OneDrive. [`mux login`](#mux-login-and-mux-logout) lets mux in, once. A token
in the environment does too: give a refresh token for a long transfer, and
mux gets a new access token when it needs one.

Mux creates missing folders, including empty ones. It replaces a file only
if it is still the version mux saw, and stops with 5 if it is not.

- **Google Drive** may hold two files of one name. Resolve that before
  writing. A Google document or shortcut cannot be replaced with a binary
  file.
- **Dropbox and OneDrive** take `Notes` and `notes` for one name. Mux stops
  before it writes one in the place of the other. Both keep the time of a
  file to the second.
- Dropbox takes the time of a file only with its bytes, so `mux touch` can
  make an empty file there and cannot change the time of one.
- Something that is removed goes where the drive keeps what was deleted,
  from which you can bring it back for a while. In Google Drive that is so
  for what a sync removes, unless `--no-trash` is given.

Each file is made whole on this machine before it is sent, in the cache of
this user. Keep enough free space there for the largest, or set `MUX_STAGING`
to a private directory on another disk. Mux sends up to 10 MiB per request, and holds the size and the digest
in the drive's final answer against the bytes it sent. For an interrupted
upload, rerun the command with the same staging location. Mux asks the
drive which bytes arrived. A changed file or expired session starts a new
upload. Treat the staging directory as private because it holds both files
and upload session URLs. A drive that is asked too much says how long to
wait, and mux waits.

### Encrypted places

`crypt:` in front of a folder makes an encrypted folder of it. The folder
can be on this machine, on one reached by SSH, or in a bucket or a drive.
Whoever keeps it sees neither what the files hold nor what they are called.
What is in it is named after a `//`:

```sh
export MUX_CRYPT_PASSWORD='a long sentence only you know'
mux cp ./photos crypt:gdrive://Backup
mux ls crypt:gdrive://Backup
mux cp crypt:gdrive://Backup//photos/2026 ./restored/
mux sync ./site crypt:server:/srv/site --delete
mux mount crypt:gdrive://Backup ./mnt
```

| Written | |
| --- | --- |
| `crypt:s3://bucket/backup` | All of the encrypted folder `backup` |
| `crypt:s3://bucket/backup//2026/beach.jpg` | One file in it, by its plain name |
| `crypt:server:backup//2026/` | A folder in one on another machine |
| `crypt:$HOME/vault` | One in the home folder. A shell does not replace a `~` after `crypt:` |

The password is read from `MUX_CRYPT_PASSWORD`, since other users of a
machine can see the arguments of a command. **Without it nothing in the
folder can ever be read again,** by mux or by anyone. Keep it somewhere
else than in the folder it opens.

**The format is that of `rclone crypt`,** with its default settings, so
each reads what the other wrote. For a folder made with rclone, give the
password you typed when you made it and not the one in `rclone.conf`, which
`rclone reveal` turns back. If you gave a second one, set
`MUX_CRYPT_PASSWORD2` to it. Folders made with other settings for the names
of files are not read.

- **What is hidden:** the bytes of a file, its name, and the names of the
  folders it is in. Bytes that were changed are never given out: reading
  them ends with [exit code](#exit-codes) 6.
- **What is not:** the name of the encrypted folder itself, how many files
  and folders there are, how large each file is, and when it was changed.
- **What the format does not notice:** that whoever keeps the folder removed
  a file, gave one the name of another, put back an older version, or cut
  one off exactly between two of its blocks of 64 KiB.
- **A password that does not fit** is noticed before anything is written, if
  something is in the folder already. A new folder begins empty.
- **Names** have room for 143 bytes. Symbolic links are left out unless
  `--copy-links` copies what they name.
- **Filters and messages** use the plain names and sizes. A copy or a sync
  *to* an encrypted place counts the bytes it writes, which are 32 more for
  a file and 16 more for each 64 KiB of it.
- **What was not encrypted with this password** is left out when the folder
  is read, and that is said. A sync never removes it, and `mux rm -r` leaves
  it where it is. Names that begin with a dot, such as `.DS_Store`, are
  not mentioned.

`cp`, `sync`, `ls`, `tree`, `du`, `cat`, `hash`, `check`, `probe`, `mount`,
`serve`, `mkdir`, `rmdir` and `rm` all take an encrypted place. `mv` moves
within one, and from one to another. A sync goes in one direction, and
compares files by size and time: the encrypted bytes are others each time,
so there is no `--checksum`, `--two-way` or `--watch` *to* an encrypted
place. Its trash is encrypted too, and the place a sync names it by can be
listed like any other. A file whose copy was cut off is sent again from its
beginning.

### To and from another machine

```console
$ mux cp ./weights peer:
seeding  weights  (400.68 MiB, 402 chunks)
for      whoever has the ticket
mux://450b9c6b…6d2bfc54?secret=24591239…55097e5f&peer=35964d95…f14dd0e7@https://euc1-1.relay.n0.iroh.link./
```

`mux cp <PATH>... peer:` offers files or folders on this machine to others.
It writes one ticket for each path to standard output, and goes on serving
until it is stopped with Ctrl-C. Only what is on this machine can be
offered.

```console
$ mux cp 'mux://450b9c6b…6d2bfc54?secret=24591239…55097e5f&peer=35964d95…f14dd0e7@https://euc1-1.relay.n0.iroh.link./' ./models/
./models/weights	420143104	verified
```

`mux cp <TICKET> <FOLDER>` fetches the offered file or folder. In builds
after 0.5.0 the destination can also be on an SSH server, in a bucket or
in a drive. The first command previews the SSH copy. If the ticket names
`photos`, either of the next two copies puts `photos` inside the named folder.

```sh
mux cp "$TICKET" server:/srv/incoming/ --dry-run
mux cp "$TICKET" server:/srv/incoming/
mux cp "$TICKET" gdrive://Incoming/
```

The receiving machine checks the chunks and writes them over SSH, or makes
each file whole on its own disk and then uploads it. It can read back a remote
file to check its chunks before reusing it. A preview asks for the
manifest and may check the destination folder. It transfers no file
contents. A one-time sender is told the copy is complete only after
the destination has finished writing.

- Every chunk is compared with the digest the ticket carries, so the copy
  is always `verified`. `--hash` and `--mirror` are not for a ticket.
- What a ticket names keeps its name. The destination is the folder to put
  it in, written with a slash at its end if it is not there yet.
- A copy that was interrupted is carried on with when the command is run
  again: what is there is checked, and only what is missing is fetched.
- If a file of the same name already exists, an indexed sender can supply
  rolling hashes. The receiver searches that file for missing full chunks,
  including chunks shifted by insertions or deletions. It verifies each
  match against the ticket's manifest and fetches the rest.
- Each peer sends as many chunks at once as its connection allows.
  `--streams` does not limit peer traffic. `--max-peers <N>` limits how
  many machines to copy from at once, 8 by default.
- A remote copy never offers the files to peers. A local copy shares
  chunks while downloading only for a [swarm ticket](#who-may-fetch).
- `--seed` requires a local destination. After the copy finishes, mux keeps
  offering what it copied to other machines, until it is stopped with
  Ctrl-C. It writes a ticket of its own for it, after the line that says
  what was written. What a swarm's ticket names is offered on under that
  ticket.

### Who may fetch

A ticket holds a secret, made new each time something is offered. A machine
is answered only if it shows that it knows the secret. The secret itself is
never sent: what is sent is good for the two machines of one connection and
for nothing else. A machine without it learns nothing, not even whether
this machine holds what it asked for.

So a ticket is to be passed on the way a password is. Whoever has it can
fetch, for as long as the offer runs. Stopping the offer ends that, and
offering the same folder again makes a ticket with a new secret: the old
one opens nothing.

Three flags narrow or widen this, for `cp` to `peer:`, for `seed`, and for
`--seed` after a copy:

| Flag | Who may fetch |
| --- | --- |
| none | Whoever has the ticket, from this machine. |
| `--to <NODE>` | Only that machine, with the ticket. `NODE` is what `mux id` prints there. Repeatable. A ticket that reaches anyone else is of no use to them. |
| `--once` | Only the first machine that asks with the ticket. It can ask again, to carry on with a copy that was cut short. Every machine after it is refused. The command ends by itself when that machine has said it has everything. |
| `--swarm` | Whoever has the ticket, from this machine and from each other. |

```console
$ mux id                                   # on the machine that is to fetch
35964d95…f14dd0e7
$ mux cp ./weights peer: --to 35964d95…f14dd0e7
seeding  weights  (400.68 MiB, 402 chunks)
for      1 named machine, with the ticket
mux://450b9c6b…
```

A machine that has the ticket and is not let in ends with 7, and is told
so:

```console
$ mux cp 'mux://450b9c6b…' ./models/
error: cannot copy from mux://450b9c6b…6d2bfc54: the machine that offers it does not let this machine fetch it
hint: the ticket is for other machines, or was for the first to ask. Whoever offers it can name this machine with `--to` and what `mux id` prints here
```

**A swarm.** Without `--swarm`, a machine that fetches serves nothing, and
the machine that offers tells nobody who else fetched. With it, the ticket
ends in `&swarm=1`, and every machine that fetches with it also serves what
it has to the other holders of the ticket, from the first chunk on. A
machine that asks one of them is told where the others are. That is what
makes many machines quick to fill from one. It also means every holder of
the ticket learns the addresses of the others, so it is for machines that
may know of each other. `--to` and `--once` cannot be joined with
`--swarm`: the others of a swarm have no way to know of the list.

An error message names a ticket by the id of what it offers and leaves the
rest out, so that a message pasted somewhere gives no secret away.

### The web and other machines at once

The second machine to want a file from the web need not load the server
again. The first copies it with `--seed`:

```console
$ mux cp https://example.org/big.iso ./downloads/ --seed --swarm
./downloads/big.iso	1288490188	consistent
mux://450b9c6b…6d2bfc54?secret=24591239…55097e5f&peer=35964d95…f14dd0e7@https://euc1-1.relay.n0.iroh.link./&swarm=1&url=https://example.org/big.iso
```

After the line that says what was written comes a ticket, and the command
goes on offering the file. The ticket names this machine and the web
address the file came from, and with `--swarm` it is a
[swarm's](#who-may-fetch). Every other machine copies with it:

```console
$ mux cp 'mux://450b9c6b…?secret=24591239…&peer=35964d95…&swarm=1&url=https://example.org/big.iso' ./downloads/ --seed
./downloads/big.iso	1288490188	verified
```

- That copy reads from the machines that have the file and from the web
  address in one transfer, and takes each chunk from whichever gives it
  first.
- It is `verified` against the first machine's copy: every chunk is
  compared with the digest that machine worked out, whoever sent it. A
  server that has since changed the file gives chunks that do not match,
  and nothing more is asked of it.
- A web address that cannot be reached, or holds a file of another size,
  is left out with a note, and the machines finish the copy. A machine
  that sends wrong bytes is dropped, and the web address fills in.
- Nothing vouches for the first copy itself beyond what vouches for any
  copy from the web. Give the first machine `--hash` if the digest of the
  file is known.

- Each machine that copies with `--seed` is one more to copy from: the
  ticket stays the same, and a machine that asks one holder is told of the
  others. Without `--swarm` on the first, each would offer its copy under
  a ticket of its own.

`--seed` offers what was copied from a folder too, as copying it to `peer:`
would.

A ticket is all another machine needs. It names the content by its hash,
carries the secret that lets its holder ask, and names each machine by its
key, with where that machine can be reached: a relay, as in the examples
here, or an address. The ids are shortened in this page: each is 64
characters, and the secret is 32.

These flags say how the two machines reach each other. They are the
same for `send`, `get`, `cp`, `sync`, `probe` and `seed`:

| Flag | |
| --- | --- |
| `--listen <ADDR>` | The address to listen on. By default every address, at a port the system picks. |
| `--relay <URL>` | Reach machines behind routers through this relay, in place of the public ones. |
| `--no-relay` | Use no relay and no directory. A machine is then reached at an address or not at all, and a ticket carries this machine's own. |
| `--congestion <cubic\|bbr>` | How a connection decides how fast to send. `cubic`, the default, halves its rate at each lost packet. `bbr` holds the rate the link carries whatever is lost: many times faster over a link that loses one packet in a hundred, and somewhat slower than `cubic` on a link that loses none. It is the sender's choice, so give it to the machine that offers. |
| `--key <FILE>` | This machine's key, which is its name to other machines. Also `MUX_KEY`. It is made the first time a command has to do with another machine. |

## `mux seed`, and the flags of `mux get`

`mux seed <PATH>...` is `mux send --ticket <PATH>...` and
`mux cp <PATH>... peer:` under its first name, and `mux get <WHAT> [FOLDER]`
is `mux cp <WHAT> <FOLDER>/`. They are the same code: what one prints,
takes with `--json` and ends with, the other does. `seed` takes `--to`,
`--once` and `--swarm`, and so does `get` with `--seed`. These flags are
theirs alone:

| Flag | |
| --- | --- |
| `seed --advertise <HOST[:PORT]>` | An address to put in the ticket for other machines to dial. Repeatable. |
| `seed --chunk-size <SIZE>` | 4K to 16M. The default is 1M. |
| `get --peer <NODE[@HOST:PORT]>` | Another machine to try, as well as those in a ticket. Repeatable. A ticket can name it too: `…&peer=NODE@HOST:PORT`. |
| `get --at <HOST:PORT>` | Where the machine that gave four words is, when no relay is used to find it. Repeatable. |
| `get --out <FOLDER>` | The folder, as a flag: `get` took it so before. `-o` is short for it. |

## `mux probe`

```console
$ mux probe <PLACE>
```

Says what is at a web address, a file, a folder, a place on another
machine, a place in cloud storage or a ticket, and reads none of it. A web server is asked for the first byte of the file. The machines a
ticket names are asked what it holds, and how much of it each of them has.

```console
$ mux probe https://example.org/big.iso
name     big.iso
kind     file
size     1288490188 bytes (1.20 GiB)
files    1
checked  consistent, if it is copied
parts    read several at once
```

`checked` is how far a copy of the place would be checked. It is `verified`
if a digest of every file is known: one given with `--hash`, or one a web
server sends, which is then listed. `parts` says whether the place can be
read at several points at once, or only in order from its start.

```console
$ mux probe 'mux://450b9c6b…6d2bfc54?secret=24591239…55097e5f&peer=35964d95…f14dd0e7@https://euc1-1.relay.n0.iroh.link./'
name     weights
kind     folder
size     420143104 bytes (400.68 MiB)
files    12
checked  verified, if it is copied
parts    read several at once
swarm    no: it is fetched from the machines the ticket names alone
holder   35964d95  all of it
```

For a ticket, `swarm` says whether the machines that fetch it fetch from
each other too. There is a `holder` line for each machine the ticket names:
`all of it`, how many bytes of it, or `could not be asked` for a machine
that did not answer. If the ticket names web addresses, each has an
`origin` line that says whether a copy would read from it, and if not, why.

## Inspect, manage and mount places

```sh
mux ls gdrive://Projects --max-depth 2
mux du s3://my-bucket/datasets --exclude '*.tmp'
mux df . server: gdrive://
mux tree ./project --max-depth 2 --exclude target/
mux cat s3://my-bucket/site/index.html > index.html
mux link s3://my-bucket/site/film.mp4 --expires 2h
mux hash ./photos --include '*.jpg' --exclude '*'
mux check ./photos gdrive://Archive/Photos
mux mkdir gdrive://Archive/2026 s3://my-bucket/staging
mux touch ./notes.txt s3://my-bucket/staging/marker
mux mv ./draft.txt s3://my-bucket/staging/final.txt
mux rm -r ./scratch --exclude '*.keep' --dry-run
mux rmdir ./empty-dir
mkdir -p ./mnt
mux mount gdrive://Projects ./mnt
mux mount crypt:server:backup// ./mnt --write
```

- `mux ls PLACE` lists kind, bytes and relative path recursively. Accepts
  `--max-depth <N>` and `--include` / `--exclude` / `--exclude-from`. Only
  what does not lie deeper is asked for, so the top of a large bucket is
  there at once.
- `mux du PLACE` prints total bytes, file count and place (plus folder and
  link counts on standard error and with `--json`). Accepts filter flags.
- `mux df PLACE...` prints how many bytes there is room for where a place is,
  how many of them are used, how many are free, and the place, separated by
  tabs. It is in builds after 0.5.0. A folder says it of its disk, and so does
  a machine reached by SSH, if its server is OpenSSH's. Google Drive, Dropbox
  and OneDrive say it of the account, and a WebDAV server of the folder, if it
  does at all. `-` (`null` with `--json`) stands for what a place does not say,
  as for a drive without a limit. A bucket has no end, and `mux du` counts what
  is in it.
- `mux tree PLACE` displays a folder as an indented tree. Accepts
  `--max-depth <N>` and filter flags. With `--json`, emits `entry` events.
- `mux cat FILE` streams one file to standard output. With `--json`,
  decode each chunk of base64 separately and concatenate the bytes.
  A failed read can leave partial output. Check the exit status before
  using it.
- `mux link PLACE` prints a web address at which anyone fetches one thing of a
  bucket or a drive, [with no account there](#links-for-anyone).
- `mux hash PLACE` reads each regular file and prints its SHA-256 and
  path, separated by a tab. Accepts filter flags. On Google Drive,
  `mux hash` reuses Drive's `sha256Checksum` without downloading file bytes,
  and a machine reached by SSH [works it out itself](#digests-over-ssh).
- `mux check LEFT RIGHT` compares paths, types, symbolic link targets and
  file contents. It reads matching-size files on both sides, but not those
  that the place gives a [digest](#digests) of, and ignores timestamps,
  permissions and sync trash. With `--size-only`, `mux check` compares paths, entry kinds
  and file sizes without reading file contents. Accepts filter flags.
  Differences give exit code 1. A comparison stops if the listing is
  incomplete.
- `mux mkdir PLACE...` creates directories (including missing parents) on
  local, SSH and cloud places. A symbolic link to a directory counts as that
  directory.
- `mux rmdir PLACE...` removes empty directories on local, SSH and cloud
  places and stops if a directory still holds files.
- `mux touch PLACE...` creates an empty file if absent or updates the
  modification time of an existing file without truncating its bytes.
- `mux rm PLACE...` removes files or folders on local, SSH and cloud places.
  Removing a folder requires `--recursive` (`-r`). All that lies in it goes:
  also links, but not what they lead to, pipes and sockets, the trash of
  earlier syncs, and documents that exist only in Google Drive. In a drive it
  goes to the drive's bin. Accepts `--dry-run` and filter flags; directories
  holding excluded entries are never removed.
- `mux mv SOURCE... DESTINATION` moves or renames files and folders across
  local, SSH and cloud places. Moves within the same local filesystem, SSH
  server, drive or bucket happen server-side without downloading
  bytes. Moves across different places or with filters copy and verify the
  destination first before removing the source, preserving any symbolic
  links the destination cannot represent. Accepts `--dry-run`, filter
  flags, `--streams`, `--stall-timeout` and `--bwlimit`.
- `mux mount PLACE FOLDER` shows a folder in an existing empty directory
  outside the source. A folder is listed when somebody looks into it, so a
  place is there at once, however much lies in it. Files are read when they
  are needed. Whoever reads a file in order is read ahead of, by up to
  32 MiB, and whoever jumps about in it fetches only what they read. Nothing
  can be changed through it without
  [`--write`](#write-to-a-place-through-a-mount). Press Ctrl-C to unmount.
  Use `--allow-other` only to share with other local users.
  - [What others change](#what-others-change-in-a-mounted-place) is seen
    while the place is mounted.
  - A link that leads out of the place is left out. One that may lead out by
    way of another link is shown, and following it gives `Permission denied`.
  - On Linux, check access to `/dev/fuse` and install `fusermount3` for
    unprivileged mounts.
  - On macOS 27 or later, install macFUSE 5.5 or later and enable its
    FSKit extension in System Settings. Mount inside a private directory
    to keep other users out. FSKit can answer from cache without checking
    who asked. Older macOS versions lack caller IDs and are unsupported.
    The driver refuses mounts there unless you specify `--allow-other`.

These commands read local, SSH and cloud places, and
[encrypted ones](#encrypted-places) in any of these. A web address can stand
for a file. Fetch a ticket first with `mux get`.

### Links for anyone

`mux link` is in builds after 0.5.0. It copies nothing: the address leads to
what is in the bucket or the drive, and a browser, `curl` or `mux cp` fetches
it from there. Whoever has the address can read that one thing, and pass the
address on.

```console
$ mux link s3://my-bucket/site/film.mp4 --expires 2h
https://my-bucket.s3.eu-west-1.amazonaws.com/site/film.mp4?X-Amz-Algorithm=…
until    2026-12-23T18:04:11Z
```

| Place | What the address is | When it ends |
|---|---|---|
| `s3://`, `gs://` | One object, signed on this machine with your key | After `--expires`, or a day. A week is the most |
| `az://` | One blob, to read and nothing else, signed on this machine with the key of the account | After `--expires`, or a day |
| `gdrive://` | A file or a folder, opened to anyone who has the link | When you take it back |
| `dropbox://` | A file or a folder, by a link that shows it to anyone | When you take it back, or after `--expires`, which needs a paid plan |
| `onedrive://` | A file or a folder, by a link that shows it to anyone | When you take it back, or after `--expires`, if the account allows that |

- `mux link --remove PLACE` takes the links back that a drive gave to anyone.
  Links for named people or for a company stay.
- An address of a bucket cannot be taken back. It ends by itself, or when the
  object or the key that signed it is gone. One that was signed with a
  temporary key ends no later than that key.
- mux signs nothing in a bucket of S3 that is kept in one zone.
- Google Cloud Storage takes signatures of a service account only. Name the
  file with its key in `GOOGLE_APPLICATION_CREDENTIALS`.
- A shared access token for Azure signs nothing, since the address would hold
  the token itself. Set `AZURE_STORAGE_KEY` or
  `AZURE_STORAGE_CONNECTION_STRING`.
- A place that is not in a bucket or a drive is given away with
  [`mux send`](#the-short-way-mux-send-and-mux-get) or shown with
  [`mux serve`](#mux-serve). What is [encrypted](#encrypted-places) has no
  link: whoever opened it could not read it.

### Write to a place through a mount

With `--write`, in builds after 0.5.0, any program can save, move and remove
files and folders in the mount as in a folder of this machine:

```sh
mux mount ./archive ./mnt --write
mux mount s3://my-bucket/shared ./mnt --write
mux mount crypt:server:backup// ./mnt --write
```

The place can be a folder on this machine, one reached by SSH, a bucket, a
drive, a WebDAV server, or any of them [encrypted](#encrypted-places).

- **A file is saved when it is closed**, and replaced whole or not at all.
  Until then what is written is in a file of this machine: beside the target
  if the place is a folder here, and else in the folder that `MUX_STAGING`
  names. That needs room for it. A file that is opened and changed in the
  middle is fetched first.
- **Closing a file waits until the place has it**, and so does `fsync`. If it
  could not be saved, both say so. Many programs do not listen when they
  close a file, so mux says it too.
- **What could not be saved is not lost.** Mux tries once more, and then says
  where on this machine it has put the file. What was in the place before is
  still there.
- **Ctrl-C waits** for what is being saved, and for programs that still have a
  file open that they wrote to. A second one ends mux at once, and it says
  where it put what was not saved.
- **The mount has the room of the place**, as `mux df` says it, so that `df` and
  programs that look for room before they write see what there is. It can be
  ten seconds old. A place that does not say, such as a bucket, seems to have a
  pebibyte free.
- A folder here or over SSH keeps the mode and the time that a file is given.
  Buckets and most drives do not. Links and owners cannot be made or changed
  through a mount.
- A name with `:` or `\` in it, or one that ends in `.mux-part`, is refused:
  not every system can have the first two, and the third is what mux calls a
  file that is not whole yet.

### What others change in a mounted place

In builds after 0.5.0, a folder is listed again when somebody looks into it
and the listing is older than a second, or than ten times what it took to
make. Whoever looks waits for that if it is quick for its age: if it takes a
thousandth of it, as 40 ms are of 40 seconds. Otherwise they see what there
was, and the next one sees what there is. So a folder on this machine is
always shown as it is, and a program that goes through a place far away again
and again is not held up.

- A file that somebody has replaced is read as it is now by whoever opens it.
  Whoever is in the middle of the old one gets an error (`Stale file
  handle`), and never half of one and half of the other. Files here and over
  SSH can be written to where they are: whoever reads one that grew goes on.
- If the place cannot be reached, what is known of it is still shown. Mux
  says so, and asks again.
- Repositories on Hugging Face and images in a registry are listed once, as a
  whole, and are shown as they were then.
- If somebody else has given a file another size, a program that wants to
  change a part of it may get an error the first time, and what is there now
  after that.

## `mux serve`

```console
$ mux serve ./photos
Serving ./photos at http://127.0.0.1:8080/ read-only. Press Ctrl-C to stop.
```

`mux serve PLACE` shows a file or a folder over HTTP until Ctrl-C, in builds
after 0.5.0. The place is any that `mux ls` reads: on this machine, on one
reached by SSH, in a bucket, in a drive, on the Hugging Face Hub.

```sh
mux serve gdrive://Films
mux serve server:/srv/site --exclude '*.key'
MUX_SERVE_LOGIN=ann:secret mux serve ./photos --address :8080
mux serve ./inbox --write
```

- **A browser** shows each folder as a page of links, or as its own
  `index.html` if it has one. Films can be skipped through.
- **A program that fetches files** gets parts of them, carries on with one
  that was cut off, and is told whether what it holds is still right.
  Where the place gives a SHA-256, it is sent along, and `mux get` of the
  address says `verified`.
- **A file manager** opens the same address as a WebDAV folder. In the Finder
  that is Go, Connect to Server. With `MUX_WEBDAV_ENDPOINT` set to it, mux
  reads the whole folder as [`webdav://`](#webdav).
- Nothing can be changed through it, unless you pass `--write`.

| Flag | |
| --- | --- |
| `--address <ADDRESS>` | Where to answer: a port, an address of this machine, or both. The default is `8080`, which only this machine reaches. `:8080` is reached from any. `0` takes a port that is free. |
| `--write` | Let clients save, move, copy and remove files and folders too: see below. |
| `-L`, `--copy-links` | Follow symbolic links on local and SSH sources. |
| `--include`, `--exclude`, `--exclude-from` | Show only some of a folder: see [Filter a folder](#filter-a-folder). What is left out cannot be fetched either. |

**Who can read it.** Without `--address`, only this machine, and a web page
from elsewhere cannot make your browser read it. With `--address :8080`, any
machine that reaches this one. Set `MUX_SERVE_LOGIN` to `name:password` to let
in only those who know both. They travel in the clear, as the files do: on a
network you do not trust, put a server that speaks TLS in front, such as
Caddy or nginx.

**What is shown is what is there.** The place is listed again when someone
asks and the listing is older than a second, or than ten times what it took
to make. A file that has changed since is looked up again before it is sent.
A link inside the folder is followed. One that leads out of it is not there,
and WebDAV leaves out a link to a folder, because a program that goes through
all folders could go round for ever.

### Write to a place through it

With `--write` a client can also save files, make folders, and move, copy and
remove them, by WebDAV or with plain `PUT` and `DELETE`:

```sh
mux serve ./inbox --write
curl -T report.pdf http://127.0.0.1:8080/
mux serve s3://my-bucket/shared --write
mux serve crypt:server:backup// --write
```

The place can be a folder on this machine, one reached by SSH, a bucket, a
drive, a WebDAV server, or any of them [encrypted](#encrypted-places). So a
program that speaks nothing but WebDAV can keep its files in any of them.

- **A file is replaced whole or not at all.** It gets its name once all of it
  has arrived. If the client hangs up, what was there stays as it is. Until
  then the file is in the folder it goes to, or on its way to another place,
  in the folder that `MUX_STAGING` names. That needs room for it.
- **Everyone sees a change at once**, without the place being listed again.
- **Clients do not write over each other.** They can lock a file or a folder
  for themselves, as WebDAV has it, or save it only if it is still the
  version they read. Locks are forgotten when the server ends.
- A file keeps the time that a client gives it in `X-OC-Mtime`, as rclone and
  Nextcloud's programs do, where the place can say it again later. A bucket
  and a WebDAV server cannot.
- A client that asks how much room there is, as the Finder does, is told what
  `mux df` says of the place.
- What is saved at a link is saved in the file it leads to, if that is in the
  folder. Removing or moving a link leaves that file alone.
- Not every client can do all that it would like. Properties that it makes up
  are not kept, and a lock is for one client and not for several.

`--write` lets anyone change the place who can read it, so with an address
that other machines reach it needs `MUX_SERVE_LOGIN`. It does not go with a
filter or with `--copy-links`: a client could save what it would not see
then, or write to somewhere else.

## `mux sync`

```console
$ mux sync <SOURCE> <DESTINATION>
```

Makes the destination hold what the source holds, and reads from the source
only what the destination lacks or has in another version. The source is a
ticket, web address, file, folder, or a place on another machine or in cloud
storage. The destination may be a local, SSH or cloud path.
`mux sync ./a ./b` makes `./b` match `./a`,
where `mux cp ./a ./b/` puts a copy of `a` inside `b`.

```console
$ mux sync ./weights /mnt/backup/weights --delete
remove	old-notes.txt
add	run-7/config.json
replace	run-7/model.bin
```

On the sending machine, run `mux cp ./photos peer:` and keep it running.
On the receiving machine, use the ticket it prints.

```sh
mux sync "$TICKET" ./backup/photos --dry-run
mux sync "$TICKET" ./backup/photos
```

The ticket identifies one snapshot. To pull later edits, offer the updated
folder and sync its new ticket to the same destination. Mux compares the
verified manifest with the destination, then fetches the missing chunks of
selected files from peers and any available web origins. It checks chunks
recovered from an interrupted transfer or a previous version against the
same manifest, including chunks shifted by an insertion. Add `--delete`
to remove paths absent from the snapshot.

Standard output has one line for each path where there was something to do,
with a tab between the step and the path. `.` is the destination itself.

| Step | Meaning |
| --- | --- |
| `add` | The destination had nothing there. |
| `replace` | The destination had something else there. |
| `touch` | It held the same, with other permissions or another time. |
| `remove` | The source has nothing there. Only with `--delete`. |
| `move` | The destination had the file under [another path](#files-that-were-moved), which the line ends with: `from` and that path. Only with `--delete`. |
| `blocked` | The destination has a folder where the source has a file or a link. Without `--delete` nothing is removed, so it is left as it is, and the command ends with 1. |

| Option | Meaning |
| --- | --- |
| `--dry-run` | Say what would be done, and do none of it. |
| `--checksum`, `-c` | Compare matching-size files by content digest instead of size and modification time (for a ticket, by its chunk digests). Where cloud storage gives a [digest](#digests), or a machine reached by SSH works it out, files are not downloaded for that. With `--two-way`, forces re-hashing cloud files instead of reusing cached validators. Conflicts with `--size-only`. |
| `--size-only` | Compare files by size alone, ignoring modification times (one-way only). Conflicts with `--checksum`. |
| `--update`, `-u` | Skip files where the destination is strictly newer than the source (one-way only). |
| `--ignore-existing` | Skip files that already exist at the destination (one-way only). |
| `--two-way` | Merge files in two existing folders. Add `--delete` to propagate removals. |
| `--watch` | Keep a local file or folder synced to a separate destination until Ctrl-C. One-way only; conflicts with `--dry-run`. |
| `--rescan <SECONDS>` | With `--watch`, run another full scan after this many seconds without a pass. The default is 60. |
| `--conflict <POLICY>` | How `--two-way` handles conflicts: `stop`, `newer`, `older`, `larger`, `smaller`, `left`, `right` or `keep-both`. The default is `stop`. |
| `--delete` | Take away what the destination has and the source has not. With `--two-way`, remove an unchanged copy whose counterpart was deleted since the last sync. Without it nothing is ever removed. |
| `--include`, `--exclude`, `--include-from`, `--exclude-from`, `--files-from`, `--min-size`, `--max-size`, `--min-age`, `--max-age` | [Filter both listings](#filter-a-folder) before comparing them. |
| `--delete-excluded` | With `--delete`, also remove excluded entries at the destination. |
| `--force` | Go on though more than half of what the destination has would be removed. |
| `--no-trash` | Keep nothing of what is replaced or removed. |
| `--backup-dir <DIR>` | Save replaced or removed files under their relative paths in this directory instead of `.mux-trash`. Use a separate directory outside both sync paths on the destination host or in its bucket. Reusing a path can replace an earlier backup. Conflicts with `--no-trash` and `--two-way`. |
| `--suffix <EXT>` | Append this suffix (for example `.bak`) to each backed-up filename inside `--backup-dir` or `.mux-trash`. Conflicts with `--no-trash` and `--two-way`. |
| `--copy-links`, `-L` | Follow symbolic links on local and SSH sources and sync their targets (one-way only). |
| `--preserve hard-links` | [Keep hard links](#keep-hard-links) and repair changed groups in a one-way sync to a local Unix folder. |
| `--preserve xattrs` | [Keep user attributes](#keep-user-attributes) in a one-way sync, including changes to attributes alone. |
| `--preserve owner` | [Keep owners and groups](#keep-owners-and-groups) in a one-way sync, including ownership-only changes. |
| `--preserve acls` | [Keep access control lists](#keep-access-control-lists) in a one-way sync, including ACL-only changes. |
| `--streams`, `--stall-timeout`, `--bwlimit` | As for `cp`. |
| `--listen`, `--relay`, `--no-relay`, `--congestion` | How to reach the peers of a ticket, as for `cp`. |
| `--json` | Write for a program: a `step` line for each step, the lines of the copy, and a `synced` line at the end, or `sync_plan` with `--dry-run`. |

### Files that were moved

```console
$ mux sync ./photos server:/srv/photos --delete
remove	2025
add	old
move	old/film.mov	from 2025/film.mov
```

A file that got another name or another folder in the source is moved at the
destination, in builds after 0.5.0. It is not sent again and not counted as
removed, and nothing of it goes to the trash. There is nothing to ask for,
but with `--delete` only: without it nothing is taken from where it is.

Two files are taken for one that was moved if they have the same size, the same
time and the same bytes. The bytes are compared by their digests, which are
worked out where the file is. A file on this machine is read, a machine reached
by SSH [is asked](#digests-over-ssh), and a bucket or a drive
[says it](#digests). No file of more than 1 MiB is fetched to find out. One is
sent again if

- the machine allows only SFTP, or the store does not say a digest. WebDAV and
  Azure never do, and S3 says nothing useful of an object that was sent in
  [parts of an unusual size](#digests).
- the destination keeps no times, as [WebDAV](#webdav), or is
  [encrypted](#encrypted-places).
- it shares its bytes with another name, and hard links are kept.

With `--two-way --delete` it is known what every file holds, and what was moved
in one folder is moved in the other.

### Keep a destination in sync

```sh
mux sync ./photos ./backup/photos --watch
mux sync ./site server:/srv/site --watch --rescan 300 --exclude '*.tmp'
```

Mux starts listening for filesystem changes before the first sync. It
waits for 250 ms of quiet after an edit, or at most two seconds during a
continuous burst. Only one sync runs at a time. Edits during a pass
queue another pass. A periodic scan catches missed notifications and
changes outside the watched tree, including targets of `--copy-links`.

The source must be local. The destination can be local, SSH or cloud
storage. Neither local path may contain the other. Watch mode compares
matching-size files by checksum so a quick edit in the same second is
detected. This can read remote file contents on every pass. Explicit
`--size-only`, `--update` and `--ignore-existing` rules still apply.

Add `--delete` to propagate removals. Each pass checks the usual deletion
limits and backup rules. A failed sync or a missing source stops the watch;
correct the problem and rerun the command. Ctrl-C finishes the current
pass before exiting. With `--json`, each successful pass ends in a `synced`
line, including scans that found nothing to change.

### Sync to cloud storage

```sh
mux sync ./site s3://my-bucket/site --dry-run
mux sync ./site s3://my-bucket/site
mux sync gdrive://Projects ./projects
mux sync ./projects gdrive://Projects
```

Each invocation updates the exact destination in one direction. Use
`s3://`, `gs://`, `az://`, `gdrive://`, `dropbox://`, `onedrive://` or
`webdav://` on either side. A trailing slash still names the exact folder. The source and destination must be separate.
A ticket can supply a cloud sync. A cloud sync stops on links, ambiguous
destinations and file versus folder conflicts.

Mux compares file sizes and the times saved on upload, to the millisecond
on Google Drive, the second on Dropbox and OneDrive, and the nanosecond for
bucket metadata. [WebDAV](#webdav) uses
content instead of upload times. Two empty files match.
Buckets cannot keep empty directories. By default, the provider must
allow copying old files into `.mux-trash`. Mux removes destination-only
files only after the new transfers succeed and only with `--delete`.
A drive also moves removed items to its bin. With `--no-trash`, removal is
permanent on Google Drive. Use a dry run before requesting deletions.

### Two-way sync

```sh
mux sync ./projects gdrive://Projects --two-way --dry-run
mux sync ./projects gdrive://Projects --two-way
mux sync ./projects gdrive://Projects --two-way --delete --conflict keep-both
```

Use two existing local, SSH or cloud folders. Use local paths for
two folders on the same SSH server. Mux compares every file on both
sides by SHA-256, including during a dry run. For Google Drive, mux
reuses Drive's `sha256Checksum` without downloading file bytes. For
S3, Google Cloud Storage, Azure, Dropbox and OneDrive, mux caches each object's
version alongside the last common hash so subsequent syncs skip downloading
unchanged objects; pass `--checksum` to force re-hashing cloud objects
from scratch. Mux reads files selected for replacement or
removal again before each direction to check for late edits. A new file
is copied to the other folder. An edit replaces the other copy only when
it still matches the last successful sync.

Without `--delete`, missing files are restored from the other folder and
nothing is ever removed. With `--delete`, removing a file that was
present at the last sync removes the unchanged copy on the other side
(into `.mux-trash` unless `--no-trash`). Deleting more than half of the
files in either folder stops before either folder changes unless
`--force` is given. Deleting a file while the other side edited it is a
conflict.

By default (`--conflict stop`), differing copies on the first run,
conflicting edits and delete-vs-edit conflicts stop both directions
before writing. Choose another `--conflict <POLICY>` to resolve them
automatically:

| Policy | How conflicts are resolved |
| --- | --- |
| `stop` | Default. Stop before changing either folder. |
| `newer`, `older` | Keep the newer or older file by modification time. Stop on equal or missing times; preserve the edited file on delete-vs-edit. |
| `larger`, `smaller` | Keep the larger or smaller file in bytes. Stop on equal sizes; preserve the edited file on delete-vs-edit. |
| `left`, `right` | Let the first or second folder win, including propagating its deletion on delete-vs-edit. |
| `keep-both` | Keep the newer copy (tie-broken deterministically by digest) at the original path and save the other copy on both sides as `<name>.conflict-<hash8><ext>`. Preserve the edited file on delete-vs-edit. |

Two-way mode rejects `--delete-excluded`, links, overlapping roots and
ambiguous names. Keep both folders idle while syncing. Each direction
has its own report. If the second fails, the first may already have
copied files. Run the command again.

Mux saves only the common file hashes and relative paths locally under
`MUX_STAGING/pairs` or in the user's mux staging cache. Keep that folder
private and outside both roots. Each account of a drive has its own comparison.
Swapping the arguments keeps the same comparison. A dry run or failed
sync leaves the last comparison unchanged.

### What keeps a sync from losing files

- **Nothing is removed unless it is asked for.** Without `--delete`, what
  only the destination has is left alone.
- **What is replaced or removed goes to a trash folder first:**
  `.mux-trash` inside the destination, with a folder for each sync, and
  each thing under the path it had. A file that is being replaced stays
  where it is until the new one is whole. The trash is never synced or
  removed by `mux`. Delete it when it is not wanted, or pass `--no-trash`.
- **A sync that would remove more than half of what the destination has
  stops** before it changes anything, and says so. That is what a sync
  from a folder that is empty by mistake looks like. `--force` goes on. A
  file that is [moved](#files-that-were-moved) is not removed.
- **A file has its final name only when it is whole,** as with `cp`.
- **A sync that is interrupted is run again.** It looks at the two places
  as they are and does what is left.

### What counts as the same

For a local destination, two files match if they have the same size and were
last changed in the same second. This is the check `rsync` makes by
default. Parts of a second are not compared, because file systems keep them
to different lengths. A source that gives no time for a file, as some web
servers do, is replaced every time.

What a system cannot keep is not compared. On Windows that is a file's
permissions beyond whether it may be written, and a folder's permissions
and time.

A file is synced with a file and a folder with a folder. Name the destination
directly if its final path component is a symbolic link. Mux reserves the
root-level name `.mux-trash` in every letter case and requires a real
directory when it stores trash. The per-path rules are covered by the
[mirror proofs](../proofs/README.md).

## `mux login` and `mux logout`

```console
$ mux login gdrive
Allow mux to use Google Drive in your browser:

  https://accounts.google.com/o/oauth2/v2/auth?client_id=…

Signed in to Google Drive. Try `mux ls gdrive://`, and `mux logout gdrive` to undo it.
```

`mux login gdrive`, `mux login dropbox` and `mux login onedrive` open the
page of that drive in your browser, wait for you to allow mux, and from
then on `gdrive://`, `dropbox://` or `onedrive://` works, also from a
scheduled job. With `--read-only` mux asks for no more than to read.

On a machine with no browser, open the page on any other, and paste the
address the browser ends at back into the terminal. The page there does not
load: the address is all that is needed.

A drive wants to know which program is asking, and mux has no entry of its
own there yet. You make one once, for free.

**Google Drive**

1. Make a project at `https://console.cloud.google.com`, and turn on the
   Google Drive API in it.
2. Under "Google Auth Platform", fill in a name and your address, choose
   "External", and press "Publish app". Left in testing, a sign-in ends
   after seven days.
3. Under "Clients", create one of type "Desktop app", and set its two
   values: `MUX_GDRIVE_CLIENT_ID` and `MUX_GDRIVE_CLIENT_SECRET`. They are
   needed for `mux login` only.

Google warns that it has not reviewed the program, which is yours: go on
under "Advanced".

**Dropbox**

1. At `https://www.dropbox.com/developers/apps`, create an app with "Scoped
   access". With "Full Dropbox" `dropbox://` is all of your Dropbox, and
   with "App folder" it is the folder of the app.
2. Under "Settings", add the redirect URI `http://localhost:53682/`, as it
   is written here. An app you made for rclone has it already.
3. Under "Permissions", choose `files.metadata.read`,
   `files.metadata.write`, `files.content.read`, `files.content.write`,
   `sharing.read` and `sharing.write`, and press "Submit".
4. Set `MUX_DROPBOX_CLIENT_ID` to the "App key". There is no secret to set.

**OneDrive**

1. At `https://portal.azure.com`, under "App registrations", register an
   application for "Accounts in any organizational directory and personal
   Microsoft accounts".
2. Give it the redirect URI `http://localhost`, as a "Public client/native".
3. Set `MUX_ONEDRIVE_CLIENT_ID` to the "Application (client) ID". There is
   no secret to set.

What is kept is in `logins.json`, beside the key of this machine, which no
other user can read. `MUX_LOGINS` names another file. A token in the
environment goes before it. `mux logout gdrive` takes the permission back at
Google and forgets it here. `mux logout dropbox` and `mux logout onedrive`
forget it here: to take it back there too, remove mux from the programs you
have allowed in the settings of your account.

## `mux id` and `mux protocols`

`mux id` prints this machine's node id, which is what `--to` takes on
another machine. The key is made if there is none yet. In builds after
0.5.0, `mux id --json` writes one `id` event with the public ID in `node`.

`mux protocols` lists the kinds of place this build can read and write. A
build made without the web, without SSH or without cloud storage lists
fewer. In builds after 0.5.0, `mux protocols --json` writes one `protocol`
event per row in the same order. Its `reads` and `writes` fields are
booleans. Listing protocols never creates a node key.

```console
$ mux protocols
SCHEME    READ  WRITE  PLACE
file      yes   yes    a file or folder on this machine; a path with no scheme means the same
http      yes   yes    a file at a web address, sent in the clear
https     yes   yes    a file at a web address
hf        yes   no     a model, dataset or Space on the Hugging Face Hub
oci       yes   no     an image or an artifact in a container registry
mux       yes   no     content held by other machines, named by a ticket
peer      no    yes    this machine, serving what it is given to other machines
ssh       yes   yes    a file or a folder on a machine reached by SSH, written `host:path`
s3        yes   yes    an object or a folder in Amazon S3, or in a store that speaks as it does
gs        yes   yes    an object or a folder in Google Cloud Storage
az        yes   yes    a blob or a folder in Azure Blob Storage
gdrive    yes   yes    a file or a folder in Google Drive
dropbox   yes   yes    a file or a folder in Dropbox
onedrive  yes   yes    a file or a folder in OneDrive
webdav    yes   yes    a file or a collection on a WebDAV server
crypt     yes   yes    a folder that is encrypted, here, over SSH or in cloud storage
```

Every command takes `--json` and `--key`, and these:

| Flag | |
| --- | --- |
| `-v`, `--verbose` | Say more on standard error of what is done. `-vv` says more still. |
| `-h`, `--help` | Say what the command takes, and do nothing else. `mux help <COMMAND>` says the same. |
| `-V`, `--version` | Print the version of mux, and do nothing else. |

## For a program

With `--json`, a command writes one JSON object on each line of standard
output and nothing else there. Every line has `v`, the version of the shape
of the lines, which is 1, and `event`. A later version of mux may add
fields to a line without changing `v`. It will change `v` before it takes a
field away or changes what one means.

| `event` | When | Fields |
| --- | --- | --- |
| `excluded` | A filter omitted a file or directory. | `place` being listed and the relative `path` |
| `start` | A copy begins. | `source` and `destination` as they were typed, `bytes` and `files` to copy |
| `progress` | From time to time, and when all of it is there. | `bytes` at the destination, `of` how many |
| `file` | A file is whole and has just been given its final name: it can be opened as the line is read. Small files are made to last several at a time, so their lines can come in groups. Each file that is copied gets one line: a file with no bytes as the copy begins. A file that was there already and is kept gets none. | `path` |
| `done` | A copy is finished. | `path`, `bytes`, `checked`, `fetched`, `kept` from an earlier copy and, if any, `skipped_links` the destination could not represent, `skipped_owners` and `skipped_acls` counting paths where ownership or ACLs were not applied |
| `plan` | In place of all the above, with `--dry-run`. | `source`, `destination`, `path`, `bytes`, `files`, `checked` |
| `probe` | The answer of `mux probe`. | `place`, `name`, `kind`, `bytes`, `files`, optional `hard_links` (additional names), `xattrs` (user attribute count), `owners` (paths with ownership records) and `acls` (paths with explicit ACLs), `checked`, `parts`, and `digests`, a list of `path` and `digest`. For a ticket also `swarm`, whether its holders fetch from each other; `holders`, a list of `node` and `bytes`: how much of it that machine has, or `null` if it could not be asked; and `origins`, a list of `address` and `unused`: why a copy would not read from that web address, or `null` if it would |
| `offer` | A path is offered to other machines: by `send`, by `cp` to `peer:`, by `seed`, or after a copy with `--seed`. | `ticket`, `name`, `bytes`, `files`, and `code`, the four words, if the offer has them |
| `sent` | What was offered to one machine has arrived there whole, and the command ends. | `bytes` uploaded, `machines` |
| `step` | One thing a sync does, or would do with `--dry-run`. | `step` and `path`, as on standard output without `--json`, and `from` where a file is moved |
| `synced` | A sync is finished. | `source`, `destination`, how many paths got each step (`add`, `replace`, `move`, `touch`, `remove`, `keep`, `blocked`), `bytes` in files added or replaced, `fetched` bytes read from suppliers, `kept` bytes reused in those files, `trash` holding replacements and deletions (or `null`), and optional `skipped_owners` and `skipped_acls` counting paths where ownership or ACLs were not applied |
| `sync_plan` | In place of `synced`, with `--dry-run`. | `source`, `destination`, how many paths would get each step (`add`, `replace`, `move`, `touch`, `remove`, `keep`, `blocked`), `bytes` in files to add or replace, and `stopped` with the reason a safety check would halt the sync or null |
| `entry` | An item listed by `mux ls` or `mux tree`. | `path`, `kind`, `bytes` |
| `size` | The totals computed by `mux du`. | `place`, `bytes`, `files`, `folders`, `links` |
| `room` | How much room a place has, from `mux df`. | `place`, and in bytes or `null`: `total`, `used` and `free`, which is what you may still write |
| `link` | An address for anyone, from `mux link`. | `place`, `url`, and `until`, when it ends, or `null` if it lasts until it is taken back |
| `unlinked` | `mux link --remove` took the links to it back. | `place` |
| `created` | A directory created by `mux mkdir`. | `place` |
| `touched` | A file created or timestamp-updated by `mux touch`. | `place` |
| `removed` | A path removed (or planned) by `mux rm` or `mux rmdir`. | `path`, `dry_run` |
| `moved` | A path moved (or planned) by `mux mv`. | `source`, `destination`, `dry_run` |
| `data` | A piece of a file from `mux cat` or a copy to standard output. | `base64` |
| `hash` | A digest from `mux hash`. | `path`, `digest` |
| `comparison` | A path compared by `mux check`. | `path`, `equal` |
| `mounted` | The filesystem is ready. | `place`, `path`, `read_only`, `allow_other` |
| `serving` | `mux serve` answers from now on. | `place`, `url`, `login`: whether a name and a password are asked for, `open`: whether other machines may reach it, and `write`: whether clients may change it |
| `protocol` | One row from `mux protocols`. | `scheme`, `reads`, `writes`, `about` |
| `id` | The public node ID of this machine. | `node` |
| `sign_in` | `mux login` waits for someone to open a page. | `drive`, `page` |
| `signed_in` | mux was let into the drive. | `drive` |
| `signed_out` | `mux logout` forgot the drive. | `drive`, `everywhere`: whether the drive took the permission back too |
| `error` | The command failed. It is the last line. | `code`, the exit code; `kind`, the same in a word; `message`; `hint`, or `null` |

`checked` is `verified`, `consistent` or `already there`, as on standard
output without `--json`. The words for `kind` are `failed`, `usage`,
`absent`, `unreachable`, `changed`, `corrupt` and `refused`, in the order
of the exit codes from 1.

```console
$ mux cp --json https://example.org/a.bin ./out/
{"v":1,"event":"start","source":"https://example.org/a.bin","destination":"./out/","bytes":1100000,"files":1}
{"v":1,"event":"progress","bytes":1100000,"of":1100000}
{"v":1,"event":"file","path":"./out/a.bin"}
{"v":1,"event":"done","path":"./out/a.bin","bytes":1100000,"checked":"consistent","fetched":1100000,"kept":0}
```

A person's error message is still written to standard error.

## Exit codes

They are the same for every command and do not change between versions.

| Code | Meaning | Worth running again |
| ---: | --- | --- |
| 0 | Done. | |
| 1 | It failed for a reason not listed below. | |
| 2 | The command line is wrong, or names a place that cannot be used. | No. |
| 3 | Nothing is at the source, or no machine answers to the four words. | No. |
| 4 | The source could not be reached, or stopped sending. | Yes: it carries on with what it stored. |
| 5 | The source changed while it was being read. | Yes: it copies the source as it is now. |
| 6 | What arrived is not what was asked for: it does not have the digest given. | No. |
| 7 | The machine that offers the source does not let this one fetch it: the ticket is for machines named with `--to`, or was for the first to ask. | No, until whoever offers it lets this machine in. |

An error is one line on standard error beginning `error:`. Where there is
something to do about it, a line beginning `hint:` follows.

2 is for a command that asks for what `mux` does not do, however often it
is run: too few places, a place that is not one, two places that cannot be
copied between, a flag that is not for that kind of place, a folder copied
into itself, a new name for what a ticket names. The command has to be
written another way. A command refused like this copies nothing, opens no
socket and makes no key.

A sync that stops because of what it found ends with 1: a folder in the
way, more than half of the destination to remove, a file where a folder
is. The message says which flag goes on, if that is what is meant.
