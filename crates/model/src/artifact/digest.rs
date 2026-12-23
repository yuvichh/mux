use super::Hash;
use crate::hex;
use alloc::format;
use alloc::string::String;
use core::fmt;
use core::str::FromStr;

/// A kind of digest of a whole file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DigestKind {
    /// BLAKE3, as `b3sum` prints it.
    Blake3,
    /// SHA-256, as `sha256sum` prints it.
    Sha256,
    /// MD5, as `md5sum` prints it. It tells damaged bytes from right ones.
    /// Someone who wants two files with one MD5 can make them.
    Md5,
    /// What Dropbox has of a file: the SHA-256 of the SHA-256 of each piece
    /// of 4 MiB.
    Dropbox,
    /// What `OneDrive` has of a file, its quickXorHash. As with MD5, two
    /// files that have the same can be made.
    QuickXor,
    /// What S3 has of an object that was sent in parts of so many bytes, the
    /// last perhaps fewer: the MD5 of the MD5s of the parts. Nobody gives it
    /// as a digest, so it is not read as one.
    Md5OfParts(u64),
}

/// Every kind, with how it is written before the colon and how many bytes
/// it has.
const KINDS: [(DigestKind, &str, usize); 5] = [
    (DigestKind::Blake3, "blake3", 32),
    (DigestKind::Sha256, "sha256", 32),
    (DigestKind::Md5, "md5", 16),
    (DigestKind::Dropbox, "dropbox", 32),
    (DigestKind::QuickXor, "quickxor", 20),
];

const SHAPE: &str = "A digest is written `blake3:`, `sha256:` or `dropbox:` and then 64 hex \
                     characters, `md5:` and then 32, or `quickxor:` and then 40.";

impl fmt::Display for DigestKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Self::Md5OfParts(bytes) = self {
            return write!(f, "md5 of parts of {bytes} bytes");
        }
        let known = KINDS.iter().find(|(kind, ..)| kind == self);
        f.write_str(known.map_or("", |(_, name, _)| name))
    }
}

/// The digest of a whole file, as a person or a server gives it: the kind
/// of digest, then its bytes.
///
/// It is written as its kind, a colon and its bytes in hex, such as
/// `sha256:<64 hex characters>`. It says nothing about chunks, so it can
/// only be checked once every byte of the file has arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileDigest {
    /// See [`DigestKind::Blake3`].
    Blake3(Hash),
    /// See [`DigestKind::Sha256`].
    Sha256([u8; 32]),
    /// See [`DigestKind::Md5`].
    Md5([u8; 16]),
    /// See [`DigestKind::Dropbox`].
    Dropbox([u8; 32]),
    /// See [`DigestKind::QuickXor`].
    QuickXor([u8; 20]),
    /// See [`DigestKind::Md5OfParts`].
    Md5OfParts {
        /// How many bytes a part has.
        part: u64,
        /// The MD5 of the MD5s.
        md5: [u8; 16],
    },
}

impl FileDigest {
    /// The digest of `kind` with these bytes. `None` if a digest of that
    /// kind does not have so many.
    pub fn of(kind: DigestKind, bytes: &[u8]) -> Option<Self> {
        Some(match kind {
            DigestKind::Blake3 => Self::Blake3(Hash::from_bytes(bytes.try_into().ok()?)),
            DigestKind::Sha256 => Self::Sha256(bytes.try_into().ok()?),
            DigestKind::Md5 => Self::Md5(bytes.try_into().ok()?),
            DigestKind::Dropbox => Self::Dropbox(bytes.try_into().ok()?),
            DigestKind::QuickXor => Self::QuickXor(bytes.try_into().ok()?),
            DigestKind::Md5OfParts(part) => Self::Md5OfParts {
                part,
                md5: bytes.try_into().ok()?,
            },
        })
    }

