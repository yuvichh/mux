//! Sources read through their encryption, against what they hold.

use crate::blocks::{self, BLOCK_LEN, Nonce};
use crate::{Keys, Kind, Opened, Sealed};
use engine::conformance::{Memory, Sample, check_source};
use model::artifact::{Artifact, EntryKind, Hash, MIN_CHUNK_SIZE, Manifest};
use model::place::{Arrived, Failure, Source};
use proptest::prelude::*;
use std::sync::Arc;

fn keys() -> Arc<Keys> {
    Arc::new(Keys::zero())
}

/// A tree with files that end on either side of the edge of a block, and on
/// it. The names are encrypted to names in another order.
fn sample() -> Sample {
    Sample::of(&[
        ("", None),
        ("a", Some(0)),
        ("b", Some(1)),
        ("c", None),
        ("c/one-less", Some(BLOCK_LEN - 1)),
        ("c/one-more", Some(BLOCK_LEN + 1)),
        ("c/sub", None),
        ("c/sub/whole", Some(BLOCK_LEN)),
        ("d-v2001-02-03-040506-123.txt", Some(3 * BLOCK_LEN + 5)),
        ("empty", None),
    ])
    .unwrap()
}

fn held(sample: &Sample) -> Arc<Memory> {
    let tree = sample.artifact.tree().clone();
    Arc::new(Memory::holding(tree, &sample.files).unwrap())
}

/// What `sealed` says it holds, with the bytes it should have: `files`
/// encrypted in one go, each with the nonce that is given for it.
async fn encrypted(sealed: &Sealed, sample: &Sample) -> Sample {
    let described = sealed.describe().await.unwrap();
    let plain = sample.artifact.tree().entries();
    let files: Vec<Vec<u8>> = described
        .entries
        .iter()
        .zip(&described.known)
        .map(|((entry, _), known)| {
            if !entry.is_file() {
                return Vec::new();
            }
            let path = Keys::zero().open_path(&entry.path, Kind::File).unwrap();
            let place = plain.iter().position(|e| e.path == path).unwrap();
            let nonce: Nonce = known.validator.as_slice().try_into().unwrap();
            let mut bytes = blocks::header(nonce).to_vec();
            bytes.extend(blocks::seal(&Keys::zero(), nonce, 0, &sample.files[place]).unwrap());
            bytes
        })
        .collect();
    let digests = files
        .iter()
        .flat_map(|bytes| bytes.chunks(MIN_CHUNK_SIZE as usize).map(Hash::of))
        .collect();
    let manifest = Manifest::new(described.name, MIN_CHUNK_SIZE, described.entries, digests);
    Sample {
        artifact: Arc::new(Artifact::new(manifest).unwrap()),
        files,
    }
}

#[tokio::test]
async fn a_source_is_read_encrypted_and_decrypted_as_any_other_is() {
    let sample = sample();
    let (sealed, links) = Sealed::new(held(&sample), keys()).await.unwrap();
    assert_eq!(links, Vec::<String>::new());
    let there = encrypted(&sealed, &sample).await;
    assert_eq!(
        there.artifact.tree().name(),
        keys().seal_name("sample", Kind::Folder).unwrap()
    );
    check_source(&sealed, &there).await.unwrap();

    let (opened, left_out) = Opened::new(held(&there), keys(), Some("sample"))
        .await
        .unwrap();
    assert!(left_out.strange.is_empty() && left_out.cut_off.is_empty());
    check_source(&opened, &sample).await.unwrap();
}

#[tokio::test]
async fn one_file_is_read_encrypted_and_decrypted() {
    let sample = Sample::of(&[("", Some(BLOCK_LEN + 9))]).unwrap();
    let (sealed, _) = Sealed::new(held(&sample), keys()).await.unwrap();
    let there = encrypted(&sealed, &sample).await;
    check_source(&sealed, &there).await.unwrap();
    let (opened, _) = Opened::new(held(&there), keys(), Some("sample"))
        .await
        .unwrap();
    check_source(&opened, &sample).await.unwrap();
}

