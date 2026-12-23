# Changelog

What changed for someone who uses `mux`, release by release. The newest is
first. Each line names the pull request that made the change.

## Unreleased

- Leave holes where a file has only zeros. An image of a disk of 4 GiB with 16
  MiB of data in it takes 16 MiB after a copy instead of 4 GiB, and 1 second
  instead of 4.9. From another machine it takes 0.2 seconds instead of 20,
  since the zeros are not fetched (#275).
- Give a file in a bucket or a drive to anyone with `mux link`. It prints a web
  address that needs no account: signed for a time you choose in S3, Google
  Cloud Storage and Azure, and a link in Google Drive, Dropbox and OneDrive,
  which `--remove` takes back (#271).
- Say how much room a place has and how much of it is free with `mux df`: the
  disk of a folder here or on a machine reached by SSH, Google Drive, Dropbox,
  OneDrive, and WebDAV servers that say it (#269). A mount and `mux serve
  --write` say it too, so `df` and the Finder show how much is free (#273).
- Compare large files with a bucket in S3 without fetching them. The tag of an
  object that was sent in parts is worked out from the file that is here, so
  `mux check`, `--checksum` and moves by `mux sync --delete` need no download:
  1 GiB takes 1.3 seconds instead of 13.5 (#267).
- Save, remove and move many files at a time over SSH, in buckets and in
  drives. A sync that takes away 300 files on a machine 20 ms away takes 1.7
  seconds instead of 94, and 1.9 instead of 41 in a bucket. `mux rm -r` takes
  1.3 seconds instead of 17 there, and 0.9 instead of 17 in a bucket, and `mux
  mv` of the folder in the bucket 0.9 instead of 24 (#264).
- Remove all of a folder with `mux rm -r`. It stopped halfway if there was a
  pipe, a link that leads out of the folder, an unfinished copy or the trash of
  an earlier sync in it, and over SSH at any link. In Google Drive, what `mux
  rm` removes and what `mux mv` replaces goes to the bin. It was deleted for
  good (#263).
- Sync over SSH to a folder below a link, such as `/tmp` on a Mac. The first
  sync worked, and the next one that replaced or removed something failed with
  "SSH trash path is not a directory" (#261).
- Move what was moved with `mux sync --delete`: a file that is in another
  folder or has another name now is moved at the destination, and not sent
  again and removed there. A renamed folder with a file of 256 MiB and 300
  small ones on a machine 20 ms away took 127 seconds, and takes 3; so it does
  in a bucket, where it took 47. A sync in both directions does the same for what
  was moved on either side (#259).
- Compare many files at a time: `mux check`, `mux hash`, `--checksum` and a
  sync no longer wait for one file before they look at the next. Checking 300
  small files on a machine 20 ms away takes 2.4 seconds instead of 16, and
  seeing that 300 files are in a bucket already takes 0.4 seconds instead of 8.
  5,000 small files on this machine are checked in 0.1 seconds instead of 0.8
  (#257).
- Compare files over SSH without fetching them: `mux hash`, `mux check` and
  `--checksum` ask the other machine for the digest of a file. 256 MiB on a
  machine 20 ms away take 1.3 seconds instead of 13. A machine that allows only
  SFTP is read as before (#255).
- See a place at once with `mux mount`, however much lies in it: a folder is
  listed when somebody looks into it. 1,110 folders on a server 20 ms away
  are mounted in 0.06 seconds instead of 1.6. What others change in the place
  is seen while it is mounted, and a mount goes on when the place cannot be
  reached for a while. A link that leads out of the mount no longer keeps the
  rest from being mounted (#253).
- List Google Drive, OneDrive, Dropbox and WebDAV many folders at a time, as
  SSH is listed. A copy or a sync of a place with many folders begins sooner:
  1,110 folders on a server 20 ms away took 31 seconds to list, and take 2
  (#249).
- Look only as deep as `--max-depth` says with `mux ls` and `mux tree`. The
  top of a bucket, a drive or a machine is shown at once, however much lies
  below it: all of the place was listed first (#251).
- Read large files through `mux mount` nearly as fast as `mux cp` copies
  them: whoever reads a file in order is read ahead of. 256 MiB from a bucket
  with a round trip of 20 ms take 1.1 seconds (#247).
- Write to a place through `mux mount --write`: any program can save, move and
  remove files in a folder here, over SSH, in a bucket, in a drive or in an
  encrypted folder as if it were on this machine. A file is saved whole when
  it is closed, whoever closes it hears if that failed, and what could not be
  saved is kept on this machine (#245).
- Write to a place through `mux serve --write`: a file manager, rclone or
  `curl` can save, move, copy and remove files in a folder here, over SSH, in
  a bucket, in a drive or in an encrypted folder. A file is replaced whole or
  not at all, everyone sees a change at once, and WebDAV locks keep clients
  from writing over each other. With an address that other machines reach it
  needs a password (#241).
- Move a file onto another one on a WebDAV server with `mux mv`, which
  replaces it as it does everywhere else (#241).
- Move and remove the folders that were made in a bucket. `mux rm -r` and
  `mux mv` said that nothing was at `s3://bucket/dir` after `mux mkdir` had
  made it, and left such folders behind when files lay beside them (#242).
- Send files to S3 and Google Cloud Storage while they arrive. They are no
  longer made whole on this machine first, so a copy needs no room on its
  disk: from one 40 MB/s link to another it takes 3.8 seconds for 128 MiB
  instead of 6.9, and a folder of small files goes twice as fast. A copy that
  was cut off sends the parts of a large file that are missing. The parts
  that were sent wait in the bucket until then (#236).
- Send files over a slow link. An upload is given up only when nothing moves
  any more, and no longer because it takes a while: a copy to `webdav://` or
  to a web address had 30 seconds in all, and one to a bucket failed on an
  uplink below about 9 Mbit/s (#235).
- Go on when a bucket answers that it is busy or has met with a fault, or
  hangs up. What it did not take is sent again, up to five times. One such
  answer ended a copy of any size before (#233).
- Encrypt a folder wherever it is kept with `crypt:PLACE`: here, over SSH, in
  a bucket or in a drive. Neither what the files hold nor what they are
  called can be read there. `cp`, `sync`, `ls`, `mount`, `serve` and the
  other commands use the plain names, the password is read from
  `MUX_CRYPT_PASSWORD`, and the format is that of `rclone crypt` (#227).
- Compare files with cloud storage without downloading them: `mux check` and
  `--checksum` use the digests that Dropbox and OneDrive give, and the MD5
  that S3 and Google Cloud Storage have of most objects. A copy from Dropbox
  or OneDrive is checked against its digest and is `verified`. `--hash` also
  takes `md5:`, `dropbox:` and `quickxor:` (#223).
- Show any place to browsers, media players and file managers with
  `mux serve`: over HTTP with ranges and conditions, and over read-only
  WebDAV at the same address. Only this machine reaches it unless
  `--address` says otherwise, and `MUX_SERVE_LOGIN` asks for a name and a
  password. Changes in the folder show without a restart (#221).
- Read, write, sync and mount Dropbox with `dropbox://` and OneDrive with
  `onedrive://`, after `mux login dropbox` or `mux login onedrive`. A file is
  checked against the digest the drive gives, a large upload that was cut
  off is carried on, and only the version mux saw is replaced (#217).
- Sign in to Google Drive with `mux login gdrive`: allow mux in the browser
  once, and `gdrive://` works from then on, also from a scheduled job. Paste
  the address back for a machine with no browser. `mux logout gdrive` takes
  it back (#215).
- Send a file to a web address with `mux cp FILE https://…`, from any place
  mux reads and from standard input: a signed upload address, or a server
  that takes `PUT`. A file with a digest is checked before any of it is
  sent, and the signature in the address is never shown (#213).
- Read container registries with `oci://`. An image is copied as an OCI
  layout, which `docker load`, `podman` and `skopeo` read, for every
  platform or for the one `?platform=` names. An artifact of named files
  (ORAS, Helm charts) is copied as those files. Every byte is checked
  against the registry's SHA-256, and logins are those `docker login`
  leaves (#211).
- Read Hugging Face models, datasets and Spaces with `hf://`. Pin each
  download to one commit and verify LFS files using the Hub's SHA-256.
  Repeated syncs skip directories whose source has no timestamp to apply.
- Copy, inspect and sync `webdav://` files and folders under
  `MUX_WEBDAV_ENDPOINT`. Keep empty folders and compare file contents
  when syncing to servers that assign their own modification times.
- Use `-` for standard input or output with `mux cp`, or for standard
  output with `mux get`. Verify digests before emitting file bytes,
  including for an empty file.
- Keep a destination up to date with `mux sync --watch` from a local file
  or folder. Group bursts of edits and rescan periodically to catch missed
  filesystem notifications.
- Keep Linux POSIX or macOS extended access control lists with
  `--preserve acls` or `--preserve all` on local copies, peer transfers
  and one-way sync. Report paths whose ACLs were skipped.
- Preserve file and directory ownership by name with numeric fallback on
  Linux and macOS using `--preserve owner`. Report paths where ownership
  could not be applied. Refuse linked partial files before writing to them.
- Copy portable `user.*` extended attributes on Linux and macOS with
  `--preserve xattrs`, including in peer offers and one-way sync. Combine
  them with hard links using `--preserve all`.
- Keep hard links with `--preserve hard-links` on local Unix copies,
  one-way sync and peer offers. Receivers fetch shared bytes once and
  restore the other names. `mux probe` reports additional hard links.
- Add `--bwlimit <RATE>` across `cp`, `sync`, `mv` and `get`; add
  `--include-from`, `--files-from`, `--min-size`, `--max-size`, `--min-age`
  and `--max-age` filters across filtered commands; add `--copy-links` (`-L`)
  to dereference symlinks on local and SSH sources with cycle detection; and
  add `--backup-dir <DIR>` and `--suffix <EXT>` to `mux sync`.
- Add `mux mv`, `mux rm`, `mux mkdir`, `mux rmdir`, `mux touch`, `mux du` and
  `mux tree` across local, SSH and cloud places, with server-side moves inside
  the same local filesystem, SSH server, Google Drive or bucket, and add
  `--include` / `--exclude` / `--exclude-from` and `--max-depth` to inspection
  commands (`ls`, `hash`, `check`, `du`, `tree`).
- Add `--checksum` (`-c`), `--size-only`, `--update` (`-u`) and
  `--ignore-existing` to `mux cp` and `mux sync`, plus `mux check --size-only`.
  Reuse Google Drive's `sha256Checksum` without downloading bytes, and cache
  cloud provider ETags across `mux sync --two-way` runs so unchanged cloud
  objects are not re-downloaded.
- Propagate deletions in `mux sync --two-way --delete` with trash and
  mass-deletion protection, and resolve two-way conflicts with
  `--conflict` (`stop`, `newer`, `older`, `larger`, `smaller`, `left`,
  `right`, `keep-both`).
- Filter copies, syncs and offers with `--include`, `--exclude` and
  `--exclude-from`. Sync protects excluded files from deletion by default.
- Upload binary files and folders to Google Drive with `mux cp`. Rerun
  interrupted uploads to resume. Mux checks Drive's SHA-256 on completion.
- Copy a peer ticket directly to a cloud folder or an SSH server.
- Sync to SSH, S3, Google Cloud Storage, Azure Blob Storage and Drive. Preview
  additions, replacements and optional deletions with `--dry-run`.
- Merge two existing local, SSH or cloud folders using `mux sync --two-way`.
  Conflicts stop both directions. A missing file is restored.
- Inspect files with `mux ls`, `cat`, `hash` and `check`.
- Mount a folder read-only on Linux and macOS with `mux mount`.
- Make folders with `mux mkdir`, and move files over SSH with `mux mv`,
  through a symbolic link to a folder, such as `/var` on a Mac (#230).
- `mux protocols --json` reports each backend’s read and write support.
  `mux id --json` reports the public node ID.
- Find out with one request whether a path in a bucket is a folder. A copy or
  a move to one listed all of it first (#229).

## 0.5.0

[Release notes and downloads](https://github.com/yuvichh/mux/releases/tag/v0.5.0)

Buckets in Amazon S3, Google Cloud Storage and Azure as places to copy from
and to, and Google Drive as one to copy from.

### Coming from 0.4.0

- 0.5 talks to 0.4. Machines can be upgraded one at a time, and a ticket
  or four words made by one are fetched by the other.
- Without `-v`, mux no longer prints the warnings of the libraries it is
  built on. A script that read them from standard error reads them with
  `-v` (#162).

### Added

- **Copy from cloud storage.** `mux cp s3://bucket/path ./`, and the same
  with `gs://`, `az://` and `gdrive://`, for `cp`, `get`, `sync` and
  `probe`: Amazon S3 and the stores that speak as it does (MinIO,
  Cloudflare R2, Backblaze B2, named in `AWS_ENDPOINT_URL`), Google Cloud
  Storage, Azure Blob Storage and Google Drive. One object is copied as a
  file, and any other path as the folder of everything below it. There is
  no file of settings: each store is told who you are by what `aws`,
  `gcloud` and `az` read, and a bucket that is open to everyone needs no
  key. An object that changes while it is read ends the copy with 5
  (#157).
- **Copy to a bucket.** `mux cp ./weights s3://bucket/models/`, and the
  same to `gs://` and `az://`, from a folder, a web address, a machine
  reached by SSH or another bucket. A file is in the bucket whole or not
  at all, a copy that was cut off carries on without fetching again, and
  a second run sends only what has changed. Each file is made whole in a
  folder of this machine first, which needs room for the largest file of
  the copy: `MUX_STAGING` names the folder (#160).
- `mux protocols` lists `s3`, `gs`, `az` and `gdrive` (#157, #160).
- `--hash` is taken for one object in cloud storage (#157).

### Changed

- The released binary is 16 MiB where it was 11: the four stores, and what
  signs a request to each (#157).
- Without `-v`, a warning is shown only if mux wrote it, and an error
  whoever wrote it (#162).

### Fixed

- `ssh://user@[fd00::1]/path`, a user before an IPv6 address, was refused
  as not a host. `user@[fd00::1]:path` was read all along. The fuzzer
  found it (#158).
- Two libraries with known faults were replaced by their fixed versions:
  `curve25519-dalek` (RUSTSEC-2026-0620) and `serde_json`
  (RUSTSEC-2026-0649, RUSTSEC-2026-0650) (#152, #154).

### Checked

- The rules of the repository are tests now, and what the command
  reference, the protocol notes and the README say is held to the code by
  35 more (#150).
- A store of objects passes the same conformance suites as a folder and a
  machine reached by SSH, for reading and for writing. Reading was run
  against Amazon S3. Writing, and the other three stores, were run against
  a server of the tests and a store in memory, and against no real
  account (#157, #160).

## 0.4.0

[Release notes and downloads](https://github.com/yuvichh/mux/releases/tag/v0.4.0)

Four words in place of a ticket, copies from and to any machine you can
`ssh` to, a secret in every ticket, and small files up to twenty times as
fast.

### Coming from 0.3.0

- **This version does not talk to 0.3.** A request now has to prove that
  it knows the secret of a ticket, and a 0.3 ticket has none. Every machine
  has to move together, and tickets have to be made again. An old ticket is
  refused with a line that says so (#126).
- **A machine that fetches no longer serves.** In 0.3 every machine that
  copied from a ticket also gave what it had to anyone who named the
  content, and was listed to the others. Now that happens only for a ticket
  made with `--swarm`. A fleet that fills from one machine adds `--swarm`
  where it offers (#126).
- `--seed` after a ticket that is not a swarm's writes a ticket of its own
  for the copy (#126).

### Added

- **A secret in every ticket.** A machine that offers answers only who
  proves it knows the secret. Without it a machine learns nothing, not even
  whether the files are there. Each offer has a new secret, so stopping an
  offer makes its ticket useless for good (#126).
- **`--to NODE`** lets only the machines that are named fetch, and
  **`--once`** only the first machine that asks. A machine that is not let
  in ends with the new exit code 7, `refused` (#126).
- **`--swarm`** makes a ticket whose holders fetch from each other, as
  every ticket did before (#126).
- `mux probe` says whether a ticket is a swarm's (#126).

- **Copy to a machine reached by SSH**: `mux cp ./site server:/srv/`, with
  nothing installed there. It follows the rules of a copy into a folder:
  part names until a file is whole, and a second run that sends only what
  is missing. A file of 256 MiB goes as fast as `scp` and `rsync` send it,
  and 3,000 small files in 3.4 to 4.4 s where `rsync` takes 2.5 to 3.3 s
  and `scp` 105 s (#144).
- **`mux send` and `mux get`.** `mux send ./photos` gives four words, and
  `mux get polar-bulb-catalog-range` on another machine fetches the folder
  into the current directory. The words are for the first machine that
  uses them, neither machine needs an address of the other, and both
  commands end by themselves. `mux get` also takes a ticket, a web address
  or `host:path`. `mux send --ticket` gives a ticket as before (#136).
- **An offer to one machine ends by itself** when that machine has said it
  has everything: `send`, and `--once` with a ticket (#136).
- **Copy from a machine you can `ssh` to**, written as `scp` writes it:
  `mux cp server:/srv/site ./`. Nothing is installed on the other machine
  and nothing is set up: mux runs the system's `ssh`. A copy carries on
  after a break, skips what is already there, and `mux sync` and
  `mux probe` take the same places. A folder of small files arrives about
  ten times as fast as with `scp` (#134).
- **Install in one line** on macOS and Linux:
  `curl -fsSL https://mux.yuvich.com/install.sh | sh`.
  It takes the build for the machine, checks it against the release's
  SHA-256 digest, and puts it in `~/.local/bin` (#127).
- **Homebrew**: `brew install yuvichh/tap/mux` (#127).

### Changed

- **Many small files are copied up to twenty times as fast.** A file has
  its final name only once its bytes will last through a power cut, as
  before. The flush that takes was done for each file, and is now done
  once for all the files that became whole at about the same moment.
  3,000 files of 16 KiB from one folder to another: 10 s before and 0.5 s
  now on macOS, where `cp -R` takes 0.6 s; 0.8 s and 0.2 s on Linux. Over
  SSH, 11 s and 3 s. A large file takes what it took (#137).
- With `--json`, the `file` lines of small files can come several at a
  time. Each is still written when the file has its name, never before
  (#137).
- **`mux get` with four words starts the copy sooner**: 1.8 s for a small
  folder where it took 4.9 s. **`mux send` shows the words at once**, where
  it took 3.6 s. Every command that fetches from another machine ends up to
  a second sooner (#139).
- `mux send` writes the words alone on standard output only when that is
  not a terminal, and once the machine can be reached. A person is shown
  them on standard error, as before (#139).
- An error message names a ticket by the id of what it offers, and leaves
  its secret out (#126).

### Fixed

- A copy that finds every file already there now still makes the folders
  and links that are missing, and gives the folders their times. A copy
  that was stopped just after its last file left them undone, and no later
  run put them right (#144).
- **A copy of a folder that was cut off no longer starts again.** Run
  again, it fetched every file a second time, those that were whole among
  them, unless all of them were. It now leaves alone each file that is
  there with the size and the time of the source, and fetches the rest
  (#143).
- The Nix flake builds again: `nix profile install github:yuvichh/mux`. It
  had left out a member of the workspace (#127).

## 0.3.0

[Release notes and downloads](https://github.com/yuvichh/mux/releases/tag/v0.3.0)

The project was called p2rent up to 0.2.0. It is now **mux**, and it has
grown from one use (hand a folder to many machines) into a tool that
copies and syncs between folders, web addresses and other machines.

### Coming from 0.2.0

- **0.3 does not talk to 0.2.** The way two machines connect and prove
  who they are changed (#68). Every machine has to move to 0.3 together.
- The command is `mux`, tickets begin `mux://`, and the key variable is
  `MUX_KEY`. A machine that ran p2rent keeps its identity: its key is
  copied to the new configuration folder the first time `mux` runs (#36).
- `seed` and `get` still work as before. They are now two spellings of
  `mux cp` (#99, #107).
- Building from source needs Rust 1.91 or newer.

### Added

- **`mux cp`** copies each source to a destination (#69, #70, #99, #108).

  | From | To | |
  | --- | --- | --- |
  | a web address | a folder | several connections, carried on after a break |
  | a file or folder | a folder | with links, permissions and times |
  | a file or folder | `peer:` | offers it to other machines and prints a ticket |
  | a ticket | a folder | fetches from every machine that has it |

- **The web and other machines in one transfer.** `mux cp URL DIR --seed`
  copies from the web and goes on offering the file. Its ticket names the
  web address too, and a machine with that ticket reads from both, checking
  every chunk against the first machine's copy (#105, #108).
- **`mux sync`** makes a folder match a source and reads only what has
  changed. Nothing is removed without `--delete`. What is replaced or
  removed goes to a trash folder first. A sync that would remove more than
  half of a folder stops (#77, #78).
  `mux sync TICKET DESTINATION` pulls a peer snapshot into the named file
  or folder, reusing verified local chunks and resuming interrupted syncs (#117).
- **`mux probe`** says what is at a place without copying it: size, files,
  how far a copy would be checked, and for a ticket, which machine holds
  how much (#71, #99).
- **`--json`** on every command: one JSON object on each line, with a
  version number (#71).
- **`--dry-run`** says what a copy or a sync would do (#71, #77).
- **Exit codes** that say whether running the command again is worth it
  (#69, #100).
- **`--hash`** verifies a copy from the web against a digest, and
  **`--mirror`** reads the same file from a second server at once (#67,
  #69).
- **Machines behind routers** are reached: directly where their routers
  allow it, through a relay where they do not. `--relay` uses a relay of
  your own and `--no-relay` uses none (#68).
- **`--congestion bbr`** for links that lose packets for reasons other than
  being full. `cubic` stays the default (#92).
- **`mux protocols`** lists the kinds of place a build can use (#52).

### Changed

- Peer downloads now recover verified chunks even when an insertion shifts
  their offsets. The sync summary reports the bytes fetched and reused
  (#114, #116, #117).

- **Only whole files appear.** A file is written under a name ending
  `.mux-part` and renamed when every chunk of it is in place (#40).
- **The whole tree arrives:** empty folders, links that stay inside the
  tree, permissions and times. 0.2.0 kept only the execute bit (#42).
- **The same bytes are one swarm,** whatever two machines call their
  copies (#42).
- **A copy from the web is as fast as curl or faster.** Level with it
  where one connection fills the link, 4 to 9% faster far from the
  server, and several times faster where packets are lost or the link is
  fast and far (#86, #90, #95).
- **Between machines, a transfer asks for as many chunks at once as the
  route has room for,** in place of a fixed number (#81).
- **A slow link is no longer taken for a dead one.** Progress is counted
  in bytes, not in whole chunks (#85).
- **A transfer that has nobody left to fetch from says so at once,** and
  does not wait for a timeout (#64).
- **A transfer does not wait for its slowest supplier.** With a slow web
  server beside a quick machine, the quick one does the work: 9.3 s became
  1.2 s in the case measured (#111).

### Fixed

- Indexing took a file's size and time from the listing of its folder,
  which can be out of date. It now asks the file itself (#45).
- `seed` said nothing of what it left out (#47).
- A bitfield with stray bits past its end could make a transfer count
  itself complete with a chunk missing. Found by checking the proofs, and
  now proven not to happen (#94).
- A file with no bytes was never reported to a program reading `--json`
  (#101).

### Checked

- The rules that decide what is fetched, where a path may point and what a
  sync does to each path are proven in Lean, and the statements of those
  proofs were themselves audited by putting 348 deliberate bugs into the
  code: 345 are noticed, and the other three change nothing (#34, #37,
  #43, #77, #87, #94, #106).
- Every place data can be read from or written to passes one set of rules,
  and every transfer is tested against suppliers that lie, stall, break
  off and change their minds (#54, #55).
- `mux` is killed at random moments in its tests. Whenever it stops, every
  file with its final name is whole (#40, #96).

## 0.2.0

The rewrite: `seed` and `get` with a ticket, every downloader also a
source, chunks verified against a BLAKE3 manifest, QUIC with keys on both
ends. Released as `p2rent`.
[Release notes](https://github.com/yuvichh/mux/releases/tag/v0.2.0).
