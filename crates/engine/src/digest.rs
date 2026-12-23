//! Working out the digest of a whole file, of whichever kind it is known
//! by.

use md5::{Digest as _, Md5};
use model::artifact::{DigestKind, FileDigest, Hash};
use model::place::Failure;
use ring::digest::{Context, SHA256};

/// Takes the bytes of a file from the first to the last, in pieces of any
/// size, and gives their digest.
pub struct Hasher(State);

enum State {
    Blake3(Box<blake3::Hasher>),
    Sha256(Box<Context>),
    Md5(Box<Md5>),
    Pieces(DigestKind, Box<Pieces>),
    QuickXor(Box<QuickXor>),
}

impl std::fmt::Debug for Hasher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hasher").finish_non_exhaustive()
    }
}

impl Hasher {
    /// One that has taken no bytes yet.
    pub fn new(kind: DigestKind) -> Self {
        Self(match kind {
            DigestKind::Blake3 => State::Blake3(Box::default()),
            DigestKind::Sha256 => State::Sha256(Box::new(Context::new(&SHA256))),
            DigestKind::Md5 => State::Md5(Box::default()),
            DigestKind::Dropbox => {
                State::Pieces(kind, Pieces::new(DigestKind::Sha256, PIECE).into())
            }
            DigestKind::QuickXor => State::QuickXor(Box::new(QuickXor::new())),
            DigestKind::Md5OfParts(part) => {
                State::Pieces(kind, Pieces::new(DigestKind::Md5, part).into())
            }
        })
    }

    /// Takes the bytes that come next.
    pub fn update(&mut self, bytes: &[u8]) {
        match &mut self.0 {
            State::Blake3(hasher) => {
                hasher.update(bytes);
            }
            State::Sha256(context) => context.update(bytes),
            State::Md5(hasher) => hasher.update(bytes),
            State::Pieces(_, pieces) => pieces.update(bytes),
            State::QuickXor(ring) => ring.update(bytes),
        }
    }

    /// The digest of every byte that was taken.
    pub fn finish(self) -> FileDigest {
        match self.0 {
            State::Blake3(hasher) => {
                FileDigest::Blake3(Hash::from_bytes(*hasher.finalize().as_bytes()))
            }
            State::Sha256(context) => FileDigest::Sha256(sha256(*context)),
            State::Md5(hasher) => FileDigest::Md5(hasher.finalize().into()),
            State::Pieces(kind, pieces) => pieces.finish(kind),
            State::QuickXor(ring) => FileDigest::QuickXor(ring.finish()),
        }
    }
}

/// Fewer bytes than this are worked through where they arrive: to hand them
/// to another thread takes as long.
const FEW: usize = 64 << 10;

/// Works out a digest beside whoever reads the bytes, so that the next ones
/// are read meanwhile, and those of several files are worked through on several
/// threads.
#[derive(Debug)]
pub(crate) enum Beside {
    Idle(Hasher),
    Busy(tokio::task::JoinHandle<Hasher>),
}

impl Beside {
    pub(crate) fn new(kind: DigestKind) -> Self {
        Self::Idle(Hasher::new(kind))
    }

    /// Takes the bytes that come next, once those before are worked through.
    pub(crate) async fn update(self, bytes: Vec<u8>) -> Result<Self, Failure> {
        let mut hasher = self.ready().await?;
        if bytes.len() < FEW {
            hasher.update(&bytes);
            return Ok(Self::Idle(hasher));
        }
        Ok(Self::Busy(tokio::task::spawn_blocking(move || {
            hasher.update(&bytes);
            hasher
        })))
    }

    /// The digest of every byte that was taken.
    pub(crate) async fn finish(self) -> Result<FileDigest, Failure> {
        Ok(self.ready().await?.finish())
    }

    async fn ready(self) -> Result<Hasher, Failure> {
        match self {
            Self::Idle(hasher) => Ok(hasher),
            Self::Busy(working) => working.await.map_err(|stopped| {
                Failure::Fatal(format!("working out a digest was cut short: {stopped}"))
            }),
        }
    }
}

