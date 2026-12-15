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
    fn acls_are_pinned_and_survive_selection(name in "[a-z]{1,24}", allow in any::<bool>(), with_attrs in any::<bool>(), with_owners in any::<bool>()) {
        use model::artifact::{Account, Acl, AclKind, Acls, Attributes, Owner, Owners};
        let manifest = files(42, 3);
        let plain = Artifact::new(manifest.clone()).unwrap();
        let action = if allow { "allow" } else { "deny" };
        let mut table = Acls::new(AclKind::Darwin);
        let row = Acl { access: format!("{action}::user:{name}:read\n").into_bytes(), defaults: Vec::new() };
        table.push(2, row.clone()).unwrap();
        table.push(3, row.clone()).unwrap();
        let attrs = with_attrs.then(Attributes::default);
        let account = Account { id: 42, name: None };
        let owners = with_owners.then(|| Owners(vec![Some(Owner { user: account.clone(), group: account }); 4]));
        let artifact = Artifact::with_acls(manifest, vec![HardLink { alias: 3, target: 2 }], attrs, owners, Some(table.clone())).unwrap();
        prop_assert_eq!(artifact.encoded()[0], 5);
        prop_assert_ne!(artifact.id(), plain.id());
        prop_assert_eq!(artifact.content_id(), plain.content_id());
        let read = Artifact::decode(artifact.id(), artifact.encoded().to_vec()).unwrap();
        prop_assert_eq!(read.acls(), Some(&table));
        prop_assert_eq!(read, artifact);
        let part = table.selected(&[0,3]);
        prop_assert_eq!(part.at(1), Some(&row));
        prop_assert_eq!(part.count(), 1);
    }

    #[test]
    fn ownership_round_trips_without_changing_the_swarm(uid in 0..u32::MAX, gid in 0..u32::MAX, name in "[a-z]{1,32}", with_attrs in any::<bool>()) {
        use model::artifact::{Account, Attributes, Owner, Owners};
        let manifest = files(4097, 2);
        let plain = Artifact::new(manifest.clone()).unwrap();
        let owner = Owner { user: Account { id: uid, name: Some(name) }, group: Account { id: gid, name: None } };
        let owners = Owners(vec![Some(owner); 3]);
        let attrs = with_attrs.then(Attributes::default);
        let linked = Artifact::with_owners(manifest, vec![HardLink { alias: 2, target: 1 }], attrs, Some(owners.clone())).unwrap();
        prop_assert_eq!(linked.encoded()[0], 4);
        prop_assert_eq!(linked.content_id(), plain.content_id());
        prop_assert_ne!(linked.id(), plain.id());
        let decoded = Artifact::decode(linked.id(), linked.encoded().to_vec()).unwrap();
        prop_assert_eq!(decoded.owners(), Some(&owners));
        prop_assert_eq!(decoded, linked);
    }

    #[test]
    fn user_attributes_change_only_the_artifact_id(value in proptest::collection::vec(any::<u8>(), 0..2048)) {
        let manifest = files(42, 3);
        let plain = Artifact::new(manifest.clone()).unwrap();
        let mut attrs = model::artifact::Attributes::default();
        for entry in [0, 1, 3] {
            attrs.push(entry, b"user.test", &value).unwrap();
        }
        let linked = Artifact::with_metadata(manifest, vec![HardLink {alias: 3, target: 1}], Some(attrs.clone())).unwrap();
        prop_assert_eq!(linked.encoded()[0], 3);
        prop_assert_ne!(linked.id(), plain.id());
        prop_assert_eq!(linked.content_id(), plain.content_id());
        let decoded = Artifact::decode(linked.id(), linked.encoded().to_vec()).unwrap();
        prop_assert_eq!(decoded.attributes(), Some(&attrs));
        prop_assert_eq!(decoded, linked);
    }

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
fn acls_reject_invalid_rows_and_require_compatible_receivers() {
    use model::artifact::{Acl, AclKind, Acls};
    let mut table = Acls::new(AclKind::Darwin);
    assert!(!table.applies(true, Some(AclKind::Posix)));
    assert!(!table.applies(false, Some(AclKind::Darwin)));
    assert!(table.applies(true, Some(AclKind::Darwin)));
    let row = |access: &[u8]| Acl {
        access: access.to_vec(),
        defaults: vec![],
    };
    for data in [
        &b""[..],
        b"unknown::user:a:read\n",
        b"allow::user::read\n",
        b"allow::user:x\0:read\n",
        &[0xff; 32],
    ] {
        assert!(table.push(1, row(data)).is_err());
    }
    let good = row(b"allow::group:staff:read\n");
    table.push(1, good.clone()).unwrap();
    assert!(table.push(1, good.clone()).is_err());
    assert!(
        Artifact::with_acls(
            files(0, 2),
            vec![HardLink {
                alias: 2,
                target: 1
            }],
            None,
            None,
            Some(table.clone())
        )
        .is_err()
    );
    let mut symlink = files(0, 1);
    symlink.content.entries[1].kind = EntryKind::Symlink { target: "x".into() };
    assert!(Artifact::with_acls(symlink, vec![], None, None, Some(table.clone())).is_err());
    table.push(7, good).unwrap();
    assert!(Artifact::with_acls(files(0, 2), vec![], None, None, Some(table)).is_err());
    let mut posix = Acls::new(AclKind::Posix);
    for bytes in [
        &[2, 0, 0, 0][..],
        &[2, 0, 0, 0, 1],
        &[1, 0, 0, 0],
        &vec![0; 65537],
    ] {
        assert!(posix.push(1, row(bytes)).is_err());
    }
}

