//! What docs/protocol.md says of the data model, held to the code: the
//! limits of a manifest, how a code and a proof are worked out, and one
//! manifest with its bytes and its two ids.
//!
//! Two machines agree on all of this, so a change here that is not meant
//! is a change that stops them talking. The page is read when a test
//! runs, and is not built in: the Nix build leaves it out of the source.

use model::access::{Proof, Secret};
use model::artifact::{
    Artifact, Entry, EntryKind, EntryMetadata, FORMAT_VERSION, Hash, MAX_CHUNK_SIZE,
    MAX_MANIFEST_BYTES, MAX_NAME_BYTES, MAX_TARGET_BYTES, MIN_CHUNK_SIZE, Manifest, PART_SUFFIX,
    PERMISSION_BITS, Timestamp,
};
use model::code::{Code, ROUNDS};
use model::hex;
use model::ticket::NodeId;

const PAGE: &str = "docs/protocol.md";

/// The page, with one space wherever it has a run of spaces and line
/// ends, so that a phrase is found however its lines are broken.
fn page() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/protocol.md");
    let text = std::fs::read_to_string(path).expect("docs/protocol.md is there to read");
    unbroken(&text)
}

fn unbroken(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Fails unless the page has `phrase`, which was made of what the code
/// has: `code` names that, for the message.
#[track_caller]
fn says(page: &str, phrase: &str, code: &str) {
    assert!(
        page.contains(&unbroken(phrase)),
        "{PAGE} does not say `{phrase}`, and the code has {code}"
    );
}

/// What follows `before` on the page, as far as `after`.
#[track_caller]
fn between<'a>(page: &'a str, before: &str, after: &str) -> &'a str {
    let found = page
        .split_once(before)
        .and_then(|(_, rest)| rest.split_once(after));
    let Some((found, _)) = found else {
        panic!("{PAGE} has nothing between `{before}` and `{after}`");
    };
    found
}

/// The part of the page under the heading `heading`, as far as the next
/// heading that is written with `next`.
#[track_caller]
fn under<'a>(page: &'a str, heading: &str, next: &str) -> &'a str {
    between(page, &format!("{heading} "), &format!(" {next} "))
}

/// A number of bytes as the page writes one: in KiB or MiB where it is a
/// whole number of them.
fn size(bytes: usize) -> String {
    const KIB: usize = 1024;
    match bytes {
        _ if bytes.is_multiple_of(KIB * KIB) => format!("{} MiB", bytes / (KIB * KIB)),
        _ if bytes.is_multiple_of(KIB) => format!("{} KiB", bytes / KIB),
        _ => format!("{bytes} bytes"),
    }
}

/// A number with a comma before each three digits, as the page writes a
/// large one.
fn grouped(number: u32) -> String {
    let digits = number.to_string();
    let mut written = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            written.push(',');
        }
        written.push(digit);
    }
    written
}

/// `a, b and c`.
fn listed(words: &[&str]) -> String {
    match words {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [others @ .., last] => format!("{} and {last}", others.join(", ")),
    }
}

