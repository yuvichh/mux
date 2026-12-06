//! The documents that are published, as the tests read them: by line, by
//! table, and by what is written in them as code. A test that holds a
//! document to the code names the line it is about.
//!
//! A document is read when a test runs, and is not built in: the Nix
//! build leaves the documents out of the source.

use std::path::Path;

/// The command reference.
pub(super) const COMMANDS: &str = "docs/commands.md";

/// Every document that says how a command is written.
pub(super) const ALL: [&str; 4] = [
    COMMANDS,
    "docs/protocol.md",
    "docs/how-it-works.md",
    "README.md",
];

/// One document.
pub(super) struct Page {
    /// Where it is, from the root of the repository.
    pub(super) path: &'static str,
    text: String,
}

/// One row of a table: the line it is on, and its cells.
pub(super) struct Row {
    pub(super) line: usize,
    pub(super) cells: Vec<String>,
}

/// A stretch of a document: what is written as code between two
/// backticks, one line of a block of code, or a sentence.
pub(super) struct Code {
    /// The line it begins on.
    pub(super) line: usize,
    pub(super) text: String,
    /// For a line of a block: what the block is said to hold, as in
    /// `console` or `sh`. Empty for anything else.
    pub(super) kind: String,
}

impl Code {
    fn begun(line: usize) -> Self {
        Self {
            line,
            text: String::new(),
            kind: String::new(),
        }
    }
}

impl Page {
    pub(super) fn read(path: &'static str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let text = std::fs::read_to_string(root.join(path))
            .unwrap_or_else(|error| panic!("cannot read {path}: {error}"));
        Self { path, text }
    }

    /// `path:line`, as a message names a place in the document.
    pub(super) fn at(&self, line: usize) -> String {
        format!("{}:{line}", self.path)
    }

    /// The lines, each with its number, from 1.
    pub(super) fn lines(&self) -> impl Iterator<Item = (usize, &str)> {
        self.text
            .lines()
            .enumerate()
            .map(|(at, line)| (at + 1, line))
    }

    /// Whether the document has `phrase`, however its lines are broken.
    pub(super) fn says(&self, phrase: &str) -> bool {
        unbroken(&self.text).contains(&unbroken(phrase))
    }

    /// The lines, each with the block of code it is inside, if it is
    /// inside one: what the block is said to hold, which may be nothing.
    /// The lines that open and close a block are left out.
    fn sorted(&self) -> impl Iterator<Item = (usize, &str, Option<&str>)> {
        let mut block = None;
        self.lines().filter_map(move |(at, line)| {
            if let Some(holds) = line.trim_start().strip_prefix("```") {
                block = if block.is_some() { None } else { Some(holds) };
                return None;
            }
            Some((at, line, block))
        })
    }

    /// The lines inside the blocks of code.
    pub(super) fn block_lines(&self) -> Vec<Code> {
        let lines = self.sorted().filter_map(|(line, text, block)| {
            Some(Code {
                line,
                text: text.to_owned(),
                kind: block?.trim().to_owned(),
            })
        });
        lines.collect()
    }

    /// What is written between two backticks, outside the blocks of code.
    /// Such a stretch may go on over the end of a line.
    pub(super) fn spans(&self) -> Vec<Code> {
        let mut spans = Vec::new();
        let mut open: Option<Code> = None;
        for (line, text, block) in self.sorted() {
            if block.is_some() {
                continue;
            }
            // A paragraph ends what was left open: a lone backtick is not
            // the start of code that runs to the end of the page.
            if text.trim().is_empty() {
                open = None;
                continue;
            }
            // In a table, a bar inside a cell is written `\|`.
            let text = if text.trim_start().starts_with('|') {
                text.replace("\\|", "|")
            } else {
                text.to_owned()
            };
            for (at, piece) in text.split('`').enumerate() {
                if at > 0 {
                    // A backtick was passed: it ends a stretch or begins one.
                    match open.take() {
                        Some(code) => spans.push(Code {
                            text: unbroken(&code.text),
                            ..code
                        }),
                        None => open = Some(Code::begun(line)),
                    }
                }
                if let Some(code) = &mut open {
                    code.text.push_str(piece);
                }
            }
            if let Some(code) = &mut open {
                code.text.push(' ');
            }
        }
        spans
    }

