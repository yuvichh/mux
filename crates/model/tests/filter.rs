//! Compare the iterative matcher to an exhaustive search on short inputs.
use model::filter::{Action, Constraints, Names, Pattern, Rules, Selection};
use proptest::prelude::*;
use std::sync::Arc;

// Try every possible length of a star, including zero.
fn name(glob: &[u8], text: &[u8]) -> bool {
    match glob {
        [] => text.is_empty(),
        [b'*', rest @ ..] => (0..=text.len()).any(|i| name(rest, &text[i..])),
        [one, rest @ ..] => text
            .split_first()
            .is_some_and(|(byte, left)| (*one == b'?' || one == byte) && name(rest, left)),
    }
}

fn path(glob: &[&str], parts: &[&str]) -> bool {
    match glob {
        [] => parts.is_empty(),
        ["**"] => !parts.is_empty(),
        ["**", rest @ ..] => (0..=parts.len()).any(|i| path(rest, &parts[i..])),
        [first, rest @ ..] => parts.split_first().is_some_and(|(next, left)| {
            name(first.as_bytes(), next.as_bytes()) && path(rest, left)
        }),
    }
}

proptest! {
    #[test]
    fn filters_match_an_exhaustive_search(
        glob in prop::collection::vec(prop_oneof![Just("**".to_owned()),"[ab*?é]{1,5}"],1..6),
        parts in prop::collection::vec("[abé]{1,3}",1..6),
        rooted in any::<bool>(), folders_only in any::<bool>(), directory in any::<bool>()
    ) {
        let pattern = format!("{}{}{}",if rooted {"/"}else{""},glob.join("/"),if folders_only {"/"}else{""});
        let typed = pattern.parse::<Pattern>().unwrap();
        let actual = typed.matches(&parts.join("/"),directory);
        let names:Vec<_>=parts.iter().map(String::as_str).collect();
        let tried=if !rooted && glob.len()==1 { &names[names.len()-1..] }else{&names};
        let glob:Vec<_>=glob.iter().map(String::as_str).collect();
        let expected=(!folders_only || directory) && path(&glob,tried);
        prop_assert_eq!(actual,expected);
    }
}

/// Names in a listing that are those of the rules, backwards, and sizes ten
/// bytes larger. A name with a digit in it is of something else.
#[derive(Debug)]
struct Backwards;

impl Names for Backwards {
    fn path(&self, path: &str, _: bool) -> Option<String> {
        let strange = path.contains(|c: char| c.is_ascii_digit());
        let names = path.split('/').map(|name| name.chars().rev().collect());
        (!strange).then(|| names.collect::<Vec<String>>().join("/"))
    }

    fn size(&self, size: u64) -> Option<u64> {
        size.checked_sub(10)
    }
}

/// The rules are about the names a person knows, and what is not theirs is
/// left out whatever the rules are.
#[test]
fn rules_apply_to_a_listing_that_has_other_names() {
    let rules = Rules::new(
        vec![(Action::Exclude, "/logs/*.tmp".parse().unwrap())],
        Constraints {
            min_size: Some(100),
            ..Constraints::default()
        },
    )
    .through(Arc::new(Backwards));
    assert!(rules.excludes("sgol/pmt.a", false));
    assert!(!rules.excludes("logs/a.tmp", false));
    assert!(!rules.excludes("sgol", true));
    assert!(rules.excludes("sgol/1", false));

    assert!(rules.excludes_file(109, None));
    assert!(!rules.excludes_file(110, None));
    // A size that stands for none is not smaller or larger than another.
    assert!(!rules.excludes_file(9, None));

    let none = Rules::default().through(Arc::new(Backwards));
    assert!(!none.is_empty());
    assert!(!none.excludes("sgol/pmt.a", false));
    assert!(none.excludes("x1", true));
}

/// A path the source left out for its size is not to be removed at a
/// destination that calls it by another name.
#[test]
fn what_the_source_left_out_is_protected_under_its_other_name() {
    let rules = Rules::new(
        Vec::new(),
        Constraints {
            max_size: Some(5),
            ..Constraints::default()
        },
    );
    let mut selection = Selection::new(&rules);
    assert!(selection.skip_file("Big.bin", 6, None));
    let there = selection.destination_rules().through(Arc::new(Backwards));
    assert!(there.excludes("nib.giB", false));
    assert!(!there.excludes("Big.bin", false));
}

#[test]
fn filters_match_gitignore_path_forms() {
    for (pattern, entry, directory, matches) in [
        ("*.log", "a/.temp.log", false, true),
        ("doc/frotz", "a/doc/frotz", false, false),
        ("doc/frotz", "doc/frotz", false, true),
        ("doc/*.txt", "doc/a/b.txt", false, false),
        ("/foo", "sub/foo", true, false),
        ("foo/", "sub/foo", true, true),
        ("foo/", "sub/foo", false, false),
        ("**/foo", "foo", false, true),
        ("a/**/b", "a/b", false, true),
        ("a/**/b", "a/x/y/b", false, true),
        ("abc/**", "abc", true, false),
        ("abc/**", "abc/x/y", true, true),
        ("a?b", "a/b", false, false),
        ("??", "é", false, true),
        ("?", "é", false, false),
        ("*/", "", true, false),
    ] {
        assert_eq!(
            pattern
                .parse::<Pattern>()
                .unwrap()
                .matches(entry, directory),
            matches,
            "{pattern} on {entry}"
        );
    }
}