    /// The kind of digest it is.
    pub fn kind(&self) -> DigestKind {
        match self {
            Self::Blake3(_) => DigestKind::Blake3,
            Self::Sha256(_) => DigestKind::Sha256,
            Self::Md5(_) => DigestKind::Md5,
            Self::Dropbox(_) => DigestKind::Dropbox,
            Self::QuickXor(_) => DigestKind::QuickXor,
            Self::Md5OfParts { part, .. } => DigestKind::Md5OfParts(*part),
        }
    }

    /// The bytes of the digest: at least 16.
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Blake3(hash) => hash.as_bytes(),
            Self::Sha256(bytes) | Self::Dropbox(bytes) => bytes,
            Self::Md5(md5) | Self::Md5OfParts { md5, .. } => md5,
            Self::QuickXor(bytes) => bytes,
        }
    }
}

impl fmt::Display for FileDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.kind(), hex::encode(self.bytes()))
    }
}

impl FromStr for FileDigest {
    type Err = String;

    /// The error is a sentence that says what to type instead.
    fn from_str(text: &str) -> Result<Self, String> {
        let (name, digits) = text
            .split_once(':')
            .ok_or_else(|| format!("{text:?} does not say what kind of digest it is. {SHAPE}"))?;
        let known = KINDS
            .iter()
            .find(|(_, known, _)| known.eq_ignore_ascii_case(name));
        let (kind, _, len) =
            known.ok_or_else(|| format!("{name:?} is not a kind of digest mux checks. {SHAPE}"))?;
        hex::decode(digits)
            .and_then(|bytes| Self::of(*kind, &bytes))
            .ok_or_else(|| format!("{digits:?} is not {} hex characters. {SHAPE}", 2 * len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digest_prints_as_its_kind_and_its_hex() {
        let blake3 = FileDigest::Blake3(Hash::from_bytes([0xab; 32]));
        assert_eq!(blake3.to_string(), format!("blake3:{}", "ab".repeat(32)));
        let sha256 = FileDigest::Sha256([0x01; 32]);
        assert_eq!(sha256.to_string(), format!("sha256:{}", "01".repeat(32)));
        let md5 = FileDigest::Md5([0x02; 16]);
        assert_eq!(md5.to_string(), format!("md5:{}", "02".repeat(16)));
        assert_eq!(blake3.bytes(), &[0xab; 32]);
    }

    #[test]
    fn every_kind_is_read_as_it_is_written_and_has_its_length() {
        for (kind, name, len) in KINDS {
            let digest = FileDigest::of(kind, &vec![0x5a; len]).unwrap();
            assert_eq!(digest.kind(), kind);
            assert_eq!(digest.bytes(), vec![0x5a; len]);
            assert_eq!(digest.to_string(), format!("{name}:{}", "5a".repeat(len)));
            assert_eq!(digest.to_string().parse(), Ok(digest));
            for wrong in [0, len - 1, len + 1] {
                assert_eq!(FileDigest::of(kind, &vec![0; wrong]), None);
                let refused = format!("{name}:{}", "5a".repeat(wrong)).parse::<FileDigest>();
                let hint = format!("is not {} hex characters", 2 * len);
                assert!(refused.unwrap_err().contains(&hint), "{name}");
            }
            assert!(SHAPE.contains(&format!("`{name}:`")), "{name}");
        }
    }

    #[test]
    fn the_kind_may_be_in_capitals_and_the_hex_too() {
        let text = format!("SHA256:{}", "AB".repeat(32));
        assert_eq!(text.parse(), Ok(FileDigest::Sha256([0xab; 32])));
    }

    #[test]
    fn what_is_not_a_digest_says_what_one_looks_like() {
        for (text, hint) in [
            ("abcd", "does not say what kind"),
            ("md5:abcd", "not 32 hex characters"),
            ("sha256:zz", "not 64 hex characters"),
            (&format!("crc32:{}", "ab".repeat(4)), "not a kind of digest"),
        ] {
            let refused = text.parse::<FileDigest>().unwrap_err();
            assert!(refused.contains(hint), "{text}: {refused}");
            assert!(refused.contains(SHAPE), "{refused}");
        }
    }
}