/// The first thing read of a file may be a part from its middle. Its nonce
/// is then fetched for it.
#[tokio::test]
async fn a_file_can_be_read_from_the_middle_first() {
    let sample = sample();
    let (sealed, _) = Sealed::new(held(&sample), keys()).await.unwrap();
    let there = encrypted(&sealed, &sample).await;
    let (opened, _) = Opened::new(held(&there), keys(), Some("sample"))
        .await
        .unwrap();
    let file = 8;
    let from = 2 * BLOCK_LEN + 3;
    let read = opened.read(file, from as u64, 40).await.unwrap();
    assert_eq!(read, sample.files[file][from..from + 40]);
}

/// No two files may have a nonce in common, nor a file and the same file in
/// another run: whoever has both would learn where the two differ.
#[tokio::test]
async fn every_file_has_a_nonce_of_its_own_every_time() {
    let sample = sample();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..2 {
        let (sealed, _) = Sealed::new(held(&sample), keys()).await.unwrap();
        for known in sealed.describe().await.unwrap().known {
            assert_eq!((known.digest, known.hint), (None, None));
            assert!(seen.insert(known.validator));
        }
    }
    assert_eq!(seen.len(), 2 * sample.files.len());
}

/// A tree of `entries`, encrypted names and all.
fn stored(entries: &[(&str, Vec<u8>)]) -> Arc<Memory> {
    let mut listed: Vec<(&str, Option<usize>)> = vec![("", None)];
    listed.extend(
        entries
            .iter()
            .map(|(path, bytes)| (*path, Some(bytes.len()))),
    );
    let mut order: Vec<usize> = (0..listed.len()).collect();
    order.sort_by_key(|at| listed[*at].0);
    let listed: Vec<_> = order.iter().map(|at| listed[*at]).collect();
    let files: Vec<Vec<u8>> = order
        .iter()
        .map(|at| {
            at.checked_sub(1)
                .map_or_else(Vec::new, |at| entries[at].1.clone())
        })
        .collect();
    let tree = Sample::of(&listed).unwrap().artifact.tree().clone();
    Arc::new(Memory::holding(tree, &files).unwrap())
}

#[tokio::test]
async fn what_is_not_an_encrypted_file_is_left_out_or_refused() {
    let name = |name| keys().seal_name(name, Kind::File).unwrap();
    let nonce = [9; 24];
    let whole = [
        blocks::header(nonce).to_vec(),
        blocks::seal(&keys(), nonce, 0, b"sand").unwrap(),
    ]
    .concat();
    let mut damaged = whole.clone();
    damaged[50] ^= 1;
    let mut other = whole.clone();
    other[0] = b'X';
    let (good, bad, odd, cut) = (name("good"), name("bad"), name("odd"), name("cut"));
    let shouted = good.to_uppercase();
    let place = stored(&[
        (".DS_Store", b"x".to_vec()),
        (&good, whole.clone()),
        (&shouted, whole.clone()),
        (&bad, damaged),
        (&odd, other),
        (&cut, whole[..40].to_vec()),
    ]);
    let (opened, left_out) = Opened::new(place, keys(), Some("vault")).await.unwrap();
    // Of two names that say the same, the first in order is used.
    assert_eq!(left_out.strange, [".DS_Store", good.as_str()]);
    assert_eq!(left_out.cut_off, ["cut"]);
    let described = opened.describe().await.unwrap();
    assert_eq!(described.name, "vault");
    let paths: Vec<&str> = described
        .entries
        .iter()
        .map(|(e, _)| e.path.as_str())
        .collect();
    assert_eq!(paths, ["", "bad", "good", "odd"]);
    assert_eq!(opened.read(2, 0, 4).await.unwrap(), b"sand");
    for file in [1, 3] {
        let refused = opened.read(file, 0, 4).await.unwrap_err();
        assert!(matches!(refused, Failure::Corrupt(_)), "{refused}");
        assert!(refused.to_string().contains(paths[file]), "{refused}");
    }
    // Past the end, and of what is no file.
    assert!(opened.open(2, 3, 2).await.is_err());
    assert!(opened.open(0, 0, 1).await.is_err());
    assert!(opened.open(9, 0, 1).await.is_err());
}