fn sha256(context: Context) -> [u8; 32] {
    let mut bytes = [0; 32];
    bytes.copy_from_slice(context.finish().as_ref());
    bytes
}

/// The size of the pieces whose digests the digest of Dropbox is made of.
const PIECE: u64 = 4 << 20;

/// The digest of the digests of the pieces of a file: see
/// [`DigestKind::Dropbox`] and [`DigestKind::Md5OfParts`].
struct Pieces {
    /// What kind of digest the pieces have, and all of them together.
    kind: DigestKind,
    /// How many bytes a piece has, except the last.
    each: u64,
    /// Takes the digest of each piece that is whole.
    all: Hasher,
    /// Takes the bytes of the piece that is not.
    piece: Hasher,
    /// How many it has taken.
    taken: u64,
}

impl Pieces {
    fn new(kind: DigestKind, each: u64) -> Self {
        Self {
            kind,
            each: each.max(1),
            all: Hasher::new(kind),
            piece: Hasher::new(kind),
            taken: 0,
        }
    }

    fn update(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let room = usize::try_from(self.each - self.taken).unwrap_or(usize::MAX);
            let (now, later) = bytes.split_at(bytes.len().min(room));
            self.piece.update(now);
            self.taken += now.len() as u64;
            if self.taken == self.each {
                self.end_piece();
            }
            bytes = later;
        }
    }

    fn end_piece(&mut self) {
        let piece = std::mem::replace(&mut self.piece, Hasher::new(self.kind));
        self.all.update(piece.finish().bytes());
        self.taken = 0;
    }

    /// The bytes of the digest, as one of `kind`.
    fn finish(mut self, kind: DigestKind) -> FileDigest {
        if self.taken > 0 {
            self.end_piece();
        }
        let digest = self.all.finish();
        FileDigest::of(kind, digest.bytes()).unwrap_or(digest)
    }
}

/// See [`DigestKind::QuickXor`]. The bytes are laid around a ring of 160
/// bits, each 11 bits on from the one before, and combined where they
/// overlap. The length goes on top of the end.
struct QuickXor {
    /// Every 160th byte is laid at the same bit, so those are combined
    /// here, and laid around the ring once, at the end.
    lanes: [u8; 160],
    length: u64,
}

