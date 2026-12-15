//! A manifest arrives from another machine before anything is known about
//! it. Whatever the bytes are, decoding and validating must not panic, and a
//! manifest that is accepted must be safe to act on.

#![no_main]

use libfuzzer_sys::fuzz_target;
use model::artifact::path::{depth, is_safe_path, is_safe_target, parent_len};
use model::artifact::{
    Artifact, Entry, EntryKind, EntryMetadata, Hash, MIN_CHUNK_SIZE, Manifest, is_safe_component,
};
use std::collections::BTreeSet;
use std::sync::LazyLock;

// Exercise arbitrary table bytes behind a valid header, content and ticket
// hash. A raw mutation of a frame would stop at the hash check instead.
fn check_extension(data: &[u8]) {
    static BASE: LazyLock<Artifact> = LazyLock::new(|| {
        let entries = (0..=8)
            .map(|i| {
                let entry = if i == 0 {
                    Entry {
                        path: String::new(),
                        kind: EntryKind::Directory,
                    }
                } else {
                    Entry {
                        path: i.to_string(),
                        kind: EntryKind::File { size: 0 },
                    }
                };
                (
                    entry,
                    EntryMetadata {
                        mode: 0o644,
                        modified: None,
                    },
                )
            })
            .collect();
        Artifact::new(Manifest::new("files", MIN_CHUNK_SIZE, entries, vec![])).unwrap()
    });
    let mut frame = BASE.encoded().to_vec();
    let offset = 9 + u64::from_le_bytes(frame[1..9].try_into().unwrap()) as usize;
    if let Some((&5, table)) = data.split_first() {
        frame[0] = 5;
        frame.push(0);
        frame.extend_from_slice(table);
        frame.extend_from_slice(&[0, 0]);
        let named = [&[5][..], BASE.content_id().as_bytes(), &frame[offset..]].concat();
        if let Ok(read) = Artifact::decode(Hash::derive("mux 2026 manifest v5", &named), frame) {
            let acls = read.acls().unwrap();
            let mut count = 0;
            for i in 0..read.entries().len() {
                if let Some(row) = acls.at(i) {
                    count += 1;
                    assert!(row.access.len() <= 65536 && row.defaults.len() <= 65536);
                    assert!(!row.access.is_empty() || !row.defaults.is_empty());
                    assert!(i == 0 || row.defaults.is_empty());
                }
            }
            assert_eq!(count, acls.count());
        }
        return;
    }
    // Supply a valid count and eight numeric rows, mutating the final row
    // and the optional attributes. Recompute the ticket hash every time.
    if let Some((&4, table)) = data.split_first() {
        frame[0] = 4;
        frame.extend_from_slice(&[0, 9]);
        for _ in 0..8 {
            frame.extend_from_slice(&[1, 0, 0, 0, 0]);
        }
        frame.extend_from_slice(table);
        let named = [&[4][..], BASE.content_id().as_bytes(), &frame[offset..]].concat();
        if let Ok(read) = Artifact::decode(Hash::derive("mux 2026 manifest v4", &named), frame) {
            let rows = read.owners().unwrap();
            assert_eq!(rows.count(), 9);
            for row in rows.0.iter().flatten() {
                for account in [&row.user, &row.group] {
                    assert_ne!(account.id, u32::MAX);
                    if let Some(name) = &account.name {
                        assert!((1..=255).contains(&name.len()) && !name.contains('\0'));
                    }
                }
            }
        }
        return;
    }
    // Exercise earlier metadata extensions with valid base content. Version 3
    // starts with a zero-length hard-link table before the mutated rows.
    if let Some((&3, table)) = data.split_first() {
        frame[0] = 3;
        frame.push(0);
        frame.extend_from_slice(table);
        let named = [&[3][..], BASE.content_id().as_bytes(), &frame[offset..]].concat();
        if let Ok(read) = Artifact::decode(Hash::derive("mux 2026 manifest v3", &named), frame) {
            let attrs = read.attributes().unwrap();
            let mut count = 0;
            for i in 0..read.entries().len() {
                let rows = attrs.at(i);
                count += rows.len();
                assert!(rows.windows(2).all(|w| w[0].name < w[1].name));
                for row in rows {
                    assert!(row.name.starts_with(b"user.") && !row.name.contains(&0));
                    assert!((6..=255).contains(&row.name.len()));
                    assert!(row.value.len() <= 65_536);
                }
            }
            assert_eq!(count, attrs.len());
        }
        return;
    }
    frame[0] = 2;
    frame.extend_from_slice(data);
    let named = [&[2][..], BASE.content_id().as_bytes(), &frame[offset..]].concat();
    if let Ok(read) = Artifact::decode(Hash::derive("mux 2026 manifest v2", &named), frame) {
        assert_eq!(read.content_id(), BASE.content_id());
        let mut previous = 0;
        let mut aliases = BTreeSet::new();
        assert!(!read.hard_links().is_empty());
        for row in read.hard_links() {
            assert!(row.alias > previous && row.alias <= 8);
            assert!((1..row.alias).contains(&row.target));
            assert!(!aliases.contains(&row.target));
            aliases.insert(row.alias);
            previous = row.alias;
        }
    }
}

fuzz_target!(|data: &[u8]| {
    check_extension(data);
    let Ok(manifest) = postcard::from_bytes::<Manifest>(data) else {
        return;
    };
    if manifest.validate().is_err() {
        return;
    }

    // Accepted: nothing may leave the destination directory. Every path is
    // made of plain names, lies in a directory of the artifact (so not under
    // a file or behind a link), and no two are the same. A link points
    // inside the artifact.
    assert!(is_safe_component(&manifest.metadata.name));
    let entries = manifest.content.entries.clone();
    assert!(entries[0].path.is_empty());
    assert!(!matches!(entries[0].kind, EntryKind::Symlink { .. }));
    let mut directories = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for entry in &entries {
        let path = entry.path.as_bytes();
        assert!(seen.insert(path), "{:?} is listed twice", entry.path);
        if !path.is_empty() {
            assert!(is_safe_path(path), "{:?}", entry.path);
            assert!(
                directories.contains(&path[..parent_len(path)]),
                "{:?} is not in a directory",
                entry.path
            );
        }
        match &entry.kind {
            EntryKind::File { .. } => {}
            EntryKind::Directory => {
                directories.insert(path);
            }
            EntryKind::Symlink { target } => {
                assert!(is_safe_target(target.as_bytes(), depth(path)));
            }
        }
    }
    assert_eq!(manifest.metadata.entries.len(), entries.len());

    let chunk_size = manifest.content.chunk_size;
    let Ok(artifact) = Artifact::new(manifest) else {
        return;
    };

    // Every chunk lies inside its file, and the chunks of each file follow
    // one another without a gap.
    let mut covered = 0u64;
    for index in 0..artifact.chunk_count() {
        let chunk = artifact.locate(index).expect("index is in range");
        let size = entries[chunk.file].size();
        assert!(chunk.len > 0 && chunk.len <= chunk_size);
        assert!(chunk.offset + u64::from(chunk.len) <= size);
        assert!(artifact.file_chunks(chunk.file).contains(&index));
        covered += u64::from(chunk.len);
    }
    assert_eq!(covered, artifact.total_size());
    assert!(artifact.locate(artifact.chunk_count()).is_none());

    // What was accepted decodes again to the same artifact.
    let again = Artifact::decode(artifact.id(), artifact.encoded().to_vec())
        .expect("an artifact's own encoding decodes");
    assert_eq!(again, artifact);
});