#[tokio::test]
async fn a_name_too_long_to_encrypt_is_refused_by_name() {
    let long = "x".repeat(144);
    let sample = Sample::of(&[("", None), (&long, Some(1))]).unwrap();
    let refused = Sealed::new(held(&sample), keys()).await.unwrap_err();
    assert!(
        refused.to_string().contains("room for 143 bytes"),
        "{refused}"
    );
}

#[tokio::test]
async fn links_are_left_out_and_said() {
    let sample = Sample::of(&[("", None), ("a", Some(1))]).unwrap();
    let mut entries = sample.artifact.tree().entries().to_vec();
    entries.push(model::artifact::Entry {
        path: "link".into(),
        kind: EntryKind::Symlink { target: "a".into() },
    });
    let metadata = sample.artifact.tree().metadata(1).unwrap();
    let entries = entries.into_iter().map(|entry| (entry, metadata)).collect();
    let digests = vec![Hash::of(&sample.files[1])];
    let manifest = Manifest::new("sample", MIN_CHUNK_SIZE, entries, digests);
    let tree = Artifact::new(manifest).unwrap().tree().clone();
    let source = Arc::new(Memory::new(tree));
    let (sealed, links) = Sealed::new(source, keys()).await.unwrap();
    assert_eq!(links, ["link"]);
    assert_eq!(sealed.describe().await.unwrap().entries.len(), 2);
}

/// Bytes are counted as they arrive, and never more than were asked for,
/// though whole blocks are read for them.
#[tokio::test]
async fn what_arrives_is_counted_as_what_was_asked_for() {
    let sample = Sample::of(&[("", Some(2 * BLOCK_LEN))]).unwrap();
    let (sealed, _) = Sealed::new(held(&sample), keys()).await.unwrap();
    let arrived = Arrived::default();
    let mut reader = sealed.open(0, 0, 100).await.unwrap();
    reader.read(40, &arrived).await.unwrap();
    assert_eq!(arrived.so_far(), 40);
    reader.read(60, &arrived).await.unwrap();
    assert_eq!(arrived.so_far(), 100);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Any part of either form is that part of the whole of it.
    #[test]
    fn any_range_reads_as_it_should(
        size in 1usize..3 * BLOCK_LEN,
        from in 0.0..1.0f64,
        part in 0.0..1.0f64,
        pieces in 1u32..5,
    ) {
        let cut = |of: usize, share: f64| {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a share of a small number"
            )]
            let part = (of as f64 * share) as usize;
            part
        };
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(async {
            let sample = Sample::of(&[("", Some(size))]).unwrap();
            let (sealed, _) = Sealed::new(held(&sample), keys()).await.unwrap();
            let there = encrypted(&sealed, &sample).await;
            let (opened, _) = Opened::new(held(&there), keys(), Some("sample")).await.unwrap();
            let forms: [(&dyn Source, &[u8]); 2] =
                [(&sealed, &there.files[0]), (&opened, &sample.files[0])];
            for (source, bytes) in forms {
                let offset = cut(bytes.len(), from);
                let len = 1 + cut(bytes.len() - offset - 1, part);
                let mut reader = source.open(0, offset as u64, len as u64).await.unwrap();
                let mut read = Vec::new();
                for piece in 0..pieces {
                    let left = len - read.len();
                    let take = if piece + 1 == pieces { left } else { left / 2 };
                    let take = u32::try_from(take).unwrap();
                    read.extend(reader.read(take, &Arrived::default()).await.unwrap());
                }
                assert_eq!(read, bytes[offset..offset + len]);
                assert!(reader.read(1, &Arrived::default()).await.is_err());
            }
        });
    }
}
