//! A pattern of `--exclude` is typed by a person, and is tried on every
//! path a folder holds. Whatever the two are, reading the one and trying it
//! on the other must not panic. What is refused has no name in it and is
//! answered with a sentence. What is read never leaves out the folder that
//! was named, and leaves out no file that it would keep as a folder.

#![no_main]

use libfuzzer_sys::fuzz_target;
use model::filter::{Action, Pattern, Rules};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = core::str::from_utf8(data) else {
        return;
    };
    // The first line is the pattern, and the rest is a path to try it on.
    let (typed, path) = text.split_once('\n').unwrap_or((text, ""));
    let pattern = match typed.parse::<Pattern>() {
        Ok(pattern) => pattern,
        Err(refused) => {
            assert!(typed.chars().all(|character| character == '/'), "{typed:?}");
            assert!(!refused.is_empty());
            return;
        }
    };
    assert!(!pattern.matches("", true), "{typed:?}");
    let (as_file, as_folder) = (pattern.matches(path, false), pattern.matches(path, true));
    assert!(as_folder || !as_file, "{typed:?} and {path:?}");
    // A pattern that ends in `/` is for folders.
    assert!(!(typed.ends_with('/') && as_file), "{typed:?} and {path:?}");
    // With nothing in it that stands for anything else, a pattern is a
    // name, and leaves out the paths that end in that name.
    if !typed.contains(['*', '?', '/']) {
        let name = path.rsplit('/').next().unwrap_or(path);
        assert_eq!(
            as_file,
            !path.is_empty() && name == typed,
            "{typed:?} and {path:?}"
        );
    }
    let rules: Rules = [(Action::Exclude, pattern)].into_iter().collect();
    assert_eq!(rules.excludes(path, true), as_folder);
    if let Some(root) = rules.excluded_root(path, false) {
        assert!(path.starts_with(root));
        assert!(rules.excludes(root, root != path));
    }
});