impl QuickXor {
    fn new() -> Self {
        Self {
            lanes: [0; 160],
            length: 0,
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        let combine = |lanes: &mut [u8], bytes: &[u8]| {
            for (lane, byte) in lanes.iter_mut().zip(bytes) {
                *lane ^= byte;
            }
        };
        let at = usize::try_from(self.length % 160).unwrap_or(0);
        let (first, rest) = bytes.split_at(bytes.len().min(160 - at));
        combine(&mut self.lanes[at..], first);
        for more in rest.chunks(160) {
            combine(&mut self.lanes, more);
        }
        self.length += bytes.len() as u64;
    }

    fn finish(&self) -> [u8; 20] {
        let mut ring = [0; 20];
        for (nth, byte) in self.lanes.iter().enumerate() {
            let bit = nth * 11 % 160;
            let [low, high] = (u16::from(*byte) << (bit % 8)).to_le_bytes();
            ring[bit / 8] ^= low;
            ring[(bit / 8 + 1) % 20] ^= high;
        }
        for (cell, byte) in ring[12..].iter_mut().zip(self.length.to_le_bytes()) {
            *cell ^= byte;
        }
        ring
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [DigestKind; 6] = [
        DigestKind::Blake3,
        DigestKind::Sha256,
        DigestKind::Md5,
        DigestKind::Dropbox,
        DigestKind::QuickXor,
        DigestKind::Md5OfParts(700),
    ];

    fn of(kind: DigestKind, bytes: &[u8]) -> String {
        let mut hasher = Hasher::new(kind);
        hasher.update(bytes);
        hasher.finish().to_string()
    }

    fn some(len: u32) -> Vec<u8> {
        (0..len).map(|n| (n * 7 % 251) as u8).collect()
    }

    /// The digests other programs print of the same bytes.
    #[test]
    fn a_digest_is_what_others_say_it_is() {
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        for (kind, bytes, digest) in [
            (
                DigestKind::Sha256,
                "abc",
                "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (DigestKind::Md5, "", "md5:d41d8cd98f00b204e9800998ecf8427e"),
            (
                DigestKind::Md5,
                "message digest",
                "md5:f96b697d7cb7938d525a2f31aaf161d0",
            ),
            (DigestKind::Dropbox, "", &format!("dropbox:{empty}")),
            // The SHA-256 of the 32 bytes that are the SHA-256 of "abc".
            (
                DigestKind::Dropbox,
                "abc",
                "dropbox:4f8b42c22dd3729b519ba6f68d2da7cc5b2d606d05daed5ad5128cc03e6c6358",
            ),
            (
                DigestKind::QuickXor,
                "",
                &format!("quickxor:{}", "0".repeat(40)),
            ),
            (
                DigestKind::QuickXor,
                "J",
                "quickxor:4a00000000000000000000000100000000000000",
            ),
        ] {
            assert_eq!(of(kind, bytes.as_bytes()), digest, "{kind} of {bytes:?}");
        }
    }

    /// As the bytes are laid around the ring one by one.
    #[test]
    fn the_ring_is_laid_as_its_definition_says() {
        let bytes = some(1000);
        let mut ring = [0_u8; 20];
        for (nth, byte) in bytes.iter().enumerate() {
            for bit in 0..8 {
                let at = (nth * 11 + bit) % 160;
                ring[at / 8] ^= (byte >> bit & 1) << (at % 8);
            }
        }
        ring[12] ^= 0xe8;
        ring[13] ^= 0x03;
        let expected = FileDigest::QuickXor(ring).to_string();
        assert_eq!(of(DigestKind::QuickXor, &bytes), expected);
    }

    #[test]
    fn dropbox_starts_a_piece_after_every_4_mib() {
        let bytes = some(2 * (4 << 20) + 5);
        let mut all = Context::new(&SHA256);
        for piece in bytes.chunks(4 << 20) {
            all.update(ring::digest::digest(&SHA256, piece).as_ref());
        }
        let expected = FileDigest::Dropbox(sha256(all)).to_string();
        assert_eq!(of(DigestKind::Dropbox, &bytes), expected);
        // A file that ends with a piece has no empty one after it.
        let whole = of(DigestKind::Dropbox, &bytes[..4 << 20]);
        let one = ring::digest::digest(&SHA256, &bytes[..4 << 20]);
        let twice = ring::digest::digest(&SHA256, one.as_ref());
        let twice = model::hex::encode(twice.as_ref());
        assert_eq!(whole, format!("dropbox:{twice}"));
    }

    #[test]
    fn the_digest_of_parts_is_that_of_their_digests() {
        let bytes = some(1500);
        let mut all = Md5::default();
        for part in bytes.chunks(700) {
            all.update(Md5::digest(part));
        }
        let mut hasher = Hasher::new(DigestKind::Md5OfParts(700));
        hasher.update(&bytes);
        let md5 = all.finalize().into();
        assert_eq!(hasher.finish(), FileDigest::Md5OfParts { part: 700, md5 });
    }

    #[test]
    fn it_does_not_matter_where_the_bytes_are_cut() {
        let bytes = some((4 << 20) + 700);
        for kind in KINDS {
            let expected = of(kind, &bytes);
            for size in [159, 160, 161, 1 << 20, (4 << 20) - 1, 4 << 20] {
                let mut hasher = Hasher::new(kind);
                bytes.chunks(size).for_each(|part| hasher.update(part));
                assert_eq!(hasher.finish().to_string(), expected, "{kind} {size}");
            }
        }
    }
}