/// Permission bits in words: what may be done, and by whom. It fails if
/// `bits` are not every one of the first for every one of the second,
/// since the page then has more to say than this can.
fn permissions(bits: u16) -> String {
    let may = [("read", 0o444), ("write", 0o222), ("execute", 0o111)];
    let who = [
        ("the owner", 0o700),
        ("the group", 0o070),
        ("everyone else", 0o007),
    ];
    let held = |named: &[(&'static str, u16)]| -> (Vec<&'static str>, u16) {
        let held = named.iter().filter(|(_, mask)| bits & mask == *mask);
        (
            held.clone().map(|(name, _)| *name).collect(),
            held.fold(0, |all, (_, mask)| all | mask),
        )
    };
    let ((may, done), (who, by)) = (held(&may), held(&who));
    assert_eq!(
        done & by,
        bits,
        "PERMISSION_BITS is 0o{bits:o}, which is more than {PAGE} says of `mode`"
    );
    format!("{} for {}", listed(&may), listed(&who))
}

#[test]
fn the_helpers_write_as_the_page_does() {
    assert_eq!(size(1024), "1 KiB");
    assert_eq!(size(16 * 1024 * 1024), "16 MiB");
    assert_eq!(size(1500), "1500 bytes");
    assert_eq!(grouped(999), "999");
    assert_eq!(grouped(1_048_576), "1,048,576");
    assert_eq!(listed(&["a", "b", "c"]), "a, b and c");
    assert_eq!(
        permissions(0o777),
        "read, write and execute for the owner, the group and everyone else"
    );
    assert_eq!(unbroken(" a  b\n  c "), "a b c");
}

/// The limits that decide which manifests every node takes, as the page
/// gives them.
#[test]
fn the_page_gives_the_limits_of_a_manifest() {
    let page = page();
    let version = format!("FORMAT_VERSION = {FORMAT_VERSION}");
    says(
        &page,
        &format!("This is manifest format version {FORMAT_VERSION}."),
        &version,
    );
    says(
        &page,
        &format!("byte 0 format version, {FORMAT_VERSION}"),
        &version,
    );
    says(
        &page,
        &format!("the byte `{FORMAT_VERSION}`, then the content id"),
        &version,
    );
    let (least, most) = (MIN_CHUNK_SIZE as usize, MAX_CHUNK_SIZE as usize);
    says(
        &page,
        &format!("chunk_size: u32 // {} ..= {}", size(least), size(most)),
        &format!("MIN_CHUNK_SIZE = {least} and MAX_CHUNK_SIZE = {most}"),
    );
    says(
        &page,
        &format!(
            "bytes of encoded manifest, at most {}",
            size(MAX_MANIFEST_BYTES)
        ),
        &format!("MAX_MANIFEST_BYTES = {MAX_MANIFEST_BYTES}"),
    );
    let name = format!("MAX_NAME_BYTES = {MAX_NAME_BYTES}");
    says(
        &page,
        &format!("and the artifact's name, is at most {MAX_NAME_BYTES} bytes"),
        &name,
    );
    says(
        &page,
        &format!("does not end in `{PART_SUFFIX}`, in any letter case"),
        &format!("PART_SUFFIX = {PART_SUFFIX:?}"),
    );
    // A name of the greatest length, with the suffix, is what the page
    // says a file system holds.
    says(
        &page,
        &format!(
            "{MAX_NAME_BYTES} bytes leaves room for it within the {}",
            MAX_NAME_BYTES + PART_SUFFIX.len()
        ),
        &format!("{name} and a suffix of {} bytes", PART_SUFFIX.len()),
    );
    says(
        &page,
        &format!("A link's target is relative and at most {MAX_TARGET_BYTES} bytes"),
        &format!("MAX_TARGET_BYTES = {MAX_TARGET_BYTES}"),
    );
    let bits = format!("PERMISSION_BITS = 0o{PERMISSION_BITS:o}");
    says(
        &page,
        &format!(
            "permission bits as Unix has them: {}. No other bit may be set",
            permissions(PERMISSION_BITS)
        ),
        &bits,
    );
    says(
        &page,
        &format!("recorded as `0o{PERMISSION_BITS:o}` and none"),
        &bits,
    );
}

/// How long an id and a secret are when they are written in a ticket.
#[test]
fn the_page_gives_the_lengths_of_what_a_ticket_holds() {
    let page = page();
    let id = Hash::from_bytes([0; 32]).to_hex().len();
    let node = NodeId::from_bytes([0; 32]).to_string().len();
    let secret = Secret::from_bytes([0; 16]).to_hex().len();
    says(
        &page,
        &format!("`artifact id`: {id} hex characters"),
        &format!("an id of {id}"),
    );
    says(
        &page,
        &format!("`node id`: {node} hex characters"),
        &format!("a node id of {node}"),
    );
    says(
        &page,
        &format!("`secret`: {secret} hex characters"),
        &format!("a secret of {secret}"),
    );
}

/// The page works one code out. What it gives for it is what the code
/// gives, and so is what comes of doing by hand what the page says to
/// do: the contexts it names, hashed as often as it says.
#[test]
fn the_code_the_page_works_out_gives_those_keys() {
    let page = page();
    let codes = under(&page, "## Codes", "##");
    says(
        codes,
        &format!("repeat {} times:", grouped(ROUNDS)),
        &format!("ROUNDS = {ROUNDS}"),
    );

    let words = between(codes, "For `", "` the node key is");
    let node = between(codes, "the node key is `", "`");
    let secret = between(codes, "and the secret `", "`");
    let code: Code = words
        .parse()
        .unwrap_or_else(|error| panic!("{PAGE} works out `{words}`, which is no code: {error}"));
    assert_eq!(
        words,
        code.to_string(),
        "{PAGE} writes the code as it is shown"
    );
    let keys = code.keys();
    assert_eq!(
        node,
        hex::encode(&keys.node),
        "{PAGE} gives the first for the node key of `{words}`, and the code the second"
    );
    assert_eq!(
        secret,
        keys.secret.to_hex(),
        "{PAGE} gives the first for the secret of `{words}`, and the code the second"
    );

    // By hand, as the page says.
    let contexts: Vec<&str> = codes
        .split("context \"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect();
    let [stretch, for_node, for_secret] = contexts[..] else {
        panic!("{PAGE} names {contexts:?} for a code, and three contexts are used");
    };
    let mut stretched = Hash::derive(stretch, words.as_bytes());
    for _ in 0..ROUNDS {
        stretched = Hash::of(stretched.as_bytes());
    }
    let by_hand = |context| Hash::derive(context, stretched.as_bytes()).to_hex();
    assert_eq!(
        by_hand(for_node),
        node,
        "the node key, worked out as {PAGE} says, is not the one it gives"
    );
    assert_eq!(
        by_hand(for_secret)[..secret.len()],
        *secret,
        "the secret, worked out as {PAGE} says, is not the one it gives"
    );
}

/// A proof made by hand as the page says is the one the code makes.
#[test]
fn a_proof_made_as_the_page_says_is_the_one_that_is_shown() {
    let page = page();
    let access = under(&page, "## Access", "##");
    let purpose = between(access, "bytes \"", "\"");
    let (secret, responder, requester) = ([7u8; 16], [1u8; 32], [2u8; 32]);
    says(
        access,
        &format!(
            "key: secret ({} bytes), then the {} bytes \"{purpose}\"",
            secret.len(),
            purpose.len()
        ),
        "a key of the secret and then the purpose",
    );
    says(
        access,
        &format!(
            "message: the responder's node id ({} bytes), then the requester's ({} bytes)",
            responder.len(),
            requester.len()
        ),
        "the two ids, the responder's first",
    );
    let key: [u8; 32] = [&secret[..], purpose.as_bytes()]
        .concat()
        .try_into()
        .unwrap_or_else(|_| panic!("{PAGE} makes a key that is not 32 bytes of {purpose:?}"));
    let by_hand = blake3::keyed_hash(&key, &[responder, requester].concat());
    let shown = Secret::from_bytes(secret).proof(
        &NodeId::from_bytes(responder),
        &NodeId::from_bytes(requester),
    );
    assert!(
        shown == Proof::from_bytes(*by_hand.as_bytes()),
        "a proof made as {PAGE} says, with {purpose:?}, is not the one the code makes"
    );
}

/// One small manifest with every kind of entry: a folder `notes` that
/// holds the file `a.txt`, of the five bytes `hello`, and `latest`, a
/// link to it.
fn notes() -> Manifest {
    let at = |path: &str, kind| Entry {
        path: path.into(),
        kind,
    };
    let kept = |mode, modified: bool| EntryMetadata {
        mode,
        modified: modified.then_some(Timestamp {
            seconds: 1_700_000_000,
            nanos: 0,
        }),
    };
    let link = EntryKind::Symlink {
        target: "a.txt".into(),
    };
    Manifest::new(
        "notes",
        MIN_CHUNK_SIZE,
        vec![
            (at("", EntryKind::Directory), kept(0o755, true)),
            (at("a.txt", EntryKind::File { size: 5 }), kept(0o644, true)),
            (at("latest", link), kept(PERMISSION_BITS, false)),
        ],
        vec![Hash::of(b"hello")],
    )
}

/// That manifest as it is sent, in its four parts, each byte in hex.
const VERSION: &str = "01";
/// The length of the content: sixty bytes, as eight little-endian bytes.
const LENGTH: &str = "3c00000000000000";
const CONTENT: &str = concat!(
    "8020", // chunk_size: 4096
    "03",   // three entries
    "00",   // the root, with the empty path
    "01",   // a directory
    "05",
    "612e747874", // "a.txt"
    "00",         // a file
    "05",         // of five bytes
    "06",
    "6c6174657374", // "latest"
    "02",           // a link
    "05",
    "612e747874", // to "a.txt"
    "01",         // one chunk, and its digest
    "ea8f163db38682925e4491c5e58d4bb3506ef8c14eb78a86e908c5624a67200f",
);
const METADATA: &str = concat!(
    "05",
    "6e6f746573", // "notes"
    "03",         // of three entries
    "ed03",       // mode 0o755
    "01",         // with a time
    "80c49fd50c", // 1,700,000,000 seconds
    "00",         // and no nanoseconds
    "a403",       // mode 0o644
    "01",
    "80c49fd50c",
    "00",
    "ff03", // mode 0o777
    "00",   // with no time
);
/// Its two ids.
const CONTENT_ID: &str = "7156e0b5d9a93e1d38003b7007a38349090f202222a0d6151f1a6bbae9a1dd63";
const ARTIFACT_ID: &str = "9b36abb36ee735e39c5398a324a1a911eafd9903d6feb05d4daf6a82207864a5";

/// The four parts of an encoded manifest, each byte in hex: the
/// version, the length of the content, the content and the metadata.
fn parts(encoded: &[u8]) -> [String; 4] {
    let (version, rest) = encoded.split_at(1);
    let (length, rest) = rest.split_at(8);
    let content = u64::from_le_bytes(length.try_into().unwrap());
    let (content, metadata) = rest.split_at(usize::try_from(content).unwrap());
    [version, length, content, metadata].map(hex::encode)
}

/// The bytes of a manifest and its two ids are what they always were.
/// They change if a field or a kind of entry is moved, added or taken
/// away, or a context an id is derived under is renamed: each of which
/// stops this build talking to the ones before it.
#[test]
fn a_manifest_has_the_bytes_and_the_ids_it_always_had() {
    let artifact = Artifact::new(notes()).unwrap();
    assert_eq!(
        parts(artifact.encoded()),
        [VERSION, LENGTH, CONTENT, METADATA],
        "the version, the length of the content, the content and the metadata"
    );
    assert_eq!(artifact.content_id().to_hex(), CONTENT_ID, "the content id");
    assert_eq!(artifact.id().to_hex(), ARTIFACT_ID, "the artifact id");
}

/// The page shows the same manifest under "Identifiers". Its bytes
/// there are the bytes the code writes and reads, its ids are the ids
/// the code gives it, and deriving them by hand, under the contexts the
/// page names, gives them too.
#[test]
fn the_manifest_the_page_shows_is_that_manifest() {
    let page = page();
    let identifiers = under(&page, "### Identifiers", "###");
    // The block, from its first word to the line that closes it.
    let shown = between(identifiers, "``` version ", " ```");
    let (bytes, ids) = shown
        .split_once(" content id ")
        .unwrap_or_else(|| panic!("{PAGE} shows no content id for its manifest"));
    let (content_id, artifact_id) = ids
        .split_once(" artifact id ")
        .unwrap_or_else(|| panic!("{PAGE} shows no artifact id for its manifest"));
    // Each part goes on as far as the word that names the next.
    let mut rest = bytes;
    let mut part = |next: &str| {
        let (part, after) = rest
            .split_once(next)
            .unwrap_or_else(|| panic!("{PAGE} shows no{next}for its manifest"));
        rest = after;
        part.replace(' ', "")
    };
    let (version, length, content) = (part(" length "), part(" content "), part(" metadata "));
    let shown = [version, length, content, rest.replace(' ', "")];

    let artifact = Artifact::new(notes()).unwrap();
    says(
        identifiers,
        &format!("Its manifest is these {} bytes", artifact.encoded().len()),
        "a manifest of that many",
    );
    assert_eq!(
        shown,
        parts(artifact.encoded()),
        "{PAGE} shows the first for the version, the length of the content, the content and \
         the metadata of its manifest, and the code writes the second"
    );
    assert_eq!(
        (content_id, artifact_id),
        (
            artifact.content_id().to_hex().as_str(),
            artifact.id().to_hex().as_str()
        ),
        "{PAGE} shows the first for the content id and the artifact id of its manifest, and \
         the code gives the second"
    );

    // What the page shows is taken for that manifest by a node that is
    // sent it.
    let sent = hex::decode(&shown.concat()).expect("the parts are hex");
    let asked: Hash = artifact_id.parse().expect("the artifact id is hex");
    let read = Artifact::decode(asked, sent)
        .unwrap_or_else(|error| panic!("the manifest {PAGE} shows is refused: {error}"));
    assert_eq!(read, artifact, "{PAGE} shows another manifest than it says");

    // By hand, as the table above the manifest says.
    let named_in = |row: &str| between(identifiers, row, "`").to_owned();
    let for_content = named_in("| content id | the encoded content | `");
    let for_artifact = named_in("then the encoded metadata | `");
    let bytes = |part: &String| hex::decode(part).expect("the parts are hex");
    let (content, metadata) = (bytes(&shown[2]), bytes(&shown[3]));
    let by_hand = Hash::derive(&for_content, &content);
    assert_eq!(
        by_hand.to_hex(),
        content_id,
        "the content id, derived as {PAGE} says under `{for_content}`, is not the one it shows"
    );
    let named = [&[FORMAT_VERSION][..], by_hand.as_bytes(), &metadata].concat();
    assert_eq!(
        Hash::derive(&for_artifact, &named).to_hex(),
        artifact_id,
        "the artifact id, derived as {PAGE} says under `{for_artifact}`, is not the one it shows"
    );
}
