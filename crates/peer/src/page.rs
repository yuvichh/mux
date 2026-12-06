//! The protocol page, docs/protocol.md, as the tests read it. A test that
//! holds the page to the code says what the page should say, and what
//! the code has.
//!
//! The page is read when a test runs, and is not built in: the Nix build
//! leaves it out of the source.

/// Where the page is, from the root of the repository.
pub(crate) const PATH: &str = "docs/protocol.md";

/// The page as it is written.
pub(crate) fn read() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/protocol.md");
    std::fs::read_to_string(path).expect("docs/protocol.md is there to read")
}

/// `text` with one space wherever it has a run of spaces and line ends.
fn unbroken(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Fails unless `page` has `phrase`, however its lines are broken. The
/// phrase was made of what the code has, and `code` names that for the
/// message.
#[track_caller]
pub(crate) fn says(page: &str, phrase: &str, code: &str) {
    assert!(
        unbroken(page).contains(&unbroken(phrase)),
        "{PATH} does not say `{phrase}`, and the code has {code}"
    );
}

/// The rows of the table of `page` whose heading begins with the cell
/// `first`: each with the number of its line, and its cells.
pub(crate) fn table(page: &str, first: &str) -> Vec<(usize, Vec<String>)> {
    let cells = |row: &str| -> Vec<String> {
        let row = row.trim().trim_matches('|');
        row.split('|').map(|cell| cell.trim().to_owned()).collect()
    };
    let rows = page.lines().enumerate().map(|(at, row)| (at + 1, row));
    let found = rows
        .skip_while(|(_, row)| cells(row).first().map(String::as_str) != Some(first))
        // Its heading, and the row of dashes under it.
        .skip(2)
        .take_while(|(_, row)| row.starts_with('|'))
        .map(|(line, row)| (line, cells(row)))
        .collect::<Vec<_>>();
    assert!(
        !found.is_empty(),
        "{PATH} has no table that begins with {first}"
    );
    found
}

/// A number of bytes as the page writes one: in KiB or MiB where it is a
/// whole number of them.
pub(crate) fn size(bytes: usize) -> String {
    const KIB: usize = 1024;
    match bytes {
        _ if bytes.is_multiple_of(KIB * KIB) => format!("{} MiB", bytes / (KIB * KIB)),
        _ if bytes.is_multiple_of(KIB) => format!("{} KiB", bytes / KIB),
        _ => format!("{bytes} bytes"),
    }
}

/// `a, b and c`.
pub(crate) fn listed(words: &[String]) -> String {
    match words {
        [] => String::new(),
        [one] => one.clone(),
        [others @ .., last] => format!("{} and {last}", others.join(", ")),
    }
}

#[test]
fn the_page_is_read_as_it_is_written() {
    let page =
        "Some  words\nhere.\n\n| Name | Is |\n| --- | --- |\n| `a` | one |\n| `b` | |\n\nMore.\n";
    says(page, "Some words here.", "nothing");
    assert_eq!(
        table(page, "Name"),
        [
            (6, vec!["`a`".to_owned(), "one".to_owned()]),
            (7, vec!["`b`".to_owned(), String::new()])
        ]
    );
    assert_eq!(size(1024), "1 KiB");
    assert_eq!(size(4 * 1024 * 1024), "4 MiB");
    assert_eq!(size(1500), "1500 bytes");
    let words = ["a", "b", "c"].map(str::to_owned);
    assert_eq!(listed(&words), "a, b and c");
}
