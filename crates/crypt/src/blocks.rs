//! The bytes of a file, encrypted and back.
//!
//! An encrypted file begins with eight bytes that say what it is and the 24
//! bytes its nonce starts from, chosen at random for each file. What follows
//! is in blocks, each with its own nonce: that of the file, counted up by
//! the number of the block. [`model::sealed`] says where each block is.

use crate::keys::Keys;
use crypto_secretbox::Tag;
use crypto_secretbox::aead::AeadInPlace;
use model::place::Failure;
use model::sealed::{BLOCK, HEADER, SEALED_BLOCK, TAG};

/// What an encrypted file begins with.
const MAGIC: [u8; 8] = *b"RCLONE\0\0";

/// The number a file's encryption starts from.
pub(crate) type Nonce = [u8; 24];

// The sizes `model` says as offsets into a file are small enough to be
// sizes of something in memory.
#[allow(
    clippy::cast_possible_truncation,
    reason = "none of these is larger than 65,552"
)]
const SIZES: (usize, usize, usize, usize) = (
    HEADER as usize,
    BLOCK as usize,
    TAG as usize,
    SEALED_BLOCK as usize,
);
pub(crate) const HEADER_LEN: usize = SIZES.0;
pub(crate) const BLOCK_LEN: usize = SIZES.1;
const TAG_LEN: usize = SIZES.2;
pub(crate) const SEALED_LEN: usize = SIZES.3;

/// What the encrypted form of a file whose nonce is `nonce` begins with.
pub(crate) fn header(nonce: Nonce) -> [u8; HEADER_LEN] {
    let mut header = [0; HEADER_LEN];
    header[..MAGIC.len()].copy_from_slice(&MAGIC);
    header[MAGIC.len()..].copy_from_slice(&nonce);
    header
}

/// The nonce in `header`, the first bytes of an encrypted file. `None` if
/// they are not those of one.
pub(crate) fn nonce_in(header: &[u8]) -> Option<Nonce> {
    header.strip_prefix(&MAGIC)?.try_into().ok()
}

/// The nonce of block `index` of a file whose nonce is `nonce`: that many
/// more, as a number whose first byte is the lowest.
fn nonce_of(mut nonce: Nonce, index: u64) -> Nonce {
    let mut carried = index;
    for part in nonce.as_chunks_mut::<8>().0 {
        let (sum, over) = u64::from_le_bytes(*part).overflowing_add(carried);
        *part = sum.to_le_bytes();
        carried = u64::from(over);
    }
    nonce
}

/// Encrypts `opened`, what the blocks of a file from number `first` on
/// hold. Only the last of them may hold less than a whole block does.
pub(crate) fn seal(
    keys: &Keys,
    nonce: Nonce,
    first: u64,
    opened: &[u8],
) -> Result<Vec<u8>, Failure> {
    let mut sealed = Vec::with_capacity(opened.len() + opened.len().div_ceil(BLOCK_LEN) * TAG_LEN);
    for (index, block) in (first..).zip(opened.chunks(BLOCK_LEN)) {
        let start = sealed.len();
        sealed.extend_from_slice(&[0; TAG_LEN]);
        sealed.extend_from_slice(block);
        let (tag, bytes) = sealed[start..].split_at_mut(TAG_LEN);
        let made = keys
            .bytes
            .encrypt_in_place_detached(&nonce_of(nonce, index).into(), &[], bytes)
            .map_err(|_| Failure::Fatal(format!("Block {index} cannot be encrypted.")))?;
        tag.copy_from_slice(&made);
    }
    Ok(sealed)
}

