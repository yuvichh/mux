//! Compare the iterative matcher to an exhaustive search on short inputs.
use model::filter::{Action, Pattern, Rules};
use proptest::prelude::*;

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