#[test]
fn ownership_rejects_invalid_accounts_and_inconsistent_groups() {
    use model::artifact::{Account, Owner, Owners};
    let row = |id, name| {
        Some(Owner {
            user: Account { id, name },
            group: Account { id: 42, name: None },
        })
    };
    let ok = row(1, None);
    let bad = |rows| {
        assert!(
            Artifact::with_owners(
                files(0, 2),
                vec![HardLink {
                    alias: 2,
                    target: 1
                }],
                None,
                Some(Owners(rows))
            )
            .is_err()
        );
    };
    bad(vec![ok.clone(); 2]);
    bad(vec![ok.clone(), ok.clone(), None]);
    bad(vec![ok.clone(), ok.clone(), row(2, None)]);
    bad(vec![row(u32::MAX, None); 3]);
    for name in [
        String::new(),
        "bad\0name".into(),
        "a".repeat(256),
        "bad:name".into(),
    ] {
        bad(vec![row(1, Some(name)); 3]);
    }
}

#[test]
fn attributes_reject_invalid_names_values_and_inconsistent_links() {
    use model::artifact::Attributes;
    let mut attrs = Attributes::default();
    for name in [
        &b"user."[..],
        b"user.a\0b",
        b"security.foo",
        b"system.posix_acl_access",
        b"com.apple.quarantine",
    ] {
        assert!(attrs.push(0, name, b"x").is_err());
    }
    assert!(attrs.push(0, b"user.a", &vec![1; 65537]).is_err());
    attrs.push(1, b"user.a", &vec![1; 65536]).unwrap();
    assert!(attrs.push(1, b"user.a", &[]).is_err());
    assert!(attrs.push(0, b"user.b", &[]).is_err());
    assert!(
        Artifact::with_metadata(
            files(1, 2),
            vec![HardLink {
                alias: 2,
                target: 1
            }],
            Some(attrs.clone())
        )
        .is_err()
    );
    let mut manifest = files(0, 2);
    manifest.content.entries[1].kind = EntryKind::Symlink {
        target: "f002".into(),
    };
    assert!(Artifact::with_metadata(manifest, vec![], Some(attrs.clone())).is_err());
    attrs.push(4, b"user.a", &[]).unwrap();
    assert!(Artifact::with_metadata(files(0, 2), vec![], Some(attrs)).is_err());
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