/// Decrypts `sealed`, the blocks of a file from number `first` on. `None`
/// if one of them is not as it was when it was encrypted with these keys.
pub(crate) fn open(keys: &Keys, nonce: Nonce, first: u64, sealed: &[u8]) -> Option<Vec<u8>> {
    let mut opened = Vec::with_capacity(sealed.len());
    for (index, block) in (first..).zip(sealed.chunks(SEALED_LEN)) {
        let (tag, bytes) = block.split_at_checked(TAG_LEN)?;
        let start = opened.len();
        opened.extend_from_slice(bytes);
        keys.bytes
            .decrypt_in_place_detached(
                &nonce_of(nonce, index).into(),
                &[],
                &mut opened[start..],
                Tag::from_slice(tag),
            )
            .ok()?;
    }
    Some(opened)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: Nonce = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
    ];

    /// The files of `TestEncryptData` of rclone, whose keys are all zeros.
    #[test]
    fn bytes_are_encrypted_as_rclone_encrypts_them() {
        let keys = Keys::zero();
        let start = header(FIRST);
        assert_eq!(start[..8], [0x52, 0x43, 0x4c, 0x4f, 0x4e, 0x45, 0, 0]);
        assert_eq!(nonce_in(&start), Some(FIRST));
        assert_eq!(seal(&keys, FIRST, 0, &[]).unwrap(), []);
        assert_eq!(
            seal(&keys, FIRST, 0, &[1]).unwrap(),
            [
                0x09, 0x5b, 0x44, 0x6c, 0xd6, 0x23, 0x7b, 0xbc, 0xb0, 0x8d, 0x09, 0xfb, 0x52, 0x4c,
                0xe5, 0x65, 0xaa,
            ]
        );
        let sixteen: Vec<u8> = (1..=16).collect();
        assert_eq!(
            seal(&keys, FIRST, 0, &sixteen).unwrap(),
            [
                0xb9, 0xc4, 0x55, 0x2a, 0x27, 0x10, 0x06, 0x29, 0x18, 0x96, 0x0a, 0x3e, 0x60, 0x8c,
                0x29, 0xb9, 0xaa, 0x8a, 0x5e, 0x1e, 0x16, 0x5b, 0x6d, 0x07, 0x5d, 0xe4, 0xe9, 0xbb,
                0x36, 0x7f, 0xd6, 0xd4,
            ]
        );
    }

    /// From `TestNonceIncrement` and `TestNonceAdd`.
    #[test]
    fn a_nonce_is_counted_up_from_its_first_byte() {
        let with = |bytes: &[u8]| -> Nonce {
            std::array::from_fn(|i| bytes.get(i).copied().unwrap_or_default())
        };
        for full in 0..24 {
            let mut after = vec![0; full];
            after.push(1);
            assert_eq!(nonce_of(with(&vec![0xff; full]), 1), with(&after));
        }
        assert_eq!(nonce_of([0xff; 24], 1), [0; 24]);
        assert_eq!(nonce_of(with(&[0xff]), 0xff), with(&[0xfe, 1]));
        let mut most = vec![0xfe];
        most.extend([0xff; 7]);
        most.push(1);
        assert_eq!(nonce_of(with(&[0xff; 8]), u64::MAX), with(&most));
        assert_eq!(nonce_of(FIRST, 0), FIRST);
    }

    #[test]
    fn blocks_come_back_as_they_were_from_wherever_they_are_read() {
        let keys = Keys::zero();
        let bytes: Vec<u8> = (0..=250).cycle().take(2 * BLOCK_LEN + 9).collect();
        let sealed = seal(&keys, FIRST, 0, &bytes).unwrap();
        assert_eq!(sealed.len(), 2 * SEALED_LEN + 9 + TAG_LEN);
        assert_eq!(open(&keys, FIRST, 0, &sealed).unwrap(), bytes);
        assert_eq!(
            open(&keys, FIRST, 1, &sealed[SEALED_LEN..]).unwrap(),
            bytes[BLOCK_LEN..]
        );
        assert_eq!(
            seal(&keys, FIRST, 1, &bytes[BLOCK_LEN..]).unwrap(),
            sealed[SEALED_LEN..]
        );
    }

    #[test]
    fn a_block_that_is_not_as_it_was_is_not_opened() {
        let keys = Keys::zero();
        let sealed = seal(&keys, FIRST, 0, b"beach").unwrap();
        for at in 0..sealed.len() {
            let mut changed = sealed.clone();
            changed[at] ^= 1;
            assert_eq!(open(&keys, FIRST, 0, &changed), None, "byte {at}");
        }
        // In another place of the file, cut off, or with another password.
        assert_eq!(open(&keys, FIRST, 1, &sealed), None);
        assert_eq!(open(&keys, FIRST, 0, &sealed[..sealed.len() - 1]), None);
        assert_eq!(open(&keys, FIRST, 0, &sealed[..7]), None);
        let others = Keys::from_password("potato", "").unwrap();
        assert_eq!(open(&others, FIRST, 0, &sealed), None);
        assert_eq!(nonce_in(b"RCLONE\0\x01........................"), None);
        assert_eq!(nonce_in(b"RCLONE\0\0short"), None);
    }
}
