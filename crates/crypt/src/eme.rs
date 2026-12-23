//! EME: one cipher block as wide as what it is given.
//!
//! Every byte of the result depends on every byte that went in, so two
//! names that begin alike are encrypted to names that have nothing in
//! common. The same name always gives the same result, which is what lets a
//! file be found again.
//!
//! It is the mode of Halevi and Rogaway, "A Parallelizable Enciphering
//! Mode", for 1 to 128 blocks of AES. Encrypting and decrypting are the
//! same steps, with AES used the one way or the other.

use aes::cipher::{BlockDecrypt, BlockEncrypt};
use aes::{Aes256, Block};

/// The size of a block of AES.
pub(crate) const BLOCK: usize = 16;

/// The most blocks EME is for.
const MOST_BLOCKS: usize = 128;

#[derive(Clone, Copy)]
pub(crate) enum Way {
    Encrypt,
    Decrypt,
}

/// Runs EME over `data` with the tweak `tweak`. `None` if `data` is not 1 to
/// 128 whole blocks.
pub(crate) fn transform(
    cipher: &Aes256,
    tweak: [u8; BLOCK],
    data: &[u8],
    way: Way,
) -> Option<Vec<u8>> {
    let (blocks, rest) = data.as_chunks::<BLOCK>();
    if blocks.is_empty() || blocks.len() > MOST_BLOCKS || !rest.is_empty() {
        return None;
    }
    let turn = |block: [u8; BLOCK]| {
        let mut block = Block::from(block);
        match way {
            Way::Encrypt => cipher.encrypt_block(&mut block),
            Way::Decrypt => cipher.decrypt_block(&mut block),
        }
        <[u8; BLOCK]>::from(block)
    };
    // The mask of the first block is twice AES of zero, and that of each
    // block after it is twice the one before. AES is used forwards for it
    // both ways.
    let mut zero = Block::default();
    cipher.encrypt_block(&mut zero);
    let masks: Vec<[u8; BLOCK]> =
        std::iter::successors(Some(twice(zero.into())), |mask| Some(twice(*mask)))
            .take(blocks.len())
            .collect();

    let mut middle: Vec<[u8; BLOCK]> = blocks
        .iter()
        .zip(&masks)
        .map(|(block, mask)| turn(xor(*block, *mask)))
        .collect();
    let before = middle.iter().fold(tweak, |sum, block| xor(sum, *block));
    let after = turn(before);
    let mut spread = xor(before, after);
    let mut first = xor(after, tweak);
    for block in middle.iter_mut().skip(1) {
        spread = twice(spread);
        *block = xor(*block, spread);
        first = xor(first, *block);
    }
    if let Some(block) = middle.first_mut() {
        *block = first;
    }
    Some(
        middle
            .iter()
            .zip(&masks)
            .flat_map(|(block, mask)| xor(turn(*block), *mask))
            .collect(),
    )
}

fn xor(a: [u8; BLOCK], b: [u8; BLOCK]) -> [u8; BLOCK] {
    (u128::from_le_bytes(a) ^ u128::from_le_bytes(b)).to_le_bytes()
}

/// Twice `block`, as a number of the field of 2^128 elements that EME
/// counts in: the first byte is the lowest, and what falls off the end
/// comes back as 135.
fn twice(block: [u8; BLOCK]) -> [u8; BLOCK] {
    let number = u128::from_le_bytes(block);
    // All ones if the highest bit is set, and none if it is not.
    let carried = (number >> 127).wrapping_neg();
    ((number << 1) ^ (carried & 0x87)).to_le_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::KeyInit;

    #[test]
    fn what_was_encrypted_is_decrypted_to_what_it_was() {
        let cipher = Aes256::new(&[7; 32].into());
        for blocks in [1, 2, 3, 127, 128] {
            let data: Vec<u8> = (0..=250).cycle().take(blocks * BLOCK).collect();
            let there = transform(&cipher, [3; BLOCK], &data, Way::Encrypt).unwrap();
            assert_ne!(there, data);
            let back = transform(&cipher, [3; BLOCK], &there, Way::Decrypt).unwrap();
            assert_eq!(back, data, "{blocks} blocks");
            // Under another tweak it is something else.
            assert_ne!(
                transform(&cipher, [4; BLOCK], &there, Way::Decrypt).unwrap(),
                data
            );
        }
    }

    #[test]
    fn a_changed_bit_changes_every_block() {
        let cipher = Aes256::new(&[7; 32].into());
        let mut data = vec![0; 4 * BLOCK];
        let one = transform(&cipher, [0; BLOCK], &data, Way::Encrypt).unwrap();
        data[3 * BLOCK + 5] = 1;
        let other = transform(&cipher, [0; BLOCK], &data, Way::Encrypt).unwrap();
        for block in 0..4 {
            let range = block * BLOCK..(block + 1) * BLOCK;
            assert_ne!(one[range.clone()], other[range], "block {block}");
        }
    }

    #[test]
    fn what_is_not_whole_blocks_is_refused() {
        let cipher = Aes256::new(&[7; 32].into());
        for len in [0, 15, 17, 129 * BLOCK] {
            let data = vec![0; len];
            assert_eq!(
                transform(&cipher, [0; BLOCK], &data, Way::Encrypt),
                None,
                "{len}"
            );
        }
    }
}