    /// Every table: the cells of its heading, and its rows under it.
    fn tables(&self) -> Vec<(Vec<String>, Vec<Row>)> {
        let mut tables: Vec<(Vec<String>, Vec<Row>)> = Vec::new();
        let mut inside = false;
        for (line, text, block) in self.sorted() {
            let row = text.trim();
            if block.is_some() || !row.starts_with('|') {
                inside = false;
                continue;
            }
            let cells = cells(row);
            match tables.last_mut() {
                Some((_, rows)) if inside => {
                    // The row of dashes under the heading says nothing.
                    let ruled = |cell: &String| cell.chars().all(|c| matches!(c, '-' | ':'));
                    if !cells.iter().all(ruled) {
                        rows.push(Row { line, cells });
                    }
                }
                _ => tables.push((cells, Vec::new())),
            }
            inside = true;
        }
        tables
    }

    /// The rows of the one table whose heading begins with `first`.
    pub(super) fn table(&self, first: &str) -> Vec<Row> {
        let mut found = self
            .tables()
            .into_iter()
            .filter(|(heading, _)| heading.first().map(String::as_str) == Some(first));
        let (_, rows) = found
            .next()
            .unwrap_or_else(|| panic!("{} has no table that begins with {first}", self.path));
        assert!(
            found.next().is_none(),
            "{} has more than one table that begins with {first}",
            self.path
        );
        rows
    }

    /// Every row of every table.
    pub(super) fn rows(&self) -> Vec<Row> {
        let tables = self.tables().into_iter();
        tables.flat_map(|(_, rows)| rows).collect()
    }

    /// The sentences that are in no table, no heading and no block of
    /// code, each with the line it begins on. A sentence may go on over
    /// the end of a line, and ends with the paragraph or the item of a
    /// list it is in.
    pub(super) fn sentences(&self) -> Vec<Code> {
        let mut sentences = Vec::new();
        let mut open: Option<Code> = None;
        for (line, text, block) in self.sorted() {
            let text = text.trim();
            let prose = block.is_none() && !text.is_empty() && !text.starts_with(['|', '#']);
            if !prose || text.starts_with("- ") {
                sentences.extend(open.take());
            }
            if !prose {
                continue;
            }
            for word in text.split(' ') {
                let sentence = open.get_or_insert_with(|| Code::begun(line));
                sentence.text.push_str(word);
                if word.ends_with(['.', '?']) {
                    sentences.extend(open.take());
                } else {
                    sentence.text.push(' ');
                }
            }
        }
        sentences.extend(open);
        sentences
    }
}

/// `text` with one space wherever it has a run of spaces and line ends.
pub(super) fn unbroken(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The cells of one row of a table. A bar inside a cell is written `\|`.
fn cells(row: &str) -> Vec<String> {
    let row = row.trim().trim_start_matches('|');
    let row = row.strip_suffix('|').unwrap_or(row);
    // A mark that no document has stands for the bar inside a cell.
    let kept = row.replace("\\|", "\u{1}");
    kept.split('|')
        .map(|cell| cell.trim().replace('\u{1}', "|"))
        .collect()
}

/// The words `text` has between backticks.
pub(super) fn ticked(text: &str) -> Vec<&str> {
    text.split('`').skip(1).step_by(2).collect()
}

/// Whether `text` has `word` as a word of its own: not as a part of a
/// longer word or number.
pub(super) fn has_word(text: &str, word: &str) -> bool {
    let joins = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '-');
    text.match_indices(word).any(|(at, _)| {
        !joins(text[..at].chars().next_back()) && !joins(text[at + word.len()..].chars().next())
    })
}