#[test]
fn filters_never_reenter_an_excluded_directory() {
    let rules: Rules = [(Action::Include, "cache/keep"), (Action::Exclude, "cache/")]
        .map(|(a, p)| (a, p.parse().unwrap()))
        .into_iter()
        .collect();
    assert_eq!(rules.excluded_root("cache/keep", false), Some("cache"));
    assert!(rules.excluded_root("cache", false).is_none());
}

#[test]
fn size_rate_duration_and_file_entry_parsers_handle_valid_and_invalid_inputs() {
    use model::filter::{normalize_file_entry, parse_duration, parse_rate, parse_size};

    assert_eq!(parse_size("0").unwrap(), 0);
    assert_eq!(parse_size("512").unwrap(), 512);
    assert_eq!(parse_size("10K").unwrap(), 10 * 1024);
    assert_eq!(parse_size("10KiB").unwrap(), 10 * 1024);
    assert_eq!(parse_size("10KB").unwrap(), 10_000);
    assert_eq!(parse_size("1.5M").unwrap(), 1536 * 1024);
    assert_eq!(parse_size("2MB").unwrap(), 2_000_000);
    assert_eq!(parse_size("1G").unwrap(), 1024_u64.pow(3));
    assert_eq!(parse_size("1GB").unwrap(), 1_000_000_000);
    assert!(parse_size("").is_err());
    assert!(parse_size("-5M").is_err());
    assert!(parse_size("10Z").is_err());

    assert_eq!(parse_rate("500K").unwrap(), 500 * 1024);
    assert_eq!(parse_rate("2MB/s").unwrap(), 2_000_000);
    assert_eq!(parse_rate("1M/S").unwrap(), 1024 * 1024);
    assert!(parse_rate("0").is_err());
    assert!(parse_rate("0K/s").is_err());

    assert_eq!(parse_duration("45").unwrap(), 45);
    assert_eq!(parse_duration("30s").unwrap(), 30);
    assert_eq!(parse_duration("5m").unwrap(), 300);
    assert_eq!(parse_duration("1h30m").unwrap(), 5400);
    assert_eq!(parse_duration("7d").unwrap(), 7 * 86_400);
    assert_eq!(parse_duration("2w").unwrap(), 14 * 86_400);
    assert_eq!(parse_duration("1y").unwrap(), 31_536_000);
    assert!(parse_duration("").is_err());
    assert!(parse_duration("5q").is_err());
    assert!(parse_duration("1h30").is_err());

    assert_eq!(normalize_file_entry("./a/b.txt").unwrap(), "a/b.txt");
    assert_eq!(normalize_file_entry("/a/b/").unwrap(), "a/b");
    assert!(normalize_file_entry("").is_err());
    assert!(normalize_file_entry("../secret").is_err());
    assert!(normalize_file_entry("a//b").is_err());
}

#[test]
fn constraints_filter_by_files_from_size_and_age() {
    use model::artifact::Timestamp;
    use std::collections::BTreeSet;

    let constraints = Constraints {
        files: Some(BTreeSet::from(["a/keep.txt".into(), "docs".into()])),
        min_size: Some(10),
        max_size: Some(100),
        modified_after: Some(Timestamp {
            seconds: 1_000,
            nanos: 0,
        }),
        modified_before: Some(Timestamp {
            seconds: 2_000,
            nanos: 0,
        }),
    };
    let rules = Rules::new(Vec::new(), constraints);
    assert!(rules.has_file_bounds());
    // Ancestor dir "a" is traversed, listed dir "docs" and children are traversed, "other" is pruned.
    assert!(!rules.excludes("a", true));
    assert!(!rules.excludes("a/keep.txt", false));
    assert!(rules.excludes("a/drop.txt", false));
    assert!(rules.excludes("other", true));
    assert!(!rules.excludes("docs", true));
    assert!(!rules.excludes("docs/sub", true));
    assert!(!rules.excludes("docs/sub/guide.md", false));

    let ok_time = Some(Timestamp {
        seconds: 1_500,
        nanos: 0,
    });
    assert!(!rules.excludes_file(50, ok_time));
    assert!(rules.excludes_file(9, ok_time));
    assert!(rules.excludes_file(101, ok_time));
    assert!(rules.excludes_file(
        50,
        Some(Timestamp {
            seconds: 999,
            nanos: 0
        })
    ));
    assert!(rules.excludes_file(
        50,
        Some(Timestamp {
            seconds: 2_001,
            nanos: 0
        })
    ));
    assert!(rules.excludes_file(50, None));

    let mut sel = Selection::new(&rules);
    assert!(sel.skip_file("a/keep.txt", 5, ok_time));
    assert!(sel.excluded.contains("a/keep.txt"));
}
