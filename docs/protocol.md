# Protocol

This describes protocol version 5, negotiated with the ALPN token `mux/5`.
Version 4, of release 0.3, answered any node that named what it wanted:
its tickets had no secret and its requests no proof. Version 3 used
connections authenticated with certificates, and version 2 was that
protocol under the project's former name, p2rent, with the token
`p2rent/2`. No two versions interoperate.

## Tickets

```
mux://<artifact id>?secret=<secret>&peer=<node id>[@<where>]&peer=...[&swarm=1]&url=<web address>&url=...
```

- `artifact id`: 64 hex characters. It pins the content and the metadata of
  one artifact. [Identifiers](#identifiers) says how it is derived.
- `secret`: 32 hex characters, sixteen random bytes made when the offer is.
  A node answers only who [proves](#access) it knows them. A ticket without
  one is refused when it is read.
- `swarm=1` says that the nodes that fetch this serve it to each other too.
  Without it, or with `swarm=0`, only the peers of the ticket serve.
- `node id`: 64 hex characters, an Ed25519 public key.
- `where` is `host:port`, or the address of a relay beginning `https://` or
  `http://`. `host` may be an IPv4 address, a bracketed IPv6 address or a
  DNS name. Without it the node is looked up by its id. A node reached at
  several places has one `peer=` for each.
- `url` is a web address said to hold the same bytes, for an artifact that
  is one file. In it `%`, `&`, `#` and `?` are written `%25`, `%26`, `%23`
  and `%3F`, so that it ends where the next parameter begins. It is one
  more place to fetch chunks from and is trusted no more than a peer:
  every chunk is compared with the digest the manifest gives for it.

Unknown query parameters are ignored, so a build that does not know `url`
fetches from the peers alone.

A ticket lets its holder fetch, as far as the offer lets nodes in. It is to
be kept as a password is.

## Codes

Four words can stand in place of a ticket, for an offer to one machine.
They are words of the English list of BIP-39: 2,048 words, so that each is
eleven bits. A code is written with a dash between its words, in small
letters.

```
stretched = BLAKE3 derive-key, context "mux 2026 code v1", of the code as written
repeat 1,048,576 times:  stretched = BLAKE3(stretched)

node key  = BLAKE3 derive-key, context "mux 2026 code v1 node key", of stretched
secret    = the first 16 bytes of
            BLAKE3 derive-key, context "mux 2026 code v1 access secret", of stretched
```

- `node key` is the private half of an Ed25519 key. The machine that
  offers listens as that key and no other, and the machine that fetches
  dials its public half, as it would the node id of a ticket.
- `secret` is the secret of [Access](#access).
- The machine that fetches asks `Offered`, and is told the artifact ids.
  With each it has what a ticket has.

For `harbor-velvet-piano-sunset` the node key is
`c75b1d10c291e63ba22da0d7ffb3b31d936b5e56bdc09fa982e469252f43e7e4` and the
secret `54cf1105726c6561fd6205b3e68df825`.

## Transport and identity

QUIC with TLS 1.3 only, as [iroh](https://github.com/n0-computer/iroh)
makes it. Each side presents its Ed25519 public key in place of a
certificate ([RFC 7250](https://www.rfc-editor.org/rfc/rfc7250)), and the
handshake signature must verify under that key. A node is dialled by its
id, and the handshake fails if whoever answers holds another key.

Nodes accept datagrams of up to 1472 bytes. Connections start at QUIC's
1200-byte minimum and grow only as far as path MTU discovery confirms.

## Framing

Every request uses its own bidirectional stream.

```
requester:  frame(Call { proof, request })    then FIN
responder:  frame(Response) [payload bytes]   then FIN
```

A frame is a big-endian `u32` length followed by that many bytes of
[postcard](https://postcard.jamesmunns.com/wire-format)-encoded message.
Request frames are limited to 1 KiB and response frames to 4 MiB.

## Access

Every request comes with a proof that the requester knows the secret of
what it asks for:

```
proof = BLAKE3 keyed hash
          key:     secret (16 bytes), then the 16 bytes "mux access proof"
          message: the responder's node id (32 bytes), then the requester's (32 bytes)
```

Both ids are those the handshake proved. So the secret never crosses the
wire, a proof shown to one node cannot be shown by it to another, and a
proof one node may show is of no use to any other node.

A responder looks at the proof before it answers anything:

| The responder | It answers |
| --- | --- |
| does not hold what is asked for | `NotFound` |
| holds it, and the proof is not right | `NotFound`, as if it did not hold it |
| holds it, the proof is right, and the requester is not let in | `Refused` |
| holds it, the proof is right, and the requester is let in | the request |

Which nodes are let in is the responder's rule, and not part of the
protocol: every node that knows the secret, certain node ids, or the first
so many to ask. A node that was let in once stays let in.

## Messages

| Request | Response | Payload |
| --- | --- | --- |
| `Manifest { artifact }` | `Manifest { len }` | `len` bytes of encoded manifest, at most 64 MiB |
| `Status { content, listed }` | `Status { have, peers }` | none |
| `Chunk { content, index }` | `Chunk { len }` | `len` bytes of chunk data |
| `Hints { content }` | `Hints` | one little-endian 64-bit rolling hash per manifest chunk |
| `Offered` | `Offered(ids)` | none |
| `Done { content }` | `Noted` | none |

Postcard writes a message as the number of its kind and then its fields, in
the order shown. Requests are numbered from 0 in the order of the table.
Responses are numbered `Manifest` 0, `Status` 1, `Chunk` 2, `NotFound` 3,
`Hints` 4, `Refused` 5, `Offered` 6 and `Noted` 7.

A receiver with an older file can ask a complete peer for the optional hint table. Its length
comes from the verified manifest. A missing table, a malformed reply or an
older peer closing the stream leaves the receiver free to fetch the chunks.
A rolling hash suggests a possible offset. The receiver checks those bytes
against the chunk's BLAKE3 digest before copying them into the part file.

Any request may be answered with `NotFound` or with `Refused`: see
[Access](#access).

`Offered` asks what the responder offers under the secret the proof is of:
the ids of those artifacts that let the requester in. It is how a machine
that has a [code](#codes) learns what the code is for. `Done` says that the
requester now holds all of the content. A responder that offered it to one
machine can then stop. Nothing depends on it being heard.

A manifest is asked for by artifact id. Chunks, and who holds them, are
asked for by content id. Two nodes that hold the same bytes under different
names, permissions or times have different manifests and the same content
id, so they are one swarm: either can supply the other's downloaders with
chunks. A node answers a `Manifest` request only for a manifest it has, byte
for byte.

- `have` is `All` or a bitfield with one bit per chunk, least significant bit
  first within each byte.
- `peers` is empty unless the content is offered as a swarm. In a swarm it
  lists up to 32 other participants, most recently seen first. Each is
  `(node id, socket addresses, relay)`. A participant is any node that sent
  a `Status` request for the content with `listed` set in the last two
  minutes: a node sets it if it serves the content too. The addresses and
  the relay are those its connection was seen to go by, and either may be
  missing: the node id is always enough to try.
- A requester whose ticket is not a swarm's ignores any `peers` it is sent.
- A `Chunk` response whose length differs from the length implied by the
  manifest is a protocol error.

## Manifest

This is manifest format version 1. It remains the default when neither
hard links, extended attributes, ownership nor ACLs are recorded. Versions 2 through 5 extend
only the metadata.

```
Manifest { content: Content, metadata: Metadata }

Content {
    chunk_size: u32            // 4 KiB ..= 16 MiB
    entries:    [Entry]        // the root first, then the rest sorted by path
    chunks:     [32 bytes]     // chunk digests of every file, in entry order
}
Entry { path: string, kind: File { size: u64 } | Directory | Symlink { target: string } }

Metadata {
    name:    string            // what the root is stored under, one name
    entries: [EntryMetadata]   // one for each entry of the content, in order
}
EntryMetadata { mode: u16, modified: optional Timestamp }
Timestamp { seconds: i64, nanos: u32 }   // from 1970-01-01 00:00:00 UTC
```

The content is what the artifact *is*. The metadata is everything else that
is recorded about it. They are kept apart so that the same bytes are the same
swarm whatever they are called and whenever they were last touched.

### Encoding

```
byte 0        format version, 1
bytes 1..9    length of the encoded content, little-endian u64
then          the content, postcard-encoded
then          the metadata, postcard-encoded
```

A receiver refuses a manifest whose first byte is a version it does not
know, and says which version it was. It refuses bytes that are cut short and
bytes with anything left over.

### Hard links (version 2)

Set byte 0 to `2`. After the version 1 metadata, append a nonempty
postcard sequence of `(alias: u32, target: u32)` pairs. Both numbers are
zero-based entry indices. For example, `02 02 01 04 01` makes entries 2
and 4 additional names for entry 1. No device or inode numbers travel
between machines.

Aliases must be strictly increasing. Each target must be greater than zero,
less than its alias, and not itself an alias. Both entries must be regular
files with the same size, permission bits, modification time and sequence
of chunk digests. The receiver rejects the entire manifest on any mismatch.
Both files still have their own chunk indices in the content, so a node
that holds the bytes in separate files can serve the same swarm.

### Extended attributes (version 3)

Set byte 0 to `3`. Append two postcard sequences to the version 1 metadata:
the version 2 hard-link table (now allowed to be empty), then rows of
`(entry: u32, name: [u8], value: [u8])`. An empty attribute table asks the
receiver to remove stale user attributes. Earlier formats do not ask it to
reconcile attributes.

There are at most 131,072 rows in strictly increasing order by entry
index and raw name bytes. Each index must name a regular file or directory.
Names begin with the five bytes `user.` followed by at least one byte,
contain no NUL and are at most 255 bytes in total. Values may be empty
and contain up to 65,536 bytes. Every name in a hard-link group has the
same attributes. The whole encoded manifest still has a 64 MiB limit.

### Ownership (version 4)

Set byte 0 to `4`. After the version 1 metadata, encode the hard-link
table (possibly empty), then a postcard sequence of optional owner records
with exactly one slot per entry. Only symlinks have an absent record.
Each record holds two accounts in order, user then group, each a `u32`
ID followed by an optional UTF-8 name. A present name is 1–255 bytes
without NUL, colon, slash, CR or LF. ID 4,294,967,295 is reserved by the
operating system and rejected. Hard-linked names must agree on both
accounts. A boolean follows the records: if true, the version 3 attribute
table follows; if false there are no more bytes.

### Access control lists (version 5)

Set byte 0 to `5`. After the base metadata and hard-link table, encode
the ACL kind (`0` for Linux POSIX, `1` for macOS) and a postcard sequence
of `(entry: u32, access: [u8], defaults: [u8])`. Then encode a boolean and,
if true, the version 4 ownership sequence. Another boolean indicates
whether a version 3 attribute table follows.

At most 131,072 rows, ordered strictly by entry index, can name files or
directories. Each byte string is at most 65,536 bytes. An omitted row
means no explicit ACL; a row with two empty strings is invalid. Hard-linked
entries must agree. Linux uses the little-endian POSIX ACL xattr version 2
encoding, with defaults only on directories. macOS uses up to 128 ordered
newline-terminated `allow` or `deny` records in exacl text format, in
the access field only. The receiver applies only its native format and
only when requested. The content ID and chunk numbering are unchanged.

### Identifiers

Both are BLAKE3 in key-derivation mode. Each context names the format, so an
identifier of one kind or one format cannot be taken for another.

| Identifier | Derived from | Under the context |
| --- | --- | --- |
| content id | the encoded content | `mux 2026 content v1` |
| artifact id | the byte `1`, then the content id, then the encoded metadata | `mux 2026 manifest v1` |
| artifact id (version 2) | the byte `2`, then the content id, then the encoded metadata including the hard-link table | `mux 2026 manifest v2` |
| artifact id (version 3) | the byte `3`, then the content id, then the encoded metadata including both tables | `mux 2026 manifest v3` |
| artifact id (version 4) | the byte `4`, then the content id, then the encoded metadata including ownership | `mux 2026 manifest v4` |
| artifact id (version 5) | the byte `5`, then the content id, then the encoded metadata including ACLs | `mux 2026 manifest v5` |

A ticket carries the artifact id, so it pins the metadata as well as the
content. Changing only a name, a permission or a time changes the artifact
id and leaves the content id as it was.

Receivers check that a manifest's bytes give the artifact id they asked for
before decoding them, and validate the decoded manifest before using it.

For example, a folder `notes` holds `a.txt`, a file of the five bytes
`hello`, and `latest`, a link to `a.txt`. The chunk size is 4096. The
folder has mode `0o755` and the file `0o644`, and both were last modified
1,700,000,000 seconds after 1970, with no nanoseconds. Its manifest is these
97 bytes, written in hex, and these are its ids:

```
version      01
length       3c00000000000000
content      8020 03
             00 01
             05 612e747874 00 05
             06 6c6174657374 02 05 612e747874
             01 ea8f163db38682925e4491c5e58d4bb3506ef8c14eb78a86e908c5624a67200f
metadata     05 6e6f746573 03
             ed03 01 80c49fd50c 00
             a403 01 80c49fd50c 00
             ff03 00

content id   7156e0b5d9a93e1d38003b7007a38349090f202222a0d6151f1a6bbae9a1dd63
artifact id  9b36abb36ee735e39c5398a324a1a911eafd9903d6feb05d4daf6a82207864a5
```

### Entries

The first entry is the root, with the empty path. It is a file or a
directory. If it is a file, it is the only entry.

Every other entry has a path relative to the root, with `/` separators.

- Each name in a path, and the artifact's name, is at most 246 bytes, is not
  empty, `.` or `..`, and contains no `/`, `\`, `:` or NUL. It also does not
  end in `.mux-part`, in any letter case: that suffix names a file that is
  still being downloaded, and 246 bytes leaves room for it within the 255
  that most file systems allow.
- Entries are in the order of their paths as byte strings, and each path is
  greater than the one before it. So no path appears twice.
- The directory that holds an entry is itself an entry, of kind `Directory`.
  Every directory is listed, which is how an empty one survives. It also
  means nothing can lie under a file or behind a link.
- A link's target is relative and at most 4096 bytes: names joined by `/`,
  each a name as above or `..`. Followed from the directory that holds the
  link, it never climbs above the root. A link whose target does not exist is
  allowed. A link is recorded as a link and is never followed.

A file of `size` bytes contributes `ceil(size / chunk_size)` digests; the
last chunk of a file may be short. A directory or a link contributes none.
Chunk digests are plain BLAKE3 hashes of chunk data.

### Metadata

`mode` holds permission bits as Unix has them: read, write and execute for
the owner, the group and everyone else. No other bit may be set, so a
manifest cannot make a file set-user-id. `nanos` is below one thousand
million. A link's own mode and time are not restored, and are recorded as
`0o777` and none.

On Windows a file with no write bit is made read-only, and nothing else is
applied. Links are not created there, and the download reports how many it
left out.

### Names: letter case and Unicode

A name is a string of bytes, valid as UTF-8. It is stored, compared and
sorted byte for byte. Nothing is normalised and no letter case is changed:
what was indexed is what arrives.

So `README` and `readme` are two entries, and so are a name with a precomposed
`é` and the same name with `e` followed by a combining accent. Linux file
systems hold both. Windows and the usual macOS file systems treat each pair
as one name. A download to such a file system checks for this before writing
anything, and fails with an error naming the two paths. It never writes two
entries into one file.

## Verification rules

A downloader must hash every chunk and compare it with the manifest before
writing it. On a mismatch it discards the data and stops using that peer.

A downloader gives a file its final name only when every chunk of the file
has passed that check.

A downloader never writes through a link. Where the manifest lists a
directory, a link found there is an error. Where it lists a file or a link,
whatever is there is replaced by a rename, not opened and written.
