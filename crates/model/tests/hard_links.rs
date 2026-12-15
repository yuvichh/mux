//! The hard-link extension must not change what a swarm serves.
use model::artifact::{
    Artifact, Entry, EntryKind, EntryMetadata, HardLink, Hash, MIN_CHUNK_SIZE, Manifest,
};
use proptest::prelude::*;

fn files(size: u64, count: u32) -> Manifest {
    let mode = EntryMetadata {
        mode: 0o644,
        modified: None,
    };
    let mut entries = vec![(
        Entry {
            path: String::new(),
            kind: EntryKind::Directory,
        },
        mode,
    )];
    let mut chunks = Vec::new();
    for i in 1..=count {
        entries.push((
            Entry {
                path: format!("f{i:03}"),
                kind: EntryKind::File { size },
            },
            mode,
        ));
        chunks.extend(
            (0..size.div_ceil(u64::from(MIN_CHUNK_SIZE))).map(|j| Hash::of(&j.to_le_bytes())),
        );
    }
    Manifest::new("folder", MIN_CHUNK_SIZE, entries, chunks)
}

proptest! {
    #[test]
    fn links_are_pinned_but_do_not_change_content(size in 0u64..20_000, count in 2u32..24, first in 1u32..23) {
        let manifest = files(size, count);
        let first = first.min(count - 1);
        let links: Vec<_> = (first + 1..=count).map(|alias| HardLink { alias, target: first }).collect();
        let plain = Artifact::new(manifest.clone()).unwrap();
        let linked = Artifact::with_hard_links(manifest, links.clone()).unwrap();
        prop_assert_eq!(plain.encoded()[0], 1);
        prop_assert_eq!(linked.encoded()[0], 2);
        prop_assert_eq!(plain.content_id(), linked.content_id());
        prop_assert_ne!(plain.id(), linked.id());
        prop_assert_eq!(plain.layout(), linked.layout());
        let read = Artifact::decode(linked.id(), linked.encoded().to_vec()).unwrap();
        prop_assert_eq!(read.hard_links(), &links);
        let chunks = (0..read.chunk_count()).map(|i| read.chunk_hash(i).unwrap()).collect();
        prop_assert_eq!(read.with_digests(chunks).unwrap(), linked);
    }
}

#[test]
fn even_an_authenticated_table_must_be_valid_and_fully_consumed() {
    let base = Artifact::new(files(0, 4)).unwrap();
    let offset =
        9 + usize::try_from(u64::from_le_bytes(base.encoded()[1..9].try_into().unwrap())).unwrap();
    let frame = |table: &[u8]| {
        let mut bytes = base.encoded().to_vec();
        bytes[0] = 2;
        bytes.extend_from_slice(table);
        let named = [&[2][..], base.content_id().as_bytes(), &bytes[offset..]].concat();
        (Hash::derive("mux 2026 manifest v2", &named), bytes)
    };
    let (id, mut valid) = frame(&[2, 2, 1, 4, 1]);
    let read = Artifact::decode(id, valid.clone()).unwrap();
    assert_eq!(
        read.hard_links(),
        &[
            HardLink {
                alias: 2,
                target: 1
            },
            HardLink {
                alias: 4,
                target: 1
            }
        ]
    );
    // Changing the second target to another valid file still changes the ticket.
    *valid.last_mut().unwrap() = 3;
    assert!(Artifact::decode(id, valid).is_err());
    for table in [
        &[][..],
        &[0],
        &[1, 2],
        &[1, 2, 1, 0],
        &[1, 2, 0],
        &[1, 5, 1],
        &[2, 2, 1, 3, 2],
        &[2, 2, 1, 2, 1],
        &[0xff; 12],
    ] {
        let (id, bytes) = frame(table);
        assert!(Artifact::decode(id, bytes).is_err(), "accepted {table:?}");
    }
}

#[test]
fn invalid_groups_are_not_encodable() {
    let pair = |alias, target| HardLink { alias, target };
    for links in [
        vec![pair(1, 0)],
        vec![pair(2, 2)],
        vec![pair(2, 3)],
        vec![pair(u32::MAX, 1)],
        vec![pair(2, 1), pair(2, 1)],
        vec![pair(3, 1), pair(2, 1)],
        vec![pair(2, 1), pair(3, 2)],
    ] {
        assert!(Artifact::with_hard_links(files(0, 3), links).is_err());
    }
    let bad = |manifest| assert!(Artifact::with_hard_links(manifest, vec![pair(2, 1)]).is_err());
    let mut m = files(0, 2);
    m.content.entries[1].kind = EntryKind::Symlink {
        target: "f002".into(),
    };
    bad(m);
    let mut m = files(0, 2);
    m.content.entries[2].kind = EntryKind::Directory;
    bad(m);
    let mut m = files(5, 2);
    m.metadata.entries[2].mode = 0o600;
    bad(m);
    let mut m = files(5, 2);
    m.content.entries[2].kind = EntryKind::File { size: 4 };
    bad(m);
    let mut m = files(5000, 2);
    m.content.chunks[3] = Hash::of(b"different last chunk");
    bad(m);
}