/// The long flags written in `text`, without their dashes, in order.
pub(super) fn flags(text: &str) -> Vec<&str> {
    let mut flags = Vec::new();
    for (at, _) in text.match_indices("--") {
        // Three dashes are a rule of a table or a line, and no flag.
        let before = text[..at].chars().next_back();
        if before.is_some_and(|c| c == '-' || c.is_alphanumeric()) {
            continue;
        }
        let rest = &text[at + 2..];
        let end = rest
            .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
            .unwrap_or(rest.len());
        let name = rest[..end].trim_end_matches('-');
        if name.starts_with(|c: char| c.is_ascii_lowercase()) {
            flags.push(name);
        }
    }
    flags
}

/// The reader itself, on a document that is written here: a test that
/// reads a page wrongly would hold the code to nothing.
#[cfg(test)]
mod tests {
    use super::*;

    fn page(text: &str) -> Page {
        Page {
            path: "a page",
            text: text.to_owned(),
        }
    }

    #[test]
    fn a_table_is_read_by_its_rows_and_cells() {
        let page = page(
            "| Flag | Meaning |\n| --- | :-- |\n| `--a <x\\|y>` | One. Two. |\n| `--b` | |\n\ntext\n\n\
             | Code | |\n| ---: | --- |\n| 0 | Done. |\n",
        );
        let rows = page.table("Flag");
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].line, rows[1].line), (3, 4));
        assert_eq!(rows[0].cells, ["`--a <x|y>`", "One. Two."]);
        assert_eq!(rows[1].cells, ["`--b`", ""]);
        assert_eq!(page.table("Code")[0].cells, ["0", "Done."]);
        assert_eq!(page.rows().len(), 3);
    }

    #[test]
    fn code_is_read_between_backticks_and_in_blocks() {
        let page = page(
            "Run `mux id` and then `mux cp\n  a b`.\n\n```console\n$ mux get `x`\n```\n\nA lone ` here.\n\n| `a <x\\|y>` |\n",
        );
        let spans: Vec<_> = page.spans().into_iter().map(|c| (c.line, c.text)).collect();
        assert_eq!(
            spans,
            [
                (1, "mux id".to_owned()),
                (1, "mux cp a b".to_owned()),
                (10, "a <x|y>".to_owned()),
            ]
        );
        let blocks: Vec<_> = page
            .block_lines()
            .into_iter()
            .map(|c| (c.line, c.kind, c.text))
            .collect();
        assert_eq!(
            blocks,
            [(5, "console".to_owned(), "$ mux get `x`".to_owned())]
        );
        assert_eq!(ticked("a `b` c `d e`"), ["b", "d e"]);
    }

    #[test]
    fn sentences_are_read_over_the_ends_of_lines() {
        let page = page("# One. Head\n- Two goes\n  on. Three: so\n- Four\n\n| a | b. |\n\nFive\n");
        let sentences: Vec<_> = page
            .sentences()
            .into_iter()
            .map(|s| (s.line, s.text))
            .collect();
        assert_eq!(
            sentences,
            [
                (2, "- Two goes on.".to_owned()),
                (3, "Three: so ".to_owned()),
                (4, "- Four ".to_owned()),
                (8, "Five ".to_owned()),
            ]
        );
        assert!(page.says("Two  goes\non."));
        assert!(!page.says("Two goes off."));
    }

    #[test]
    fn flags_and_words_are_told_from_what_only_looks_like_them() {
        assert_eq!(
            flags("| --- | `--dry-run`, --to <NODE> a--b -- --9 `--no-relay`."),
            ["dry-run", "to", "no-relay"]
        );
        assert!(has_word("The default is 8.", "8"));
        assert!(has_word("`cubic`, the default", "cubic"));
        assert!(!has_word("it is 80", "8"));
        assert!(!has_word("4K to 16M", "1M"));
        assert!(!has_word("the default-ish", "default"));
    }
}
